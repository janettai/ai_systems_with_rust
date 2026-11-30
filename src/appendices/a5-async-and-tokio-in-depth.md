# A.5 Async and Tokio in Depth

`tern` spends almost all of its time waiting: for the model, for a test run in the sandbox, for a person to approve something. Async Rust lets one thread wait on thousands of things at once, and Tokio is the runtime that does the waiting. This page covers how the runtime works, what tasks are and what they cost, cancellation (which in Rust is just dropping a future), the rule against blocking, and the synchronization tools the book uses. Measurements are from an Apple M5, release builds.

## Futures are polled

A future does nothing until something **polls** it. Polling runs it until it either finishes (`Poll::Ready(value)`) or can't make progress (`Poll::Pending`), at which point it has arranged to be woken (through a `Waker`) when whatever it's waiting for (a socket, a timer, a channel) is ready. The runtime keeps a queue of woken tasks and polls them, one at a time per worker thread.

`.await` is how one future polls another: `client.create(&req).await` polls the request's future, and if it's pending, the whole enclosing future returns `Pending` too, all the way up to the task. So **a task only gives up its thread at an `.await` that's pending**. Between awaits, it runs uninterrupted. That's what makes async efficient (no preemption, no thread per request), and it's what makes blocking dangerous.

`#[tokio::main]` builds a runtime and runs `main`'s future on it. The default is the **multi-threaded** runtime, with one worker thread per CPU core and work stealing between them; `#[tokio::main(flavor = "current_thread")]` runs everything on one thread, which is simpler, makes some bugs easier to see, and is all a small CLI needs.

## Tasks

`tokio::spawn` turns a future into a **task**: an independently scheduled unit that the runtime polls. Tasks are cheap. Spawning and joining 100,000 trivial tasks took 41–50 ms over three runs on the M5, under half a microsecond each:

```text
100,000 tasks spawned and joined in 41.3 ms (sum 9999900000)
```

So spawn freely when it simplifies the design; a model call takes seconds, and the task overhead is invisible next to it.

```rust
async fn three_things() -> anyhow::Result<()> {
    // One-off concurrent work: spawn, keep the handles, await them.
    let a = tokio::spawn(async { 1 });
    let b = tokio::spawn(async { 2 });
    let (a, b) = (a.await?, b.await?);

    // Many tasks, results as they finish: JoinSet.
    let mut set = tokio::task::JoinSet::new();
    for i in 0..10u64 {
        set.spawn(async move { i * i });
    }
    let mut total = a + b;
    while let Some(result) = set.join_next().await {
        total += result?;
    }
    let _ = total;
    Ok(())
}
```

Two facts about tasks that surprise people:

- **Dropping a `JoinHandle` doesn't cancel the task.** The task is *detached* and keeps running. To cancel, call `handle.abort()` (chapter 18 keeps an `AbortHandle` for exactly this). A `JoinSet`, by contrast, aborts all its tasks when it's dropped, which makes it the safer default for a group of tasks that belong to one operation.
- **A panic in a task doesn't crash the program.** It ends that task, and its `JoinHandle` returns `Err(JoinError)` with `is_panic()` true. If nobody awaits the handle, the panic is printed and otherwise ignored.

## Cancellation is dropping

There's no cancel method on a future. To cancel one, you drop it. Its state, including everything it was holding across its current `.await`, is dropped in order, so destructors run and resources are released. That one mechanism powers several tools:

```rust
use std::time::Duration;

async fn call_model() -> String {
    tokio::time::sleep(Duration::from_secs(5)).await;
    "answer".into()
}

async fn with_deadline() -> Option<String> {
    // timeout: the inner future is dropped if the deadline passes first.
    tokio::time::timeout(Duration::from_secs(2), call_model()).await.ok()
}

async fn first_of_two(mut shutdown: tokio::sync::oneshot::Receiver<()>) -> Option<String> {
    // select!: whichever finishes first wins; the others are dropped.
    tokio::select! {
        answer = call_model() => Some(answer),
        _ = &mut shutdown => None,
    }
}
```

Chapter 5's per-attempt timeouts, chapter 18's approval timeout and its `abort()`, and chapter 15's sandbox cleanup are all this mechanism. Two consequences need care:

**Cancellation happens at an `.await`, and only there.** A future that's running code between awaits can't be dropped mid-statement. So a future can be cancelled between any two awaits, which means code that does `step_one().await; step_two().await;` must be correct if it stops after step one. If the steps must happen together, make the second synchronous, or record progress so a retry can finish the job.

**Cancel safety.** In a `select!` loop, the losing branches are dropped every iteration. If a branch's future had made partial progress (read half a line into an internal buffer, say), that progress is lost. Tokio documents which methods are *cancel-safe*: `mpsc::Receiver::recv` is (a message is either returned or stays in the channel), `AsyncReadExt::read_exact` isn't. In a loop, prefer cancel-safe methods in `select!` branches, or create the future once outside the loop and poll it by `&mut` reference, as `first_of_two` does with `shutdown`.

**`spawn_blocking` work isn't cancelled.** Aborting a task that's awaiting a `spawn_blocking` handle drops the handle, and the closure on the blocking thread runs to completion anyway: there's no way to stop a thread from outside. Chapter 15's sandbox gives commands their own timeout for this reason, enforced by the container rather than by dropping a future.

## Never block the runtime

Because a task only yields at a pending `.await`, a task that blocks (sleeps the thread, does a long computation, reads a file with `std::fs`, waits on a `std::sync` lock held elsewhere) holds its worker thread hostage, and every other task scheduled on that thread waits. Here's a ticker that asks to sleep for 10 ms, ten times, on a single-threaded runtime, alone and next to a task that blocks the thread for 50 ms twice:

```rust
use std::time::{Duration, Instant};

async fn ticker(label: &str) {
    let mut worst = Duration::ZERO;
    for _ in 0..10 {
        let asked = Instant::now();
        tokio::time::sleep(Duration::from_millis(10)).await; // asks for 10 ms
        worst = worst.max(asked.elapsed()); // how long it actually took to be resumed
    }
    println!("{label:38} longest 10 ms sleep: {:>4} ms", worst.as_millis());
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    ticker("ticker alone").await;
    let blocker = tokio::spawn(async {
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(50)); // blocks the only worker thread
            tokio::task::yield_now().await;
        }
    });
    ticker("ticker + std::thread::sleep(50ms) x2").await;
    blocker.await.unwrap();
    let blocker = tokio::spawn(async {
        for _ in 0..2 {
            tokio::task::spawn_blocking(|| std::thread::sleep(Duration::from_millis(50))).await.unwrap();
        }
    });
    ticker("ticker + spawn_blocking(sleep 50ms) x2").await;
    blocker.await.unwrap();
}
```

```text
ticker alone                           longest 10 ms sleep:   13 ms
ticker + std::thread::sleep(50ms) x2   longest 10 ms sleep:   53 ms
ticker + spawn_blocking(sleep 50ms) x2 longest 10 ms sleep:   13 ms
```

(One run of three; the blocked case measured 52–60 ms across them, the others 13–15 ms.) A 10 ms sleep took 53 ms because the thread was busy elsewhere. In a server, that's every request on the thread stalled while one handler blocks. `spawn_blocking` moves the work to a separate pool of threads meant for blocking, and the ticker is unaffected.

What counts as blocking: `std::thread::sleep`, `std::fs` and `std::net` calls, `std::process::Command::output`, waiting on a `std::sync::Mutex` that someone else holds for a long time, and CPU work that takes more than roughly a hundred microseconds between awaits (walking a large directory tree, compiling a big regex set, hashing a large file). Each has an answer: `tokio::time::sleep`, `tokio::fs`, `tokio::process` (chapter 15), short critical sections (A.7), and `spawn_blocking` for the rest (chapter 10's `search_code`).

## Time

`tokio::time` has `sleep`, `timeout`, `interval` and its own `Instant`. In tests, Tokio can **pause time**: with the `test-util` feature, `#[tokio::test(start_paused = true)]` starts with a frozen clock that jumps forward whenever every task is waiting on a timer. A test of a 30-second retry backoff then runs in microseconds and is fully deterministic. (The `full` feature set doesn't include `test-util`; add it as a dev-dependency feature.)

## Synchronization

The book uses a handful of Tokio's synchronization types, and a few more are worth knowing. Each has a specific job:

| Type | Job | In the book |
|---|---|---|
| `Semaphore` | at most *n* at once | chapter 5's concurrency limit, chapter 18's global run limit |
| `oneshot` | one value, once, from one task to another | chapter 18's approvals |
| `mpsc` (bounded) | a queue between producers and one consumer, with backpressure | not needed by `tern`; the usual way to feed one task from many |
| `watch` | the latest value of something, for many readers | not needed by `tern`; configuration reloads, status |
| `broadcast` | every message to every subscriber | not needed by `tern` (chapter 18's event log replays instead) |
| `Notify` | "something changed", without data | chapter 18's event log |
| `Mutex` (Tokio's) | a lock you can hold across `.await` | rarely; see A.7 |

A few notes on using them well:

- **`Semaphore::acquire_owned`** returns a permit that owns an `Arc` of the semaphore, so it can move into a spawned task and release on drop wherever that task ends.
- **Bounded channels give backpressure.** `mpsc::channel(100)` makes `send` wait when the queue is full, which slows a fast producer to the consumer's pace. An unbounded channel never waits, and grows without limit when the consumer falls behind.
- **`Notify` has a lost-wakeup trap.** `notify_waiters` wakes only waiters that already exist. Create the `Notified` future *before* checking the condition, as chapter 18's `EventLog::follow` does, or an event between the check and the wait is missed.
- **A dropped sender is a message.** A `oneshot::Receiver` whose sender was dropped returns an error; an `mpsc::Receiver` returns `None` when every sender is gone. Chapter 18 uses the first to make abandoned approvals deny. Design so that "the other side went away" has a defined meaning.

## Processes

`tokio::process::Command` runs a program without blocking the runtime, with the same builder as `std::process::Command`. Two settings matter for `tern`:

- **`kill_on_drop(true)`**: if the future awaiting the child is dropped (a timeout, a cancelled run), the child is killed. Without it, the child keeps running, orphaned.
- **Pipes**: `.output()` collects all of stdout and stderr in memory; for a long-running process, take `child.stdout` and read it as a stream so output arrives as it's produced and you can stop reading past a limit (chapter 10's bounded tool output).

## Takeaways

- A task yields only at a pending `.await`; between awaits it owns its thread.
- Tasks cost well under a microsecond to spawn. Dropping a `JoinHandle` detaches; `abort()` or a `JoinSet` cancels.
- Cancellation is dropping: it happens at an `.await`, runs destructors, and makes `select!` branches lose partial progress unless they're cancel-safe.
- Never block a worker thread: a 10 ms sleep became 53 ms next to a blocking task. Use Tokio's I/O, `tokio::process` and `spawn_blocking`.
- Choose the synchronization type by job, prefer bounded channels, and create `Notified` futures before checking.
