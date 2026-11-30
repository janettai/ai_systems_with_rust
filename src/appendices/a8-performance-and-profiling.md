# A.8 Performance and Profiling

Rust is fast by default, and `tern` spends most of its time waiting for a model that takes seconds per call, so CPU performance is rarely what decides how fast an agent feels. Chapter 19 is about the performance that matters most here: tokens, turns and cache hits. This page is about the rest: knowing what the common operations cost, so you don't pay for the expensive ones by accident in a hot path; finding where time goes when something is slow; and the build settings that affect both. Measurements are from an Apple M5, release builds, three runs each.

## Where the time goes in an agent

Before optimizing anything, put the numbers side by side. A model call takes from about one second to tens of seconds. A test run in the sandbox takes seconds. Everything `tern` does in its own code between calls (parsing a response, building the next request, checking a policy, appending to the audit log) takes microseconds. So for the agent loop, a 10% improvement in model latency is worth more than making the harness's own code infinitely fast.

That changes for code that runs many times per call, or for services handling many runs: chapter 7's retrieval indexing a large repository, chapter 18's server streaming events to many clients, chapter 20's span export. There, the costs below start to add up.

## Some costs worth knowing

```rust
use std::hint::black_box;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

fn time<T>(label: &str, n: u32, mut f: impl FnMut() -> T) {
    let start = Instant::now();
    for _ in 0..n {
        black_box(f());
    }
    let per = start.elapsed().as_secs_f64() / n as f64;
    let (v, unit) = if per < 1e-6 { (per * 1e9, "ns") } else { (per * 1e6, "µs") };
    println!("{label:44} {v:>9.1} {unit} per call");
}

static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)(api[_-]?key|secret|token)\s*[:=]\s*\S{8,}|sk-[A-Za-z0-9_-]{16,}").expect("valid")
});

fn main() {
    let line = "the config sets token = abcdefgh12345678 for the build";
    time("Regex::new on every call, then is_match", 2_000, || {
        regex::Regex::new(r"(?i)(api[_-]?key|secret|token)\s*[:=]\s*\S{8,}|sk-[A-Za-z0-9_-]{16,}").expect("valid").is_match(line)
    });
    time("LazyLock<Regex>, is_match", 2_000_000, || SECRET.is_match(line));

    let big: String = "x".repeat(100_000);
    let shared: Arc<str> = Arc::from(big.as_str());
    time("String::clone, 100 KB", 200_000, || big.clone());
    time("Arc<str>::clone, 100 KB", 20_000_000, || shared.clone());
}
```

The full program also parses a short Messages response two ways and builds a 1,000-line string two ways. The results, as ranges over three runs:

| Operation | Time per call |
|---|---|
| `Regex::new` on every call, then `is_match` | 111–130 µs |
| `LazyLock<Regex>`, `is_match` | 45 ns |
| `String::clone`, 100 KB | 1.3–1.4 µs |
| `Arc<str>::clone`, 100 KB | 3.2 ns |
| `serde_json::from_str::<Value>`, a short response | 386–394 ns |
| `serde_json::from_str::<Response>` (typed), the same | 225–237 ns |
| `format!` per piece, 1,000 pieces, appended | 20.7–20.9 µs |
| `write!` into one `String` with capacity, 1,000 pieces | 10.7–11.2 µs |

What to take from them:

- **Compile regexes once.** Compiling cost about 2,500 times as much as matching. A `Regex::new` inside a function called for every tool output, every line of a file or every request is the most common accidental cost in code like `tern`'s. `static … LazyLock<Regex>` (in the standard library since Rust 1.80) compiles on first use and never again, which is what chapter 12's secret patterns do.
- **Share large immutable data with `Arc`.** Cloning a 100 KB string copies 100 KB; cloning an `Arc<str>` increments a counter, 400 times faster here. A file's contents passed to several tasks, or a system prompt shared by many requests, is a good candidate. (Measure before converting everything: for small strings, the clone is cheap and the `Arc` adds an indirection.)
- **Parse into types.** Typed deserialization was about 40% faster than building a `Value`, and gives you checked fields besides (A.4).
- **Build strings in place.** `format!` allocates a new `String` per piece; `write!` into one buffer with `with_capacity` allocates once. Half the time here. It matters when assembling large prompts or tool outputs in a loop.

`std::hint::black_box` stops the optimizer from deleting work whose result is unused. Without it, a benchmark loop of a pure function can compile to nothing and report impossible speeds.

## Measuring properly

The timing loop above is fine for orders of magnitude. For decisions between close alternatives, use a benchmarking harness, which warms up, runs many samples, and reports the distribution and whether a change is statistically real: the `criterion` crate is the common choice, and `cargo bench` runs it. Whatever you use:

- **Always measure release builds.** A debug build can be ten times slower or more, and not uniformly so: it distorts comparisons, not just absolute numbers.
- **Measure the whole operation** as well as the part you're optimizing. A 2× faster JSON parse in a request that spends 99.9% of its time waiting for the network changes nothing a user can see.
- **Repeat, and report ranges.** Every figure on this page is a range over runs for that reason.

## Profiling

When something is slow and you don't know why, profile rather than guess. A sampling profiler interrupts the program many times a second, records the call stack, and shows which functions the samples landed in:

- **`samply`** (`cargo install samply`, then `samply record ./target/release/tern …`) works on macOS and Linux and opens the result in the Firefox Profiler, with a flame graph and call tree.
- **Instruments** (macOS) and **`perf`** (Linux) are the platform profilers; `cargo flamegraph` wraps them to produce an SVG flame graph.

For readable profiles, keep symbols and line information in release builds without making them slower:

```toml
[profile.release]
debug = "line-tables-only"   # file and line info for profilers; no effect on speed

[profile.profiling]
inherits = "release"
debug = true                 # full debug info, for a dedicated profiling build
```

For async code, a CPU profile shows where threads spend time, which isn't the same as where *tasks* spend time: a task waiting on a slow API call uses no CPU and doesn't appear. For "why did this run take ten minutes", chapter 20's spans are the right tool. For "why is a worker thread at 100%", a CPU profiler is. **`tokio-console`** sits between the two: it shows each task's state, how long it's been busy or idle, and how often it's been polled, which is how you find a task that blocks the runtime (A.5).

## Allocation

Allocation is often the hidden cost in hot loops: every `String`, `Vec`, `Box` and `format!` asks the allocator for memory. Habits that keep it down without making code obscure:

- `Vec::with_capacity(n)` and `String::with_capacity(n)` when you know the size.
- Borrow (`&str`, `&[T]`) in function parameters, and return owned values only when the caller needs them.
- `Cow<'_, str>` for "usually unchanged, occasionally modified": chapter 20's `redact` returns the input borrowed when nothing matched, which is almost always.
- Reuse buffers across iterations (`buf.clear()` keeps the capacity) in loops like chapter 2's SSE parser.

For a whole program, a faster allocator (`mimalloc`, `jemalloc` through `tikv-jemallocator`) is a two-line change that sometimes helps allocation-heavy services. Measure it like anything else.

## Build settings

```toml
[profile.release]
lto = "thin"          # optimize across crates: often a little faster, slower to build
codegen-units = 1     # better optimization, slower builds
panic = "unwind"      # keep the default: chapter 9's catch_unwind depends on it
```

Two notes. `panic = "abort"` makes binaries smaller and slightly faster, and it makes every panic fatal, which would turn chapter 9's "a panicking tool becomes an error result" into "a panicking tool kills the run". Leave it at `unwind` for `tern`. And `opt-level` for dependencies can be raised in debug builds (`[profile.dev.package."*"] opt-level = 2`), which makes tests that exercise heavy dependencies (regex, serde) much faster without slowing compilation of your own code.

## Takeaways

- In an agent, model latency and tokens dominate; optimize the harness only where it runs many times per call.
- Compile regexes once (a 2,500× difference), share large immutable data with `Arc`, parse into types, build strings in place.
- Measure release builds, repeat, and report ranges; use `black_box` and a harness like `criterion` for close calls.
- Profile CPU with `samply`, Instruments or `perf`; profile tasks with `tokio-console`; profile runs with tracing spans.
- Keep `panic = "unwind"` when you rely on `catch_unwind`.
