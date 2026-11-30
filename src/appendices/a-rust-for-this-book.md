# A. Rust for This Book

This book assumes you can read and write everyday Rust: ownership and borrowing, enums and `match`, traits, `Result` and `?`, basic `async`/`await`, and Cargo. This appendix covers the parts it leans on hardest, which are also the parts many Rust programmers have used least: **ownership across `.await`**, **trait objects and generics together**, **serde beyond `#[derive]`**, and **Tokio**: tasks, cancellation, streams and shared state. AI systems spend most of their time waiting on the network for a model, so how you wait, and how you run many waits at once, matters more here than in most Rust code. And because the model is an untrusted component, the types around it are where many of the book's guarantees live.

Read the sections you need. Each one ends with the chapters that depend on it.

This page is a map of what the book's code needs. The pages after it, [A.1](a1-ownership-in-async-code.md) to [A.10](a10-cargo-and-tooling.md), go further, each on one topic, with samples that compile (every one is checked) and measurements where a claim about cost needs one.

## Setup

The book uses the stable toolchain from `rustup`, edition 2024, and was checked with Rust 1.100.1:

```console
$ rustup update stable
$ cargo new tern && cd tern
$ cargo add tokio --features full
$ cargo add reqwest --no-default-features --features json,rustls,stream
$ cargo add serde --features derive
$ cargo add serde_json anyhow thiserror futures
$ cargo add --dev proptest
$ cargo test
$ cargo clippy --all-targets
```

`Cargo.lock` pins every transitive dependency to an exact version, so a teammate (or a CI machine, or you in six months) gets the same build. For a binary like `tern`, commit it. Later chapters add crates as they need them (`sha2` in chapter 3, `schemars` in chapter 4, `rand` in chapter 5, `syn` in chapter 7, `regex` in chapter 8, `axum` in chapter 18, `tracing` and `opentelemetry` in chapter 20, `rmcp` in chapter 22), each with `cargo add` at the point it's introduced.

## Ownership across `.await`

An `async fn` compiles to a state machine that holds every local variable alive across each `.await`. That one fact explains most of the friction:

- A future passed to `tokio::spawn` must be `'static` (it may outlive the function that spawned it) and `Send` (it may move between worker threads). So spawned work **owns** its data: clone an `Arc`, move a `String` in with `async move`.
- A value held across an `.await` is part of the future. If it isn't `Send` (a `std::sync::MutexGuard`, an `Rc`), the future isn't either, and `tokio::spawn` refuses it.

```rust
use std::sync::Arc;

async fn summarize(client: Arc<reqwest::Client>, files: Vec<String>) -> Vec<usize> {
    let mut handles = Vec::new();
    for file in files {
        let client = Arc::clone(&client); // each task owns a handle to the shared client
        handles.push(tokio::spawn(async move {
            let _ = &client;
            file.len() // stands in for a request about `file`
        }));
    }
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap_or(0));
    }
    out
}
```

A.1 works through the patterns (`Arc` and clone-before-move, scoped borrowing with `join_all`, what `'static` does and doesn't mean) and the compiler errors that lead to them. Used in: chapters 1, 5, 6, 10, 14, 18.

## Traits: generics and `dyn`

The book uses both kinds of polymorphism, often for the same trait. **Generics** (`fn run<S: Sandbox>(s: &S)`) are resolved at compile time: fast, and able to use `async fn` in traits directly. **Trait objects** (`Box<dyn Tool>`) are resolved at run time: one `Vec` can hold tools of different types. A trait with an `async fn` isn't `dyn`-compatible, so chapter 10 has two traits, a friendly one for writing tools and an object-safe one for storing them, joined by a blanket `impl` (the `+ Send` on the first trait's future is what lets the second box it):

```rust
use futures::future::BoxFuture;

trait TypedTool: Send + Sync {
    // Pleasant to implement: write `async fn run` in each impl.
    fn run(&self, input: String) -> impl Future<Output = String> + Send;
}

trait Tool: Send + Sync {
    fn call<'a>(&'a self, input: String) -> BoxFuture<'a, String>; // possible to store
}

impl<T: TypedTool> Tool for T {
    fn call<'a>(&'a self, input: String) -> BoxFuture<'a, String> {
        Box::pin(self.run(input))
    }
}
```

A.2 explains why, and when to use which. Used in: chapters 1, 4, 8, 10, 15, 18, 21, 22.

## Errors: `thiserror` and `anyhow`

Library code (the `claude` client, the tools) defines its errors as enums with `thiserror`, so callers can `match` on them: chapter 5's retry logic depends on telling a 429 from a 400. Application code (the CLI, tests, one-off programs) uses `anyhow::Result`, which carries any error plus context. A.3 covers both, and the rule for choosing. Used in: chapters 1, 5, 9, 10.

## serde

Everything that crosses the wire goes through serde: requests, responses, tool inputs, stream events, configuration. The book uses most of its attributes: `rename_all`, `tag`, `untagged`, `skip_serializing_if`, `default`, `deny_unknown_fields`, `flatten`, and `#[serde(other)]`. Chapter 1's open enums (a `Known` variant and an `Other(Value)` fallback) are the most important pattern in the book's client. A.4 covers enum representations, the attributes and their sharp edges. Used in: every chapter.

## Tokio

`tern` runs on Tokio's multi-threaded runtime. The pieces the book uses: `tokio::spawn` and `JoinSet` for concurrent work, `join_all` for combining futures, `Semaphore` for limits, `oneshot` channels and `Notify`, `time::timeout` for deadlines, `spawn_blocking` for work that would block a worker thread, and `process::Command` for running programs. A.5 covers the runtime model, cancellation (dropping a future is cancelling it) and the rule against blocking, with measurements. Used in: chapters 1, 2, 5, 6, 10, 13, 15, 18.

## Streams

A `Stream` is the async version of an `Iterator`. Chapter 2 builds one from SSE bytes; chapter 8 uses `buffer_unordered` to run eval cases with a bounded number of workers; chapter 18 builds one with `unfold` to follow an event log. A.6 covers creating, combining and consuming streams. Used in: chapters 2, 8, 18.

## Shared state

`Arc<Mutex<T>>` appears throughout: the version map in chapter 10, the run registry in chapter 18. The rules: use `std::sync::Mutex` unless you must hold the lock across an `.await` (and try hard not to), keep critical sections short, and prefer owning state in one task and sending it messages. A.7 covers locks, atomics and channels, with a measurement that may surprise you. Used in: chapters 5, 10, 12, 17, 18.

## Performance, testing, tooling

A.8 measures the costs that come up in the book (compiling a regex, cloning a large string, parsing JSON into `Value` or into a struct) and shows how to profile. A.9 covers testing without calling the model: unit tests, fakes behind traits, local mock servers, and property-based tests with `proptest`. A.10 covers Cargo: workspaces, features, profiles, vendoring for offline builds (chapter 15's sandbox), and the tools worth running in CI.

## Further reading

Appendix D's last section lists the books and documentation worth reading next, starting with Jon Gjengset's *Rust for Rustaceans*.
