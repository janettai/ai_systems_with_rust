# 5. Reliability at the API Boundary

## 1. Why This Exists

Chapter 4 handled output that arrives with the wrong meaning. This chapter handles output that doesn't arrive at all. A model call crosses the internet to a shared service that thousands of other customers are also using. Connections drop. The service gets overloaded. You hit your rate limit. A response takes four minutes instead of twenty seconds. Your own process is killed halfway through a stream.

At small scale, these are rare annoyances: retry and move on. At production scale, they're daily events. A feature making 100,000 calls a day will see every failure mode the API has, every day. And the obvious fix, retrying, can make things worse: a thousand clients retrying instantly against an overloaded service keep it overloaded.

Official SDKs ship a retry layer. We don't have one, which is an opportunity: this chapter builds `tern`'s API boundary from scratch. It classifies failures with an exhaustive `match`, retries only what's worth retrying, with backoff and jitter, under deadlines and a shared concurrency limit, so that `tern` degrades gracefully instead of failing loudly or hammering a service that's already struggling. Every behaviour is tested against a fake server on `127.0.0.1`, so none of it needs the real API to verify.

## 2. Mental Model

### Three kinds of failure

![Classify first: retry only what can succeed on retry](../diagrams/ch05-taxonomy.svg)

Every failed call falls into one of three groups, and each needs a different response:

1. **Won't succeed on retry.** The request itself is wrong, or you're not allowed to make it: a malformed request (400), a bad key (401), no permission (403), an unknown model (404), a request that's too large (413), or a monthly spend cap reached (a 429 with no `retry-after`). Retrying sends the same doomed request again. These are bugs or configuration problems, and they should fail fast and loudly.
2. **Transient.** The request is fine, but the service can't handle it right now: rate limited (429), overloaded (529), an internal error (500), a dropped connection, a timeout. Retrying later will probably work.
3. **Succeeded, but unusable.** HTTP 200, but the response isn't what you need: `stop_reason` is `refusal` or `max_tokens`, or the structured output failed validation (chapter 4). Whether to retry depends on why.

The first job of any reliability layer is to tell these apart. Retrying group 1 wastes time and hides bugs; not retrying group 2 turns a blip into an outage.

### Rate limits are a token bucket

Providers limit how fast you can call, on several dimensions at once: **requests per minute**, **input tokens per minute** and **output tokens per minute**, per model. Think of each limit as a bucket that refills continuously at your allowed rate: each request takes some tokens out, and if the bucket is empty, the request gets a 429 with a `retry-after` header saying how long to wait.

Two consequences. First, a single large request (a 500,000-token document) can drain the input-token bucket by itself, so rate-limit planning is about tokens, not just request counts. Second, the limit is shared across everything using your key. Your batch job and your interactive feature compete for the same bucket unless you separate them.

### Retries add load

A retry is another request. When a service is overloaded and every client retries immediately, the load *increases* at the moment the service most needs it to decrease. This is a **retry storm**, and it can keep a recovering service down.

Two techniques prevent it:

- **Exponential backoff.** Wait longer after each failure: 1 s, 2 s, 4 s and so on, up to a cap. Clients that keep failing back off further.
- **Jitter.** Randomize each wait (for example, uniformly between zero and the backoff value). Without jitter, clients that failed together retry together, in synchronized waves that hit the limit again and again. Jitter spreads them out.

Section 9 measures the difference with a simulation.

### Deadlines, not just timeouts

A **timeout** limits one attempt. A **deadline** limits the whole operation, including every retry and every wait. A user waiting on `tern ask` doesn't care that each attempt timed out after 60 seconds if there were five of them. Decide how long the *caller* can wait, and make every retry fit inside that.

In async Rust, both are the same mechanism: wrap a future in `tokio::time::timeout` (or `timeout_at`, with an `Instant`), and if the time runs out, the future is **dropped**. Dropping a `reqwest` request future closes its connection, so a timed-out attempt really stops; nothing keeps running in the background. That's a property worth knowing you rely on: cancellation by drop is clean only when every future in the chain releases its resources on drop, which `reqwest` and `tokio`'s timers do.

### Idempotency

A model call has no side effects except its cost: retrying it is safe. But the code around it often does have side effects: an agent that creates a ticket, sends a message or writes a file, then crashes before recording that it did. Retrying that whole step repeats the side effect. Retry at the level of the model call, which is safe, and make side effects idempotent: give each action an ID and check whether it's already been done (chapter 10).

## 3. The Interface

### What the server tells you

Everything the retry layer needs comes back in the HTTP response:

| Signal | Where | Meaning |
|---|---|---|
| Status code | the status line | 400–404, 413: the request is wrong. 429: rate limited. 500, 529: the service is struggling. |
| `retry-after` | header, seconds | How long to wait before trying again. Present on rate-limit 429s; absent on a spend-cap 429. |
| `x-should-retry` | header, `true`/`false` | The server's own opinion. `false` overrides your classification. |
| `request-id` | header | The ID to log with every failure, so the provider can find the request. |
| `anthropic-ratelimit-*` | headers | Remaining quota and reset times, per dimension: `…-requests-remaining`, `…-input-tokens-remaining`, `…-output-tokens-remaining`. |
| an error body | JSON | `{"type": "error", "error": {"type": "overloaded_error", "message": "…"}}`, for humans and logs. |

Transport failures don't come with any of that: a refused connection, a reset, or no response before your timeout. `reqwest::Error` has `is_connect()` and `is_timeout()` to tell them apart.

### Capturing it

Chapter 2's `post` threw the headers away when it built `Error::Api`. The variant now keeps the two that drive retries:

<!-- check: in claude.rs -->
```rust
    #[error("API error {status} (request {request_id:?}): {body}")]
    Api {
        status: reqwest::StatusCode,
        request_id: Option<String>,
        retry_after: Option<std::time::Duration>,
        should_retry: Option<bool>,
        body: String,
    },
```

and `post` reads them before consuming the body:

<!-- check: in claude.rs -->
```rust
        let (status, request_id) = (resp.status(), request_id(&resp));
        let header = |name: &str| resp.headers().get(name).and_then(|v| v.to_str().ok());
        let retry_after = header("retry-after")
            .and_then(|v| v.parse::<f64>().ok())
            .and_then(|s| std::time::Duration::try_from_secs_f64(s).ok()); // negative, NaN, huge: ignore
        let should_retry = header("x-should-retry").map(|v| v == "true");
        let body = resp.text().await?;
        Err(Error::Api { status, request_id, retry_after, should_retry, body })
```

The order matters: `resp.text()` takes `resp` by value, so every header has to be read before it. The borrow checker enforces that; try moving the `let body` line up and it refuses to compile.

The header is parsed with `Duration::try_from_secs_f64`, not `from_secs_f64`, because its value comes from the network: `from_secs_f64` panics on a negative number, NaN, infinity or anything too large, and a client shouldn't crash because a proxy sent `retry-after: -1`. A value that doesn't convert is ignored, and the backoff schedule applies instead. (An earlier draft of this code used `from_secs_f64`. Appendix A.9 tells how the panic was found.)

The client itself gets two settings. A **connect timeout**: a host that doesn't answer the TCP handshake within five seconds isn't going to. And a configurable **base URL**, which is what lets this chapter's tests point the client at a fake server:

<!-- check: in claude.rs -->
```rust
    pub fn new(api_key: impl Into<String>, base_url: impl Into<String>) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(5))
            .build()
            .expect("TLS backend initializes");
        Client { http, api_key: api_key.into(), base_url: base_url.into(), limit: None }
    }
```

There's deliberately no overall timeout on the `reqwest::Client`: a long streaming response can legitimately take minutes, so the per-attempt limit lives in the retry layer, where it can be set per call. (`from_env` now calls `Client::new(key, "https://api.anthropic.com")`.)

### Refusals and fallbacks

A refusal arrives as a successful response with `stop_reason: "refusal"` and, sometimes, a `stop_details` object giving a category. Safety classifiers occasionally decline requests that are fine, especially in security-adjacent work like a coding agent reading exploit-shaped test fixtures. The API can retry a refused request on another model for you, within the same call, with a beta feature: send the header `anthropic-beta: server-side-fallback-2026-07-01` and add one field to the body:

```json
"fallbacks": "default"
```

`"default"` lets the API choose the fallback model by refusal category. The response's `model` field tells you which model actually answered, and the final `stop_reason` can still be `refusal` if the fallback declines too. Supporting it in our client means a `betas` list sent as the header and an optional `fallbacks` field on `Request`, which is exercise 6.

## 4. Small Example

The core of the reliability layer is one function that decides what kind of failure an error is:

<!-- check: in reliability.rs -->
```rust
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
```

Notice there's no `_ =>` arm. Every variant of `Error` is named, so when a later chapter adds one, this `match` stops compiling until someone decides whether the new failure is retryable. A wildcard would quietly classify it as whatever the wildcard says. For a function whose whole job is to make that decision, the compiler forcing the question is the feature. (`Error::Timeout`, for an attempt that ran out of time, is new in this chapter; section 9 explains how it was found.)

The guard order matters too: `should_retry: Some(false)` comes first so the server can veto any retry, and the 429 arm comes before the general server-error arm. Anything unrecognized falls to `Fatal`: better to surface an unexpected error than to retry it blindly.

## 5. Build and Run

`tern` gets a `call` function that every later chapter uses instead of calling `client.create` directly. It owns the retry policy:

<!-- check: in reliability.rs -->
```rust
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
```

(`cargo add rand`; in `rand` 0.10, `random_range` comes from the `RngExt` trait.) The ceilings for attempts 0 to 6 are 1, 2, 4, 8, 16, 30 and 30 seconds. `saturating_mul` and `saturating_pow` mean a large attempt number can't overflow into a tiny wait: the arithmetic sticks at the maximum, and `min` caps it.

The loop:

<!-- check: in reliability.rs -->
```rust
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
```

Four properties are worth checking in that code:

- **The deadline really holds.** Each attempt runs under `timeout_at(min(deadline, now + attempt_timeout))`, so no attempt can outlive the deadline, and a wait that would cross it ends the call early instead of sleeping past it. `tokio::time::Instant` is used rather than `std::time::Instant` so tests can pause and advance tokio's clock.
- **A timed-out attempt is just another transient failure.** It gets classified, counted and backed off like a 529.
- **A rate-limited retry waits at least as long as the server asked.**
- **The original error survives.** `CallError` carries it as `source`, with its status and request ID, so callers can still tell a 401 from a 529, and the deadline variant keeps the last error seen. Three variants for three ways to give up, because "it failed" isn't enough for the caller to decide what to do next.

### Testing it without the API

A fake server is twenty lines of `tokio::net::TcpListener` that answers each connection with the next status from a script. The reference crate's tests run `call` against it with `base_delay` shortened to 200 ms. The output, unedited:

```text
[attempt 1 failed (Transient: 529 <unknown status code>, req_529); retrying in 0.0s]
[attempt 2 failed (Transient: 500 Internal Server Error, req_500); retrying in 0.3s]
succeeded after 3 attempts: Some("pong")

401: 1 requests; not retried (1 attempt(s)): API error 401 Unauthorized (request Some("req_401")): …
429 without retry-after: 1 requests; true

[attempt 1 failed (RateLimited: 429 Too Many Requests, req_429); retrying in 2.0s]
429 with retry-after: 2 -> succeeded after 2.00s
```

The 529 is overload, transient, retried. The 401 and the spend-cap 429 reach the fake server exactly once each. The rate-limited 429 waits the two seconds the server asked for, even though the jittered backoff alone would have been under 0.2 s. (`<unknown status code>` is `reqwest`'s description of 529, which isn't a registered HTTP status; the numeric code is what to log.) A connection to `127.0.0.1:9`, where nothing listens:

```text
[attempt 1 failed (Transient: connection failed); retrying in 0.1s]
[attempt 2 failed (Transient: connection failed); retrying in 0.2s]
[attempt 3 failed (Transient: connection failed); retrying in 0.1s]
[attempt 4 failed (Transient: connection failed); retrying in 0.1s]
refused: 0.56s; deadline after 5 attempts
```

With a four-second deadline, the fifth wait drawn from the doubling ceiling would have crossed it, so `call` stopped early and reported the deadline with the last connection error, rather than sleeping until the deadline and failing then.

### Limiting concurrency

When `tern` runs many calls at once, for example summarizing every file in a directory, the bigger risk is causing the rate limit yourself. Cap concurrency **at the source**, in the client, so that every caller sharing it is counted together, not just the callers that remembered to limit themselves:

<!-- check: in claude.rs -->
```rust
    /// At most `n` requests in flight from this client, across every task that shares it.
    pub fn with_concurrency(mut self, n: usize) -> Self {
        self.limit = Some(std::sync::Arc::new(tokio::sync::Semaphore::new(n)));
        self
    }
```

and at the top of `post`:

<!-- check: in claude.rs -->
```rust
        let _permit = match &self.limit {
            Some(limit) => Some(limit.acquire().await.expect("the semaphore is never closed")),
            None => None,
        };
```

A `tokio::sync::Semaphore` holds `n` permits; `acquire` waits until one is free, and the permit is released when `_permit` is dropped at the end of `post`. The name matters: `let _permit` keeps the value alive until the end of scope, while `let _ = …` would drop it immediately and the limit would do nothing. (One limitation: for a streaming call the permit is released once the response headers arrive, while the body is still streaming. Holding it for the whole stream means moving the permit into `EventStream`; exercise 4.)

With the limit in the client, a batch can be written without thinking about concurrency at all:

```rust
# use futures::StreamExt;
# use std::path::{Path, PathBuf};
async fn summarize(client: &Client, path: &Path) -> anyhow::Result<String> {
    let source = tokio::fs::read_to_string(path).await?;
    let request = Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 2_000,
        messages: vec![Message::user(format!("Summarize in two sentences:\n\n{source}"))],
        output_config: Some(OutputConfig { effort: Effort::Low, ..Default::default() }),
        ..Request::default()
    };
    let response = call(client, &request, &RetryPolicy::default()).await?;
    Ok(response.content.iter().filter_map(ContentBlock::as_text).collect())
}

async fn summarize_all(client: &Client, paths: &[PathBuf]) -> Vec<(PathBuf, anyhow::Result<String>)> {
    futures::stream::iter(paths)
        .map(|path| async move { (path.clone(), summarize(client, path).await) })
        .buffer_unordered(64) // how many are *started*; the client decides how many are *sent*
        .collect()
        .await
}
```

Build the client with `Client::from_env()?.with_concurrency(4)` and at most four requests are in flight, however many futures `buffer_unordered` starts and however many other features share the client. Partial failure is a normal outcome: each result is paired with its path, so the caller can report which files failed and why, or retry just those.

**Try it.** Run `summarize_all` over a large directory with `with_concurrency(32)` and watch for 429s in the retry log. Then lower it until they stop. That number, for your key and model, is worth writing down.

## 6. What the Model Saw

For the failures in this chapter, often nothing: a request rejected with a 429 or a 529 never reached a model. What matters here is what the **service** saw, and the retry log shows it. Read the first log in section 5 as the provider would. Each line is a separate request with its own ID. The waits grow and are irregular (jitter). After the 429, the client waited exactly as long as `retry-after` asked, rather than its own shorter backoff. From the service's side, this client is well-behaved: it backs off when told to and doesn't arrive in lockstep with everyone else.

For refusals, the model did see the request and declined it. With fallbacks on, a second model may have seen it too, and the response says which one answered.

## 7. What the Code Guarantees

**Guaranteed by the code:**

- **Fatal errors fail immediately**, with their original error, status and request ID: bad keys, invalid requests and spend caps aren't retried. The tests show each reaching the server exactly once.
- **Every error variant has a retry decision**, because `classify` has no wildcard arm; a new variant doesn't compile until it gets one.
- **A call never runs past its deadline**, including retries and waits; a timed-out attempt is dropped, which closes its connection.
- **Retries back off exponentially with jitter**, and never sooner than a server's `retry-after`.
- **Retries happen in exactly one layer**, because there's no SDK underneath doing its own.
- **At most `n` requests are in flight** from a client built with `with_concurrency(n)`, across every task sharing it.
- **One failed item doesn't fail a batch**; failures are recorded per item.

**Not guaranteed: depends on the provider and the world.**

- **That a transient failure clears within the deadline.** During a long outage, `call` fails after its deadline. That's correct behaviour, and the caller must handle it.
- **That rate limits aren't hit.** The concurrency cap reduces the chance; other processes sharing the same key can still exhaust the bucket.
- **That a fallback model gives an equally good answer.** It's a different model, and refusal fallbacks route away from the model you chose.
- **That side effects aren't repeated** if code above `call` retries a whole step. That's what idempotency keys are for (chapter 10).

## 8. Observe

**Count failures by class, not just in total.** Log every attempt with its class (`Fatal`, `Transient`, `RateLimited`), status code and request ID. Then the questions that matter have quick answers:

- **Any fatal errors?** Each one is a bug or a misconfiguration. In a healthy system the rate should be zero, so alert on any.
- **Transient error rate?** A few per thousand is normal background. A sudden rise means the provider is struggling, or your network is.
- **429 rate?** Rising 429s mean you're approaching your limits: time to lower concurrency, spread work out, or ask for higher limits.

**Watch remaining quota.** Record `anthropic-ratelimit-input-tokens-remaining` from each response over time (exercise 5 captures it in `create`). What to look for: how close to zero you get at peak. If a batch job routinely drains the bucket, interactive users will hit 429s during that job.

**Track attempts per success.** One attempt per successful call is ideal; 1.05 is fine; 2.0 means half your requests are wasted retries, and the cost and latency of your system have quietly doubled.

## 9. Break It

### A retry storm, simulated

You don't need to overload a real service to see a retry storm. This simulation runs 500 clients against a service that accepts 50 requests per second and rejects the rest, each client allowed eight attempts, under three retry policies. Events are kept in a `BinaryHeap` ordered by time (wrapped in `Reverse`, since Rust's heap is a max-heap), with times in integer microseconds so they order exactly:

<!-- check: standalone -->
```rust
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

/// attempt number -> seconds to wait before the next attempt
type Policy = fn(u32, &mut StdRng) -> f64;

fn immediate(_attempt: u32, _rng: &mut StdRng) -> f64 {
    0.1
}

fn exponential(attempt: u32, _rng: &mut StdRng) -> f64 {
    (0.5 * 2f64.powi(attempt as i32)).min(30.0)
}

fn full_jitter(attempt: u32, rng: &mut StdRng) -> f64 {
    let ceiling = exponential(attempt, rng);
    rng.random_range(0.0..=ceiling)
}

/// Times in microseconds, so events order exactly in a heap of integers.
fn simulate(policy: Policy, clients: u32, capacity: u32, max_attempts: u32, seed: u64) -> (u32, u32, f64) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut events: BinaryHeap<Reverse<(u64, u32)>> = (0..clients)
        .map(|_| Reverse((rng.random_range(0..1_000_000), 0))) // all arrive in the first second
        .collect();
    let mut used: HashMap<u64, u32> = HashMap::new(); // accepted requests in each second
    let (mut attempts, mut done, mut last) = (0, 0, 0);
    while let Some(Reverse((t, n))) = events.pop() {
        attempts += 1;
        let second = used.entry(t / 1_000_000).or_default();
        if *second < capacity {
            *second += 1;
            done += 1;
            last = t;
        } else if n + 1 < max_attempts {
            let wait = (policy(n, &mut rng) * 1e6) as u64;
            events.push(Reverse((t + wait, n + 1)));
        }
    }
    (attempts, done, last as f64 / 1e6)
}

fn main() {
    let policies: [(&str, Policy); 3] = [
        ("retry after 0.1 s", immediate),
        ("exponential backoff", exponential),
        ("backoff + full jitter", full_jitter),
    ];
    for (name, policy) in policies {
        let (a, d, t) = simulate(policy, 500, 50, 8, 1);
        println!("{name:24} attempts {a:5}   succeeded {d:3}/500   last success at {t:5.1} s");
    }
}
```

(One line written the obvious way, `rng.random_range(0.0..=exponential(attempt, rng))`, doesn't compile: it borrows `rng` mutably twice in one expression. Computing the ceiling first is the fix the compiler suggests.) With seed 1:

```console
retry after 0.1 s        attempts  3477   succeeded 100/500   last success at   1.0 s
exponential backoff      attempts  2178   succeeded 500/500   last success at  62.0 s
backoff + full jitter    attempts  2320   succeeded 500/500   last success at  29.6 s
```

One seed is one sample, and this simulation is sensitive to how the first wave happens to fall, so the reference crate also runs seeds 1 to 100 and summarizes:

| Policy | Clients that failed (of 50,000) | Last success, median | Range over 100 seeds |
|---|---|---|---|
| retry after 0.1 s | 40,000 | 1.0 s | 1.0 s every time |
| exponential backoff | 0 | 32.5 s | 32.0–62.0 s |
| backoff + full jitter | 7 | 26.7 s | 19.4–36.9 s |

![Retry storm: synchronized retries waste capacity; jitter spreads them out](../diagrams/ch05-storm.svg)

Immediate retries were a disaster every time: each client burned all eight attempts within about a second, the service could accept only 100 requests in that time, and **400 of the 500 clients failed**. The service had plenty of capacity over the following seconds; the clients had simply given up by then.

Exponential backoff got everyone through, but slowly. Without jitter, clients that failed together waited exactly the same time and came back together: each wave slammed into the 50-per-second limit, most of it was rejected, and the seconds between waves went unused (the diagram's top panel). The waits double (0.5, 1, 2, 4, 8, 16 s, then the 30 s cap), so in the diagram's run the later waves land around 7, 15 and 31 seconds. Most runs finish in the wave near 32 s; when a few stragglers miss it, they wait the capped 30 s for the next, which is why some runs finish at 62 s.

Full jitter finished in a median of 26.7 seconds, about 18% sooner, by spreading retries across the seconds that synchronized clients left idle. It isn't free. Its random waits are sometimes very short, and over 100 runs, 7 clients out of 50,000 drew short waits often enough to use all eight attempts while the service was saturated. Exponential backoff never lost one. That's the trade in miniature: jitter is better for the service and for the typical client, and a few unlucky clients pay for it, which is why real policies combine jitter with a deadline rather than a small attempt count. The best possible time is 10 seconds (500 requests at 50 per second). Try changing the capacity, the number of clients, the attempt limit and the cap to see how the gap moves.

### Retry a timed-out attempt immediately

The first version of `call` in the reference crate handled an attempt timeout separately: log it and `continue`, straight to the next attempt. It looked harmless. The test against a server that accepts connections and never answers showed what it did:

```text
[attempt 1 failed (Transient: attempt timed out); retrying in 0.0s]
[attempt 2 failed (Transient: attempt timed out); retrying in 0.0s]
[attempt 3 failed (Transient: attempt timed out); retrying in 0.0s]
silent: 3.50s; deadline exceeded after 4 attempt(s); last error: None
```

No backoff, no attempt limit (the `continue` skipped both checks), and no error to report at the end. A service that's slow because it's overloaded would get a fresh request the instant each one times out: a retry storm from one client. The fix was to stop treating the timeout as special: it becomes `Error::Timeout`, goes through `classify`, and gets the same backoff and limits as everything else. Adding the variant also made `classify` stop compiling until the new case was handled, which is the exhaustive `match` earning its keep. After the fix:

```text
[attempt 1 failed (Transient: attempt timed out after 1s); retrying in 0.1s]
[attempt 2 failed (Transient: attempt timed out after 1s); retrying in 0.3s]
silent: 3.40s; deadline exceeded after 3 attempt(s); last error: Some(Timeout(1s))
```

The lesson generalizes: every special path through a retry loop is a place where one of its guarantees can go missing. Route every failure through the same decision.

### No deadline

Remove the `timeout_at` and point `tern` at a host that accepts connections but never responds (the silent fake server, or `nc -l 9999` with the base URL `http://127.0.0.1:9999`). What to look for: the call hangs, indefinitely, and so does whatever was waiting on it. `reqwest` has no overall timeout unless you set one. A missing timeout is the most common way an AI feature "freezes".

### Retry a side effect

Write a function that calls the model to draft a ticket, then appends it to a `tickets.json` file, then returns an error on purpose (simulating a crash after the write). Wrap the *whole function* in a retry loop. What to look for: the ticket appears in the file twice. The model call was safe to retry; the step containing a side effect wasn't. Retry the call, not the step, or record each action with an ID and skip ones already done.

### Retry a doomed request

Send an invalid request (say, an empty `messages` list) through a naive loop that retries every error five times. What to look for: five identical 400 errors and several seconds of waiting for nothing, and an error report that says "failed after 5 retries" instead of "your request is invalid". Classification first, then retries.

## 10. Improve It

**Separate traffic by priority.** Interactive requests (a user waiting) and background requests (batch summaries, evals) shouldn't compete for one rate limit unprotected. Give background work its own `Client` with a lower `with_concurrency`, run it through the Batches API (chapter 19), or use a separate API key and workspace with its own limits.

**Shed load instead of queueing forever.** When `tern` becomes a server (chapter 18), a request that will certainly miss its deadline should be rejected immediately, not queued. `Semaphore::try_acquire` returns at once if no permit is free: a fast "busy, try again" is better than a slow timeout.

**Use a circuit breaker for sustained failure.** If the last twenty calls all failed with overload errors, the next one probably will too. A circuit breaker stops sending for a short cooling-off period after a run of failures, then lets a single trial request through. It protects both you (no pile-up of waiting calls) and the provider.

**Fall back deliberately.** On sustained overload, switching to a different model can keep a feature working, at a cost: different quality, a different cache (chapter 11), possibly different behaviour with your prompts. Make the fallback a decision recorded in the transcript, measured by evals like any other model change (chapter 21), not a silent swap.

**Make every response attributable.** Log the request ID, model, attempt number and failure class for every attempt. When something goes wrong at 3 a.m., the log is the only witness.

## 11. Exercises

1. Add a `CallError::TooLarge` variant for a 413, still not retried, so `tern` can respond by trimming its input. What should it trim first? What does the compiler make you update?
2. Add a retry budget to `Client`: across the whole process, allow retries to be at most 20% of first attempts in any one-minute window. When the budget is spent, fail immediately. Use atomics or a `Mutex`, since every task shares the client. Why does this protect a struggling service better than per-call limits alone?
3. Modify the simulation to add a fourth policy: full jitter plus honouring a server-provided `retry-after` that tells each client when its next slot is free. How close does it get to the 10-second ideal? Run it over 100 seeds before believing the answer.
4. Hold the concurrency permit for the whole of a streaming response: make `post` return the permit (an `OwnedSemaphorePermit`, via `acquire_owned` on the `Arc<Semaphore>`) and store it in `EventStream`, so it's released when the stream is dropped.
5. Capture the `anthropic-ratelimit-*` headers in `create` into a `RateLimit` struct on `Response` (marked `#[serde(skip)]`), and log the remaining input tokens after each call in `summarize_all`. How quickly does the quota fall, and how many concurrent requests could you run without hitting zero?
6. Add fallback support: a `betas: Vec<String>` field on `Request`, skipped by serde and sent as the `anthropic-beta` header, and an optional `fallbacks` field. Test the header with the fake server by making it echo the headers it received.
7. Implement a circuit breaker (closed, open, half-open) and wire it into `call`. Test it against the fake server scripted to fail 30 times and then recover, using `tokio::time::pause()` so the test doesn't actually wait for the cooling-off period.

## 12. Checkpoint

You should now be able to answer these:

- What are the three kinds of failure, and what should code do for each?
- Why is a spend-cap 429 treated differently from a rate-limit 429?
- Why does `classify` have no wildcard arm?
- What is a retry storm, and how do backoff and jitter each help? What did the simulation show about each, across 100 seeds, and what does jitter cost?
- What's the difference between a timeout and a deadline, how does `call` enforce both, and what happens to a request future when its timeout fires?
- Why does the concurrency limit live in the client, and why is it `let _permit` and not `let _`?
- Why is retrying a model call safe while retrying a step with side effects isn't?

This completes Part I. [Chapter 6](06-composing-calls.md) starts composing calls into workflows: chains, routers and parallel fan-out, all driven by your code rather than the model.
