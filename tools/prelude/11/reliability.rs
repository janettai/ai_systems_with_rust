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
