# A.3 Errors: `thiserror` and `anyhow`

`tern` deals with more kinds of failure than most programs: the network, the API's rate limits and overloads, malformed model output, tools that fail, sandboxes that don't start, and code that panics. Some of those failures are for the program to handle (retry a 529), some are for the model to see (a tool error it can fix), and some are for a person (a configuration file that doesn't parse). Rust's `Result` carries all of them; this page is about choosing error types so each kind reaches the right handler.

## Two crates, two jobs

The ecosystem has settled on a split:

- **`thiserror`** derives `std::error::Error` for your own types, usually enums. Use it in **library code**: the `claude` client, the tools, anything whose callers need to *decide something* based on which error occurred.
- **`anyhow`** provides one error type, `anyhow::Error`, that can hold any error plus a chain of context. Use it in **application code**: `main`, the CLI, tests, one-off programs, where errors are reported rather than handled.

The test for which to use: will a caller `match` on this error? Chapter 5's retry logic matches on the client's `Error` to tell a 429 (retry after the delay the server asked for) from a 400 (never retry), so the client's error is a `thiserror` enum. Nothing matches on "the configuration file couldn't be loaded"; it's printed and the program exits, so `anyhow` is enough.

## `thiserror`: errors callers can match on

```rust
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("HTTP transport: {0}")]
    Http(#[from] reqwest::Error),
    #[error("API error {status} (request {request_id:?}): {body}")]
    Api { status: u16, request_id: Option<String>, body: String },
    #[error("response didn't match the expected shape: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("attempt timed out after {0:?}")]
    Timeout(std::time::Duration),
}

impl Error {
    /// Chapter 5: which failures are worth another attempt.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Http(e) => e.is_connect() || e.is_timeout(),
            Error::Api { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            Error::Timeout(_) => true,
            Error::Decode(_) => false,
        }
    }
}
```

Three attributes do most of the work:

- `#[error("…")]` writes the `Display` implementation, with fields interpolated by name or position.
- `#[from]` writes a `From` impl, so `?` converts a `reqwest::Error` into `Error::Http` automatically. It also marks the field as the error's *source*.
- `#[source]` (not shown) marks a field as the underlying cause without generating `From`. Use it when the same source type appears in several variants, so `?` couldn't know which variant to pick.

Matching on the enum is exhaustive, so `is_transient` stops compiling when someone adds a variant without deciding whether it's retryable. That's the main reason to prefer an enum over a string for errors that drive decisions.

## Sources and context

An error's **source** is the error that caused it; following `source()` repeatedly gives a chain from the outermost description to the root cause. A good error message is that whole chain: "loading tern's configuration: reading /etc/tern.json: No such file or directory". Each layer adds what *it* knows (which operation, which file) and nothing else.

`anyhow`'s `.context()` adds a layer, and `{:#}` prints the whole chain on one line:

```rust
use anyhow::Context;

#[derive(Debug, thiserror::Error)]
enum ConfigError {
    #[error("reading {path}")]
    Read { path: String, #[source] source: std::io::Error },
    #[error("parsing {path}")]
    Parse { path: String, #[source] source: serde_json::Error },
}

fn load(path: &str) -> Result<serde_json::Value, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read { path: path.into(), source })?;
    serde_json::from_str(&text).map_err(|source| ConfigError::Parse { path: path.into(), source })
}

fn start(path: &str) -> anyhow::Result<()> {
    let config = load(path).context("loading tern's configuration")?;
    anyhow::ensure!(config.get("model").is_some(), "the configuration names no model");
    Ok(())
}
```

Called with a missing file and then a truncated one, and printed four ways (from a run of this code):

```text
Display  {}:   loading tern's configuration
Alternate {:#}: loading tern's configuration: reading /tmp/does-not-exist.json: No such file or directory (os error 2)
chain: ["loading tern's configuration", "reading /tmp/does-not-exist.json", "No such file or directory (os error 2)"]
downcast: a read error

Alternate {:#}: loading tern's configuration: parsing /tmp/tern-bad.json: EOF while parsing a value at line 1 column 10

Debug {:?}:
loading tern's configuration

Caused by:
    0: parsing /tmp/tern-bad.json
    1: EOF while parsing a value at line 1 column 10
```

Plain `{}` prints only the outermost layer, which is almost never what you want in a log line: use `{:#}` (the book does, everywhere an error is logged or shown to a model). `{:?}` prints the multi-line "Caused by" form, which is what `main` prints when it returns an `Err`. And `downcast_ref::<ConfigError>()` finds the typed error even under a context layer, so code that does need to decide can still get at it.

Notice where the context comes from. `ConfigError`'s messages say what failed (`reading {path}`) and *don't* repeat the source's message; the chain supplies that. A `#[error("reading {path}: {source}")]` would print the I/O error twice under `{:#}`.

## Errors the model sees

Tool errors are a third audience. When a tool fails, the agent loop sends the model a `tool_result` with `is_error: true` and a message it can act on (chapter 9). That message should read like advice to a colleague ("no file at src/parser.rs; did you mean src/parse.rs?"), not like a stack trace. `tern`'s tools return their own `ToolError` enum, with an `InvalidArgs` variant for inputs that didn't parse and a `Failed` variant for everything else, and the loop formats it with `{}`, because the model needs the message, not the source chain of internal types.

The rule from chapter 9 applies to every layer: decide who reads the error, and write it for them.

## Panics

A panic is for bugs: a broken invariant, an index out of bounds, an `unwrap` on something that "can't" fail. It unwinds the current thread (or task) and runs destructors on the way. In `tern`, two places turn panics back into errors, deliberately:

- **Tool dispatch** wraps each call in `catch_unwind` (`futures::FutureExt::catch_unwind` for async calls), so a bug in one tool becomes an error result for the model instead of killing the run (chapter 9).
- **Spawned tasks**: a panic inside a `tokio::spawn`ed task doesn't crash the program. The task's `JoinHandle` resolves to `Err(JoinError)` with `is_panic()` true. Chapter 18's supervisor turns that into a `failed` event.

Outside those boundaries, let panics be panics: catching them everywhere hides bugs. And don't use them for expected failures: a model returning malformed JSON is expected, so it's a `Result`, never an `unwrap`.

`expect("…")` is `unwrap` with a message, and the message should say *why the value can't be absent*: `.expect("the semaphore is never closed")`, not `.expect("semaphore failed")`. When it fires, the message tells you which assumption broke.

## `Box<dyn Error>` and when to define your own

`Box<dyn std::error::Error + Send + Sync>` is the standard library's "any error". It works, and `anyhow::Error` is a better version of it for applications (a single pointer instead of two, context, backtraces, downcasting). In library code, prefer your own enum even when it has a variant that wraps "anything else", because the enum documents what can go wrong.

Add `Send + Sync` to any boxed error that might cross a task boundary: `tokio::spawn`'s future must be `Send`, and an error held across an `.await` is part of it.

## Takeaways

- `thiserror` for errors callers match on; `anyhow` for errors that are reported.
- Each layer adds its own context and doesn't repeat its source's message; print chains with `{:#}`.
- An exhaustive `match` on an error enum is how retry and handling decisions stay correct as variants are added.
- Tool errors are written for the model; operator errors for people; neither should be a raw debug dump.
- Panics are for bugs; catch them only at deliberate boundaries (tool dispatch, task supervisors).
