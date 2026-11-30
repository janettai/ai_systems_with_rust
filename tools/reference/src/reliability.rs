//! Classify failures, retry what can succeed, within a deadline.
use crate::claude::{Client, Error, Request, Response};
use rand::RngExt;
use std::time::Duration;
use tokio::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    Fatal,       // don't retry: fix the request or the configuration
    Transient,   // retry with backoff
    RateLimited, // retry, honouring retry-after
}

pub fn classify(e: &Error) -> Failure {
    match e {
        Error::Api { should_retry: Some(false), .. } => Failure::Fatal,
        Error::Api { status, retry_after, .. } if status.as_u16() == 429 => {
            // A spend cap is also a 429, but without retry-after: retrying won't help.
            if retry_after.is_some() { Failure::RateLimited } else { Failure::Fatal }
        }
        Error::Api { status, .. } if status.is_server_error() || matches!(status.as_u16(), 408 | 409) => {
            Failure::Transient
        }
        Error::Api { .. } => Failure::Fatal,
        Error::Http(e) if e.is_timeout() || e.is_connect() => Failure::Transient,
        Error::Http(_) => Failure::Fatal,
        Error::Timeout(_) | Error::Stream(_) => Failure::Transient, // slow, or broke mid-response
        Error::MissingKey | Error::Decode(_) | Error::Unusable(_) => Failure::Fatal,
    }
}

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base_delay: Duration, // before the first retry, before jitter
    pub max_delay: Duration,
    pub attempt_timeout: Duration,
    pub deadline: Duration, // the whole call, all attempts and waits included
}

impl Default for RetryPolicy {
    fn default() -> Self {
        RetryPolicy {
            max_attempts: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
            attempt_timeout: Duration::from_secs(300),
            deadline: Duration::from_secs(600),
        }
    }
}

/// Full jitter: uniform between 0 and the exponential ceiling.
pub fn backoff(attempt: u32, policy: &RetryPolicy) -> Duration {
    let ceiling = policy.base_delay.saturating_mul(2u32.saturating_pow(attempt)).min(policy.max_delay);
    ceiling.mul_f64(rand::rng().random_range(0.0..=1.0))
}

#[derive(Debug, thiserror::Error)]
pub enum CallError {
    #[error("not retried ({attempts} attempt(s)): {source}")]
    Fatal { source: Error, attempts: u32 },
    #[error("gave up after {attempts} attempts: {source}")]
    Exhausted { source: Error, attempts: u32 },
    #[error("deadline exceeded after {attempts} attempt(s); last error: {last:?}")]
    Deadline { last: Option<Error>, attempts: u32 },
}

pub async fn call(client: &Client, request: &Request, policy: &RetryPolicy) -> Result<Response, CallError> {
    let deadline = Instant::now() + policy.deadline;
    let mut attempts = 0;
    let mut last = None;
    loop {
        attempts += 1;
        let attempt_deadline = deadline.min(Instant::now() + policy.attempt_timeout);
        let error = match tokio::time::timeout_at(attempt_deadline, client.create(request)).await {
            Ok(Ok(response)) => return Ok(response),
            Ok(Err(e)) => e,
            Err(_) if attempt_deadline == deadline => return Err(CallError::Deadline { last, attempts }),
            Err(_) => Error::Timeout(policy.attempt_timeout),
        };
        let kind = classify(&error);
        if kind == Failure::Fatal {
            return Err(CallError::Fatal { source: error, attempts });
        }
        if attempts >= policy.max_attempts {
            return Err(CallError::Exhausted { source: error, attempts });
        }
        let mut wait = backoff(attempts - 1, policy);
        if let Error::Api { retry_after: Some(server_says), .. } = &error {
            wait = wait.max(*server_says);
        }
        if Instant::now() + wait >= deadline {
            return Err(CallError::Deadline { last: Some(error), attempts });
        }
        log_retry(attempts, kind, wait, &error);
        last = Some(error);
        tokio::time::sleep(wait).await;
    }
}

fn log_retry(attempt: u32, kind: Failure, wait: Duration, error: &Error) {
    let what = match error {
        Error::Api { status, request_id, .. } => format!("{status}, {}", request_id.as_deref().unwrap_or("-")),
        Error::Http(e) if e.is_connect() => "connection failed".to_string(),
        other => other.to_string(),
    };
    eprintln!("[attempt {attempt} failed ({kind:?}: {what}); retrying in {:.1}s]", wait.as_secs_f64());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::Message;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const OK: &str = r#"{"id":"msg_1","model":"claude-opus-5-5","content":[{"type":"text","text":"pong"}],"stop_reason":"end_turn","usage":{"input_tokens":8,"output_tokens":2}}"#;

    /// A fake API: answers each connection with the next scripted (status, extra headers) pair.
    async fn fake(script: Vec<(u16, &'static str)>) -> (String, Arc<Mutex<u32>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let count = Arc::new(Mutex::new(0));
        let c = count.clone();
        tokio::spawn(async move {
            for (status, headers) in script {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 65536];
                let _ = sock.read(&mut buf).await;
                *c.lock().unwrap() += 1;
                let body = if status == 200 { OK } else { r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"# };
                let resp = format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\nrequest-id: req_{status}\r\n{headers}content-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{addr}"), count)
    }

    fn req() -> Request {
        Request { model: "claude-opus-5-5".into(), max_tokens: 100, messages: vec![Message::user("ping")], ..Default::default() }
    }
    fn fast() -> RetryPolicy {
        RetryPolicy { base_delay: Duration::from_millis(200), deadline: Duration::from_secs(5), ..Default::default() }
    }

    #[tokio::test]
    async fn transient_then_success() {
        let (url, n) = fake(vec![(529, ""), (500, ""), (200, "")]).await;
        let client = Client::new("k", url);
        let r = call(&client, &req(), &fast()).await.unwrap();
        println!("succeeded after {} attempts: {:?}", n.lock().unwrap(), r.content[0].as_text());
    }

    #[tokio::test]
    async fn fatal_is_not_retried() {
        let (url, n) = fake(vec![(401, ""), (200, "")]).await;
        let e = call(&Client::new("k", url), &req(), &fast()).await.unwrap_err();
        println!("401: {} requests; {e}", n.lock().unwrap());
        let (url, n) = fake(vec![(429, ""), (200, "")]).await;
        let e = call(&Client::new("k", url), &req(), &fast()).await.unwrap_err();
        println!("429 without retry-after: {} requests; {}", n.lock().unwrap(), matches!(e, CallError::Fatal{..}));
    }

    #[tokio::test]
    async fn retry_after_is_honoured() {
        let (url, _) = fake(vec![(429, "retry-after: 2\r\n"), (200, "")]).await;
        let t = Instant::now();
        call(&Client::new("k", url), &req(), &fast()).await.unwrap();
        println!("429 with retry-after: 2 -> succeeded after {:.2}s", t.elapsed().as_secs_f64());
    }

    #[tokio::test]
    async fn connection_refused_hits_deadline() {
        let t = Instant::now();
        let policy = RetryPolicy { base_delay: Duration::from_millis(500), deadline: Duration::from_secs(4), max_attempts: 10, ..Default::default() };
        let e = call(&Client::new("k", "http://127.0.0.1:9"), &req(), &policy).await.unwrap_err();
        println!("refused: {:.2}s; {}", t.elapsed().as_secs_f64(), match &e { CallError::Deadline{attempts, ..} => format!("deadline after {attempts} attempts"), other => other.to_string() });
    }

    #[tokio::test]
    async fn silent_server_hits_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { let mut held = Vec::new(); loop { let (s, _) = listener.accept().await.unwrap(); held.push(s); } });
        let t = Instant::now();
        let policy = RetryPolicy { attempt_timeout: Duration::from_secs(1), deadline: Duration::from_millis(3500), ..fast() };
        let e = call(&Client::new("k", url), &req(), &policy).await.unwrap_err();
        println!("silent: {:.2}s; {e}", t.elapsed().as_secs_f64());
    }

    #[test]
    fn backoff_bounds() {
        let p = RetryPolicy::default();
        for a in 0..8 { let w = backoff(a, &p); assert!(w <= p.max_delay); }
        println!("ceilings: {:?}", (0..7).map(|a| p.base_delay.saturating_mul(2u32.saturating_pow(a)).min(p.max_delay).as_secs()).collect::<Vec<_>>());
    }
}
