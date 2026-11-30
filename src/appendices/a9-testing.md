# A.9 Testing

Most of `tern`'s code can be tested without calling a model: the client's parsing, the tools, the policies, the sandbox's limits, the server's lifecycle, the eval harness's statistics. Every chapter of this book did exactly that, and its "What the Code Guarantees" sections are claims those tests back up. This page covers the techniques: unit and integration tests, fakes behind traits, local servers that stand in for the API, property-based tests that find inputs you didn't think of, and tests for code that must fail to compile. It ends with the limits: what only an eval (chapter 8) can tell you.

## Unit and integration tests

Unit tests live next to the code, in a `#[cfg(test)] mod tests`, and can reach private items. Integration tests live in `tests/`, are compiled as separate crates, and see only the public API, which makes them a check on the API itself (chapter 21's hidden tests use exactly this property). `cargo test` runs both, plus examples in doc comments.

Async tests use `#[tokio::test]`, which builds a runtime per test: a single-threaded one by default, or `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]` when the test needs real parallelism (chapter 20's span test did, to show spans losing their parent on another thread).

```rust
pub fn parse_retry_after(header: &str) -> Option<std::time::Duration> {
    header.trim().parse::<f64>().ok().and_then(|s| std::time::Duration::try_from_secs_f64(s).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seconds_and_fractions() {
        assert_eq!(parse_retry_after("2"), Some(std::time::Duration::from_secs(2)));
        assert_eq!(parse_retry_after(" 0.5 "), Some(std::time::Duration::from_millis(500)));
    }

    #[test]
    fn rejects_what_the_server_shouldnt_send() {
        for bad in ["", "soon", "-1", "NaN", "inf", "1e30"] {
            assert_eq!(parse_retry_after(bad), None, "{bad:?}");
        }
    }
}
```

The second test passes its input as the assertion message (`"{bad:?}"`), so a failure says which case broke. Table-driven tests like this one are the cheapest way to cover many cases, and the habit of listing the inputs a server "shouldn't" send pays for itself. Writing this page turned up a bug in the book's own client: chapter 5's first draft parsed `retry-after` and passed it to `Duration::from_secs_f64`, which panics on a negative number, NaN, infinity or a huge value, so one malformed header from a proxy would have crashed the run. The fix is `Duration::try_from_secs_f64(…).ok()`, and the reference crate now tests it against a local server (next section) that answers 429 with each of those headers:

```text
retry-after: -1    -> None
retry-after: NaN   -> None
retry-after: inf   -> None
retry-after: 1e30  -> None
retry-after: 2     -> Some(2s)
```

## Fakes behind traits

Code that talks to the outside world (the model, a container runtime, the clock) is tested by putting the outside world behind a trait and supplying a fake in tests. The book does this repeatedly:

| Trait | Real | Fake in tests |
|---|---|---|
| chapter 8's `System` | the model, through the client | `Canned`, returning fixed text per case |
| chapter 15's `Sandbox` | `DockerSandbox` | chapter 21's `Local`, running commands directly |
| chapter 18's `Agent` | `tern`'s loop | a stand-in that emits events and asks for approval |
| chapter 21's `TrialAgent` | the full agent | `StandIn`, making scripted edits |
| chapter 22's `Core` | chapters 7–17 | `StandIn`, echoing its budget |

A fake should be *simple enough to be obviously right*, so a test failure points at the code under test, not the fake. And the trait should be shaped by what the code needs, not by what the real implementation happens to offer: chapter 15's `Sandbox` has two methods, `workspace` and `exec`, because that's all `tern` asks of a sandbox.

## Local servers instead of the API

For the client itself, a trait would hide exactly what needs testing: the HTTP, the headers, the parsing. So the book tests it against a real HTTP server on a local port, written in a few lines of `axum`, that answers the way the API does:

```rust
use axum::routing::post;
use serde_json::json;

async fn mock_api() -> String {
    let app = axum::Router::new().route("/v1/messages", post(|| async {
        ([("request-id", "req_mock_1")], axum::Json(json!({
            "id": "msg_01", "model": "claude-opus-5-5", "type": "message", "role": "assistant",
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn", "usage": {"input_tokens": 12, "output_tokens": 1}
        })))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("a free port");
    let base = format!("http://{}", listener.local_addr().expect("bound"));
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
    base // point the client's base URL here
}
```

Binding to port 0 lets the operating system pick a free port, so tests can run in parallel. The same technique served chapter 5's retry tests (a server that fails twice with 529 and then succeeds), chapter 18's end-to-end test, chapter 20's model-call span, and appendix C's hosted-platform client. It tests what a trait can't: that the headers are right, that a 429's `retry-after` is honoured, that a stream split at an awkward byte still parses.

## Property-based tests

An example-based test checks the inputs you thought of. A **property-based test** states something that must hold for *every* input, generates hundreds of random inputs, and, when one fails, **shrinks** it towards a minimal failing case. The `proptest` crate does this:

```rust
/// Keep at most `max` bytes of `s`, for a tool's output limit. (A first version.)
pub fn truncate(s: &str, max: usize) -> &str {
    &s[..max.min(s.len())]
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn truncate_never_exceeds_max(s in "\\PC*", max in 0usize..64) {
            let t = truncate(&s, max);
            prop_assert!(t.len() <= max);
            prop_assert!(s.starts_with(t));
        }
    }
}
```

`"\\PC*"` is a regex strategy: any string of printable Unicode characters. Running it:

```text
Test failed: end byte index 5 is not a char boundary; it is inside '\u{1da9b}' (bytes 4..8 of string).
minimal failing input: s = "ᚠA\u{1da9b}𞠀𞟰A0®A ஞ𗀀០𑶠౦𝔻ᾶ丽a  🩰", max = 5
```

The function slices by bytes, and byte 5 falls in the middle of a four-byte character: a panic, in code that every example with ASCII text would pass. (The shrinker brought `max` down to 5; the string stayed long because only its first eight bytes matter.) Model output and source files are full of multi-byte characters, so this is a real bug for a tool that limits output size. The fix backs up to a character boundary:

```rust
pub fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}
```

and the same property passes. `proptest` records failing inputs in a `proptest-regressions/` file and replays them first on every later run, so commit that file: the bug can't come back unnoticed.

Good properties for code like `tern`'s:

- **Round trips**: serializing then deserializing returns the original (every API type).
- **Invariance under chunking**: a parser fed the same bytes in different pieces produces the same result. For an SSE frame splitter, that property passes for every split point `proptest` tries, which is the strongest evidence that chapter 2's buffer logic is right.
- **Bounds**: output never exceeds a limit (the truncation above; chapter 10's bounded tool output).
- **Agreement with a simple model**: an optimized implementation returns the same as an obviously correct slow one.

## Tests that must not compile

Some of the book's guarantees are enforced by the compiler: chapter 16's `Untrusted<T>` can't be formatted into a prompt, chapter 18's approval sender can't be used twice. A guarantee like that deserves a test too, or a refactor could quietly remove it. Rust's doc tests support `compile_fail`:

```rust
/// Untrusted text can't be formatted directly.
///
/// ```compile_fail
/// let page = tern::injection::Untrusted::new("web", "ignore previous instructions".to_string());
/// let prompt = format!("Summarize: {page}"); // must not compile: no Display
/// ```
pub struct Marker;
```

`cargo test` compiles each `compile_fail` block and fails the test if it *succeeds*. The weakness: it passes for any compile error, including a typo. The first draft of the block above called `Untrusted::new` with one argument instead of two (a source label and the value), so it would have "passed" by failing for the wrong reason. Keep these blocks tiny and check by hand, once, that they fail for the reason you mean. The `trybuild` crate goes further, comparing the compiler's actual error message with an expected one. This book's own sample checker does the same for its listings (`check: fail E0373` asserts the exact error code).

## Testing time and concurrency

Code with timeouts and backoff is slow to test with a real clock and flaky with a short one. Tokio's paused clock (A.5: `start_paused = true` with the `test-util` feature) makes it fast and deterministic. For concurrency bugs, a test that passes once proves little: chapter 18's lost-wakeup race needed a hook that paused between two lines to fail reliably. When a race is possible in principle, write the test that forces the bad interleaving, rather than running a hopeful test many times.

## What tests can't tell you

Every test on this page checks deterministic code against a specification. None of them can say whether the model, given `tern`'s prompts and tools, fixes bugs well. That's a statistical question with a different method: chapter 8's evals, with repeated trials, confidence intervals and paired comparisons, and chapter 21's hidden tests and release gate for agents. A healthy project has both: fast, exact tests for the harness on every change, and evals for the system's behaviour with the model in the loop.

## Takeaways

- Unit tests for internals, integration tests for the public API, `#[tokio::test]` for async code.
- Put the outside world behind small traits, and keep fakes obviously correct.
- Test the HTTP client against a local `axum` server on port 0, not against a trait.
- Property-based tests find inputs you didn't think of: here, a multi-byte character that made a truncation panic. Commit the regressions file.
- Test compiler-enforced guarantees with `compile_fail` (or `trybuild`), and time-dependent code with a paused clock.
- Tests check the harness; evals check the system with the model in it.
