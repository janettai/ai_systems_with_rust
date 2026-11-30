# A.6 Streams

A `Future` produces one value, eventually. A `Stream` produces a sequence of values, eventually, one at a time: the async version of an `Iterator`. `tern` meets streams everywhere: the bytes of a streamed response become events (chapter 2), a list of eval cases becomes a bounded number of concurrent runs (chapter 8), an event log becomes an SSE response (chapter 18). This page covers how to make streams, combine them and consume them, using the `futures` crate's `Stream` and `StreamExt`.

## The trait

```rust
use std::pin::Pin;
use std::task::{Context, Poll};

trait MyStream {
    type Item;
    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>>;
}
```

That's the shape of `futures::Stream`: polling returns `Ready(Some(item))` for the next item, `Ready(None)` when the stream is finished, or `Pending` (with a wake-up arranged) when the next item isn't ready yet. You almost never implement it by hand; you build streams from other things and consume them with the methods `StreamExt` adds.

Streams are **pull-based**: nothing happens until the consumer asks for the next item. A slow consumer slows the producer, which is backpressure for free, as long as nothing in between buffers without limit.

## Consuming

```rust
use futures::StreamExt;

async fn consume() {
    let mut numbers = futures::stream::iter(1..=5);
    while let Some(n) = numbers.next().await {
        println!("{n}");
    }

    let squares: Vec<u64> = futures::stream::iter(1..=5u64).map(|n| n * n).collect().await;
    let total = futures::stream::iter(squares).fold(0, |acc, n| async move { acc + n }).await;
    let _ = total;
}
```

`while let Some(x) = stream.next().await` is the basic loop. `next()` needs the stream to be `Unpin`. Streams built from `async` blocks (like `unfold`'s, or `then`'s) aren't, so pin them first: `let mut s = std::pin::pin!(s);` on the stack, or `Box::pin(s)` on the heap. The compiler error when you forget mentions `Unpin`, and the fix is always one of those two.

For fallible streams (items are `Result`), `futures::TryStreamExt` adds `try_next`, `try_collect` and friends, which stop at the first error and return it, like `?` for streams.

## Making streams

**From an iterator**: `stream::iter(vec)`. Useful as the start of a pipeline of async work.

**From a loop with state**: `stream::unfold(state, |state| async move { … })`. The closure returns `Some((item, next_state))` or `None` to end. Chapter 18's `EventLog::follow` is an `unfold` whose state is "the log and how many events have been sent", and each step either returns the next event or waits for a new one:

```rust
use futures::Stream;

fn countdown(from: u32) -> impl Stream<Item = u32> {
    futures::stream::unfold(from, |n| async move {
        if n == 0 {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        Some((n, n - 1))
    })
}
```

The return type is `impl Stream<Item = u32>`, because the real type contains the closure's anonymous future type and can't be named. When a function must return different streams from different branches, or store a stream in a struct, box it: `futures::stream::BoxStream<'static, T>` is `Pin<Box<dyn Stream<Item = T> + Send>>`, and `.boxed()` converts.

**From a channel**: a Tokio `mpsc::Receiver` isn't a `Stream` itself, but turning one into a stream is a one-line `unfold`:

```rust
fn from_channel<T: Send + 'static>(rx: tokio::sync::mpsc::Receiver<T>) -> impl futures::Stream<Item = T> {
    futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|item| (item, rx)) })
}
```

Channels are the way to produce a stream from code that's naturally written as a loop pushing values (a task reading a subprocess's output, say): the loop sends, the stream receives, and the channel's bound gives backpressure.

**From bytes**: chapter 2's `EventStream` reads `reqwest`'s response body chunk by chunk and splits complete SSE frames off a buffer, keeping partial frames for the next chunk. That's the general recipe for any framed protocol over a byte stream: accumulate, split off what's complete, keep the rest. A.9 tests it with a property: however the bytes are chunked, the same frames come out.

## Concurrency with streams

The most useful stream methods in the book are the ones that run several futures at once while bounding how many:

```rust
use futures::{StreamExt, stream};
use std::time::{Duration, Instant};

async fn work(i: u64) -> u64 {
    tokio::time::sleep(Duration::from_millis(50 * (4 - i))).await; // later items finish sooner
    i
}

async fn compare() {
    let start = Instant::now();
    let in_order: Vec<(u64, u128)> = stream::iter(0..4).map(work).buffered(4)
        .map(|i| (i, start.elapsed().as_millis())).collect().await;
    let start = Instant::now();
    let as_ready: Vec<(u64, u128)> = stream::iter(0..4).map(work).buffer_unordered(4)
        .map(|i| (i, start.elapsed().as_millis())).collect().await;
    let start = Instant::now();
    let one_by_one: Vec<u64> = stream::iter(0..4).then(work).collect().await;
    println!("{in_order:?}\n{as_ready:?}\n{one_by_one:?} in {} ms", start.elapsed().as_millis());
}
```

Each item is `(value, milliseconds since start when it came out)`. From a run:

```text
buffered(4)          [(0, 201), (1, 201), (2, 201), (3, 201)]
buffer_unordered(4)  [(3, 51), (2, 101), (1, 153), (0, 202)]
then (one at a time) [0, 1, 2, 3] in 511 ms
```

- **`buffered(n)`** runs up to *n* futures at once and yields results **in input order**. Item 0 took 200 ms, so nothing came out until then, and the other three, already finished, came out immediately after.
- **`buffer_unordered(n)`** runs up to *n* at once and yields results **as they finish**: item 3 after 50 ms, item 0 last. Use it when order doesn't matter, or when each result carries its own key (chapter 8's eval runner returns each `Run` with its case ID, so the order it finishes in doesn't matter).
- **`then`** runs one at a time: 50 + 100 + 150 + 200 ms, about 500.

`map(work)` creates the futures lazily, as the buffer has room, so a stream over 10,000 files with `buffer_unordered(8)` never has more than 8 requests in flight, and never builds all 10,000 futures up front. That's the cheapest way to respect a rate limit (chapter 5) for a batch of work.

`for_each_concurrent(n, |item| async { … })` is the same idea when you want side effects rather than results.

## Streams and cancellation

Dropping a stream drops whatever it was doing: the in-flight futures inside a `buffer_unordered`, the HTTP response behind chapter 2's `EventStream` (which closes the connection, so the API stops generating), the `follow` behind an SSE response when the client disconnects (chapter 18). That's usually exactly right. It does mean that a stream consumed with `take(5)`, or abandoned after an error, cancels the rest of its work silently, so if that work had side effects, decide whether they need to finish.

## Takeaways

- A `Stream` is an async iterator, pull-based, with backpressure by default.
- Build streams with `iter`, `unfold` and channels; return `impl Stream`, or `BoxStream` when the type must be named.
- Pin non-`Unpin` streams (`pin!` or `Box::pin`) before calling `next()`.
- `buffered(n)` keeps order; `buffer_unordered(n)` yields as results finish; both bound concurrency to *n*.
- Dropping a stream cancels what's inside it.
