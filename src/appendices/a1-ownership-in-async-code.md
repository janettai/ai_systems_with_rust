# A.1 Ownership in Async Code

Ownership rules are the same in async code as anywhere else. What changes is *how long things live*: an `async fn` doesn't run when you call it, it returns a future, and the future holds every local variable it needs until it finishes. Spawned futures can outlive the function that created them, and the runtime can move them between threads. This page works through what that means, using the errors the compiler gives when you get it wrong.

## A future is a struct of its locals

Calling an `async fn` runs none of its body. It builds a value, a state machine with one state per `.await`, and each state stores the variables that are alive across that `.await`. Roughly, this:

```rust
async fn ask(client: &reqwest::Client, question: String) -> usize {
    let prompt = format!("Q: {question}");
    let _ = client;
    tokio::time::sleep(std::time::Duration::from_millis(1)).await; // the request, in real code
    prompt.len()
}
```

compiles to an enum whose "waiting at the sleep" variant holds `client` (a reference), `prompt` (a `String`) and the sleep future. Two consequences follow, and the rest of this page is about them:

1. **The future borrows whatever its arguments borrow.** `ask`'s future contains `&reqwest::Client`, so it can't outlive the client.
2. **The future is `Send` only if everything it holds across an `.await` is `Send`.**

## Why spawned work must own its data

`tokio::spawn` takes a future and runs it as an independent task. The task may still be running after the function that spawned it has returned, so its future must be `'static`: it must not borrow anything from the spawner's stack.

<!-- check: fail E0373 -->
```rust
#[tokio::main]
async fn main() {
    let notes = String::from("draft");
    let handle = tokio::spawn(async { println!("{notes}") });
    handle.await.unwrap();
}
```

```text
error[E0373]: async block may outlive the current function, but it borrows `notes`, which is owned by the current function
  = note: async blocks are not executed immediately and must either take a reference or ownership of outside variables they use
help: to force the async block to take ownership of `notes` (and any other referenced variables), use the `move` keyword
```

The `await` on the next line doesn't help: the compiler doesn't know the task finishes before `main` moves on, because nothing in `spawn`'s signature says so. `async move` moves `notes` into the future, and the future then owns it.

`'static` is a bound on what the type may *borrow*, not on how long the value lives. A `String` is `'static` (it borrows nothing), even though it's dropped when the task ends. A `&str` pointing into a local isn't.

## Sharing: `Arc` and clone-before-move

When several tasks need the same thing (an HTTP client, a configuration, a cache), wrap it in `Arc` and give each task its own handle. Cloning an `Arc` copies a pointer and increments a counter; the data isn't copied.

```rust
use std::sync::Arc;

struct Config {
    model: String,
}

async fn fan_out(config: Arc<Config>, files: Vec<String>) {
    let mut set = tokio::task::JoinSet::new();
    for file in files {
        let config = Arc::clone(&config); // a new handle, moved into this task
        set.spawn(async move { format!("{}: {file}", config.model) });
    }
    while let Some(done) = set.join_next().await {
        let _ = done;
    }
}
```

The `let config = Arc::clone(&config);` line before `async move` is the idiom. Shadowing the name keeps the body readable, and `Arc::clone(&x)` rather than `x.clone()` tells the reader it's a cheap handle copy, not a deep clone. `tern`'s `Client` is cheap to clone for the same reason: `reqwest::Client` is an `Arc` around its connection pool, so every clone shares the pool.

## Borrowing without spawning

Spawning isn't the only way to run things concurrently. `futures::future::join_all` (and `tokio::join!`, and `FuturesUnordered`) poll several futures *inside the current task*. They don't need `'static`, because they're done before the current function returns, so the futures can borrow:

```rust
async fn line_count(path: &str) -> usize {
    tokio::fs::read_to_string(path).await.map(|s| s.lines().count()).unwrap_or(0)
}

async fn count_all(paths: &[String]) -> Vec<usize> {
    // Each future borrows from `paths`; no Arc, no clone, no spawn.
    futures::future::join_all(paths.iter().map(|p| line_count(p))).await
}
```

This is how chapter 10 runs read-only tool calls concurrently: the futures borrow the tools and the inputs, and all of them finish within the turn. The trade-off is that they share one task, so they make progress concurrently but not in parallel on several threads. For I/O-bound work like model calls and file reads, that's all you need. Chapter 20 found a second benefit: tracing spans follow work polled in place, but not work spawned onto a new task.

## `Send`: what you hold across `.await`

On the multi-threaded runtime, a task may be suspended on one thread and resumed on another, so `tokio::spawn` requires `Send`. Anything the future holds across an `.await` is part of it. The classic mistake is a lock guard:

<!-- check: skip -->
```rust
use std::sync::Mutex;

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

async fn record(line: String) {
    let mut log = LOG.lock().unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1)).await; // the guard is held here
    log.push(line);
}

#[tokio::main]
async fn main() {
    tokio::spawn(record("x".into())).await.unwrap();
}
```

```text
error: future cannot be sent between threads safely
    = help: within `impl Future<Output = ()>`, the trait `Send` is not implemented for `std::sync::MutexGuard<'_, Vec<String>>`
note: future is not `Send` as this value is used across an await
note: required by a bound in `tokio::spawn`
```

The error is the compiler doing you a favour. A `std::sync::MutexGuard` held across an `.await` blocks every other task that wants the lock, for as long as the await takes, and on a busy runtime that can deadlock. The fix is almost always to end the guard's scope before awaiting:

```rust
use std::sync::Mutex;

static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());

async fn record(line: String) {
    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    LOG.lock().unwrap().push(line); // locked and released within one statement
}
```

One subtlety: the guard must be *dropped*, not just unused. A guard bound with `let` lives to the end of its block even if you never touch it again, so put the locked section in its own block, or call `drop(guard)` before the `.await`. A.7 covers when you genuinely need to hold a lock across an await (rarely), and `tokio::sync::Mutex` for that case.

## Moving out, and using again

A value moved into a task is gone from the spawner. The compiler catches the second use:

<!-- check: fail E0382 -->
```rust
#[tokio::main]
async fn main() {
    let files = vec![String::from("a.rs")];
    let task = tokio::spawn(async move { files.len() });
    println!("{}", files.len());
    let _ = task.await;
}
```

The fixes are the usual ones: clone before moving if both sides need it, get the value back from the task (`JoinHandle<T>` returns whatever the future returns), or share it through an `Arc` if it's large and read-only.

## Lifetimes in async signatures

An `async fn` that takes references returns a future that borrows them. Most of the time that's invisible. It surfaces when you store or return futures, which is what boxed futures in trait objects do (A.2). A function returning a boxed future that borrows `self` says so with a lifetime:

```rust
use futures::future::BoxFuture;

struct Tool {
    name: String,
}

impl Tool {
    fn call<'a>(&'a self, input: &'a str) -> BoxFuture<'a, String> {
        Box::pin(async move { format!("{} got {input}", self.name) })
    }
}
```

`BoxFuture<'a, T>` is `Pin<Box<dyn Future<Output = T> + Send + 'a>>`: a heap-allocated future that may borrow for `'a` and can be sent between threads. Chapter 10's `Tool::call` has exactly this shape.

## `Drop` runs when a future is dropped

Dropping a future cancels it (A.5), and dropping it drops everything it holds, in the usual order. So cleanup attached to ownership (a guard that removes a temporary directory, a sandbox whose `Drop` removes its container, a quota slot that decrements a counter) runs whether the future completed, returned an error, or was cancelled. Chapter 15's `DockerSandbox` and chapter 18's `UserSlot` rely on this. The one gap: `Drop` can't `.await`, so asynchronous cleanup has to be started from `drop` (spawning a process, say) without waiting for it, or done explicitly before the value goes away.

## Takeaways

- An async function's future holds its locals across every `.await`; it borrows what they borrow.
- Spawned futures must be `'static` and `Send`: move owned data in, and share with `Arc`.
- `join_all` and friends run futures concurrently within one task, so they can borrow.
- Never hold a `std::sync::MutexGuard` across an `.await`; the compiler refuses to spawn a future that does.
- Dropping a future runs its destructors, which makes `Drop` the place for cleanup that must happen however a task ends.
