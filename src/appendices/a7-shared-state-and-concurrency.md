# A.7 Shared State and Concurrency

Rust's type system prevents data races: if two threads can reach a value, either nobody mutates it or every access goes through something that synchronizes (a lock, an atomic, a channel). That guarantee is checked through two marker traits, `Send` and `Sync`. What it doesn't do is choose the right tool for you, or stop you from holding a lock too long. This page covers the options `tern` uses, when each fits, and one measurement that shows why the best shared state is often none at all. Measurements are from an Apple M5 (4 performance and 6 efficiency cores), release builds.

## `Send` and `Sync`

- A type is **`Send`** if it's safe to move to another thread. Almost everything is. `Rc` isn't (its reference count isn't atomic), and neither is a `std::sync::MutexGuard` (it must be unlocked on the thread that locked it).
- A type is **`Sync`** if it's safe to share a reference between threads, that is, if `&T` is `Send`. `Cell` and `RefCell` aren't (their interior mutation isn't synchronized); `Mutex<T>` is, which is the point of it.

The compiler derives both automatically from a type's fields, and `tokio::spawn` and `std::thread::spawn` require `Send` for what they're given. So most of the time, you don't think about them until an error says a value "cannot be sent between threads safely", and then the fix is to replace the non-`Send` piece (`Rc` → `Arc`, `RefCell` → `Mutex`) or to stop holding it across an `.await` (A.1).

## The options

| Tool | Use when | In the book |
|---|---|---|
| `Arc<T>` with `T` immutable | many readers, nobody writes after creation | the HTTP client, configuration, the tool registry |
| `Arc<Mutex<T>>` | several writers, short critical sections | chapter 10's file versions, chapter 18's run registry |
| `Arc<RwLock<T>>` | many readers, rare writers, reads that take a while | not needed by `tern` |
| atomics (`AtomicU64`, …) | a single counter or flag | not needed by `tern` |
| channels | one task owns the state; others send it messages | chapter 18's approvals (`oneshot`) |
| one owner, no sharing | the state belongs to one task | each agent run's conversation |

The last row is the one to reach for first. An agent run's message history is touched by one task, the run's own, so it's a plain `Vec<Message>` with no lock. Sharing begins only where the design genuinely needs it.

## Mutex: `std` or Tokio?

There are two mutexes, and the rule for choosing is simple: **use `std::sync::Mutex` unless you need to hold the lock across an `.await`.**

`std::sync::Mutex` is faster, and its guard isn't `Send`, so the compiler stops you from holding it across an `.await` in a spawned task (A.1 shows the error). That restriction is a feature: a lock held across an await is held for as long as the awaited thing takes, a network round trip, say, and everything else waiting for the lock waits that long too.

`tokio::sync::Mutex` can be held across an `.await`, because waiting for it is itself an `.await` rather than a blocked thread. Use it when the critical section genuinely includes I/O and must not interleave: writing a sequence of lines to one file that several tasks append to, where each task's lines must stay together. Even then, consider whether one task owning the file and receiving lines over a channel would be clearer.

```rust
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

#[derive(Default, Clone)]
struct Versions(Arc<Mutex<HashMap<String, u64>>>);

impl Versions {
    fn record(&self, path: &str, hash: u64) {
        self.0.lock().expect("versions lock").insert(path.to_string(), hash);
    }

    fn matches(&self, path: &str, hash: u64) -> bool {
        self.0.lock().expect("versions lock").get(path) == Some(&hash)
    }
}
```

That's the shape of chapter 10's staleness check: a cheaply cloneable handle (the `Arc`) around a `std` mutex, with every lock taken and released inside one method, so no guard ever escapes to the caller or crosses an await. Wrapping the shared state in a small type with methods, rather than passing `Arc<Mutex<HashMap<…>>>` around, keeps locking in one place.

`lock()` returns a `Result` because a mutex is **poisoned** if a thread panicked while holding it: the data may be half-updated. `.expect("…")` turns that into a panic in the next locker too, which is usually right (the invariant is broken). If you can repair the state, `into_inner()` on the poison error gives you the guard anyway.

## A measurement: the cost of sharing

Eight threads each add 1 to a shared counter a million times, three ways: a `Mutex<u64>` locked for each addition, an `AtomicU64` with `fetch_add`, and a local counter per thread combined once at the end:

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const THREADS: u64 = 8;
const EACH: u64 = 1_000_000;

fn time(label: &str, f: impl FnOnce() -> u64) {
    let start = Instant::now();
    let total = f();
    println!("{label:28} {:>7.1} ms  (total {total})", start.elapsed().as_secs_f64() * 1e3);
}

fn main() {
    time("Mutex<u64>, lock per add", || {
        let n = Arc::new(Mutex::new(0u64));
        std::thread::scope(|s| for _ in 0..THREADS { let n = &n; s.spawn(move || for _ in 0..EACH { *n.lock().unwrap() += 1; }); });
        *n.lock().unwrap()
    });
    time("AtomicU64::fetch_add", || {
        let n = AtomicU64::new(0);
        std::thread::scope(|s| for _ in 0..THREADS { let n = &n; s.spawn(move || for _ in 0..EACH { n.fetch_add(1, Ordering::Relaxed); }); });
        n.load(Ordering::Relaxed)
    });
    time("local count, combine once", || {
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..THREADS).map(|_| s.spawn(|| { let mut local = 0u64; for _ in 0..EACH { local = std::hint::black_box(local + 1); } local })).collect();
            handles.into_iter().map(|h| h.join().unwrap()).sum()
        })
    });
}
```

```text
Mutex<u64>, lock per add       104.3 ms  (total 8000000)
AtomicU64::fetch_add           257.6 ms  (total 8000000)
local count, combine once        1.5 ms  (total 8000000)
```

(One run; over four runs, the mutex measured 104–123 ms, the atomic 252–326 ms, and the local counts 1.5 ms every time.)

Two things stand out. The first is expected: not sharing is about **70 to 200 times faster** than sharing, whichever primitive you use. Every shared update moves the counter's cache line between cores, and that's the cost, not the instruction. The second is a surprise: under this much contention, on this machine, the **mutex beat the atomic** by more than two to one. The likely reason is that a contended mutex lets one thread take the lock and do several increments in a row while the others wait, so the cache line moves less often, whereas every `fetch_add` from every core fights for it. Don't generalize the second result (it depends on the platform's lock implementation, the core count and the workload), but do generalize the lesson it supports: **measure, and prefer designs that don't share hot state.** `std::thread::scope` (used above) is worth knowing too: it lets threads borrow from the enclosing function, because the scope guarantees they finish before it returns.

## Atomics

An atomic is a single value with operations that are indivisible across threads: `load`, `store`, `fetch_add`, `compare_exchange`. They're the right tool for a counter, a flag ("shutting down"), or an ID generator. Each operation takes an `Ordering`:

- `Relaxed`: the operation itself is atomic, with no promise about other memory. Fine for counters whose value is only read for reporting.
- `Acquire` / `Release`: a `Release` store makes everything the thread wrote before it visible to a thread that does an `Acquire` load and sees the stored value. That's what you need for a flag that says "the data is ready".
- `SeqCst`: one global order for all `SeqCst` operations. The safe default when you're not sure, and rarely measurably slower in application code.

If a design needs more than one atomic to stay consistent with another, it needs a mutex instead. Mara Bos's *Rust Atomics and Locks* (appendix D) is the place to learn the details.

## Message passing

The alternative to sharing state is giving it to one task and sending that task messages. The owner processes messages one at a time, so its state needs no lock, and the channel is the synchronization:

```rust
use tokio::sync::{mpsc, oneshot};

enum Command {
    Record { path: String, hash: u64 },
    Check { path: String, hash: u64, reply: oneshot::Sender<bool> },
}

fn spawn_versions() -> mpsc::Sender<Command> {
    let (tx, mut rx) = mpsc::channel::<Command>(64);
    tokio::spawn(async move {
        let mut versions = std::collections::HashMap::new(); // owned by this task alone
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Command::Record { path, hash } => { versions.insert(path, hash); }
                Command::Check { path, hash, reply } => { let _ = reply.send(versions.get(&path) == Some(&hash)); }
            }
        }
    });
    tx
}
```

This is the **actor** pattern. It's more code than a mutex for something this small, and `tern` uses a mutex for its version map. It pays off when the state's owner needs to do async work as part of handling a message (write to a database, call an API), because it can `.await` freely without holding a lock across anything, and when the order of operations matters, because the channel defines one. Chapter 18's run manager is a hybrid: the registry is a mutex-protected map, while each run's approvals go through `oneshot` channels, because an approval is a message from one party to one waiting task.

## Takeaways

- Prefer state owned by one task; share only where the design needs it.
- `Arc<T>` for shared read-only data; `Arc<Mutex<T>>` behind a small type with methods for shared mutable data.
- Use `std::sync::Mutex` unless the lock must be held across an `.await`; keep critical sections short and inside one method.
- Sharing a hot counter cost 70–200× more than local counting on the M5, and a mutex beat an atomic under heavy contention: measure before choosing.
- Channels and actors replace locks when the owner must do async work or operations must be ordered.
