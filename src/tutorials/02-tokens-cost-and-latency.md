# 2. Tokens, Cost, and Latency

## 1. Why This Exists

Chapter 1 treated a model call as a function. This chapter puts a price and a stopwatch on it. Every design decision in an AI system, such as how much context to include, which model to use, whether to stream, or how many calls an agent may make, is ultimately a trade between three quantities: what it costs, how long it takes, and how good the result is. The first two are measurable before you write any prompt, and both are counted in **tokens**.

Teams that skip this arithmetic find out about it later: a demo that costs pennies becomes a feature that costs thousands of dollars a day, or a chatbot that answers instantly at turn one takes twenty seconds at turn thirty. Neither is a mystery once you can count tokens. This chapter makes `tern` count them, price them, and stream its output so the user isn't staring at a blank terminal. Streaming also gives us the chapter's main piece of Rust: a parser for server-sent events, written by hand, with a bug in the obvious version that a test can find in milliseconds.

## 2. Mental Model

### Tokens

A model doesn't read characters or words. Before your text reaches the model, a **tokenizer** splits it into tokens from a fixed vocabulary of tens of thousands of entries. Common words are single tokens; rare words, identifiers and unusual strings split into several pieces:

```text
"The function returns None"   →  The | function | returns | None
"parse_http_header_v2"        →  parse | _http | _header | _v | 2
"    if x {"                  →  (indent) | if | x | {
```

(Illustrative: real token boundaries depend on the model's tokenizer.)

What matters for engineering:

- **Tokens per character varies with content.** English prose is efficient. Code, with its identifiers, punctuation and indentation, needs more tokens per character. Minified or encoded data (base64, UUIDs, long numbers) is the worst: little in it matches the vocabulary. As a rough rule, English text averages three to four characters per token, but measure your own content rather than trusting a rule.
- **Tokenizers are model-specific.** Different model families, and sometimes different generations of the same family, split text differently. A tokenizer crate built for another provider's models gives wrong counts for this one. Count with the provider's own endpoint.
- **Everything is tokens.** The system prompt, every message in the history, tool definitions (chapter 9), images, and the model's own thinking are all counted.

### What a call costs

Providers price input and output tokens separately, per million tokens. At the time of writing (November 2026), the models this book uses cost:

| Model | Input | Output | Cache read |
|---|---|---|---|
| `claude-opus-5-5` | $4.00 | $20.00 | $0.20 |
| `claude-sonnet-5-5` | $2.00 | $10.00 | $0.10 |
| `claude-haiku-5-5` | $0.10 | $0.50 | |

(Per million tokens. Prices change: check the provider's pricing page before relying on these. Haiku's prices are for prompts up to 100,000 tokens.)

So the cost of one call is:

```text
cost = input_tokens × input_price + output_tokens × output_price
```

Two facts dominate this formula:

1. **Output costs five times as much as input**, because each output token takes a full pass through the model, while input tokens are processed together.
2. **Thinking is output.** On current models the reasoning the model does before answering is billed as output tokens, even when you don't see it. A short visible answer can sit on top of a lot of thinking. The `effort` setting (chapter 1) is the main control over how much.

### Where the time goes

A call's latency has two parts:

![Where the time goes in one call](../diagrams/ch02-latency.svg)

- **Time to first token (TTFT).** The request travels to the provider, waits in a queue, and the model processes the entire input (the *prefill*). Prefill grows with input length, so a huge prompt delays the first token.
- **Generation time.** Then output tokens come out one at a time, at some rate in tokens per second. Thinking tokens come first, then the visible answer.

```text
latency ≈ TTFT + output_tokens / tokens_per_second
```

So output length usually dominates latency for long answers, and input length dominates TTFT. A user waiting for a reply feels the TTFT as "is it working?" and the generation time as "how long will this take?". Streaming (section 3) attacks the first: show text as it arrives, and the wait feels much shorter, even though the total time is the same.

### Conversations grow quadratically

Chapter 1's `Session` re-sends the whole history every turn. If the history at turn *k* has *k* exchanges in it, then the input tokens summed over *n* turns grow with *n²*, not *n*:

```text
turn 1 input:  F + u
turn 2 input:  F + (u + a) + u
turn k input:  F + (k−1)(u + a) + u

total input over n turns ≈ n·F + (u + a)·n²/2
```

where *F* is the fixed part (system prompt and file), *u* a user message and *a* an assistant reply. Section 6 puts numbers on it.

## 3. The Interface

### Counting tokens before you send

`POST /v1/messages/count_tokens` takes the same shape as a Messages request (model, system, messages, tools) without `max_tokens`, and returns `{"input_tokens": N}` without running the model. Use it to enforce budgets *before* spending money: refuse a file that's too large, or decide to summarize a history before it gets expensive. Pass the same model ID you'll use for the real call, because counts are model-specific.

### Reading the bill afterwards

Every response's `usage` reports what you were charged for:

| Field | Meaning |
|---|---|
| `input_tokens` | Input tokens processed at the normal input price (after any cache hits). |
| `output_tokens` | Output tokens generated, including thinking. |
| `cache_creation_input_tokens` | Input tokens written to the prompt cache (chapter 11), at a premium. |
| `cache_read_input_tokens` | Input tokens read from the cache, at a steep discount. |

The total input the model saw is the sum of the three input fields. Chapter 11 is about making the last one large.

### Streaming

Add `"stream": true` to a Messages request and the server sends the response as **server-sent events** (SSE) over one HTTP connection, instead of one JSON body at the end. On the wire, an event is a few `field: value` lines followed by a blank line:

```text
event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Too Many "}}

```

The events of one response, in order:

```text
message_start          the message object, with empty content and input token usage
content_block_start    a new block begins (thinking, then text), at a given index
content_block_delta    a piece of that block: thinking_delta, signature_delta, text_delta
content_block_stop     the block is complete
   … more blocks …
message_delta          the stop_reason and the final (cumulative) output token count
message_stop           done
```

Interleaved with these, the server may send `ping` events to keep the connection alive, and an `error` event if something fails mid-stream (chapter 5). The client's job is to turn the byte stream into events, show the text deltas as they arrive, and assemble the same `Response` a non-streaming call would have returned.

Streaming isn't only a user-interface nicety. A non-streaming request holds an HTTP connection open, silently, until the whole response is generated. For long outputs (a large `max_tokens`, a long thinking phase) that can exceed timeouts in your HTTP client, proxies and load balancers. The book's rule: **stream any call that might produce a long response.**

## 4. Small Example

Money first. Prices per million tokens look like they need floating point ($0.20 per million is $0.0000002 per token), and float arithmetic on money accumulates error:

```text
0.1 summed ten times = 0.9999999999999999; == 1.0? false
```

(Printed by a unit test in the reference crate.) There's a unit that makes every price an integer: **$1 per million tokens is exactly 1,000 nanodollars per token**. In nanodollars, Opus 5.5 input is 4,000 per token and a cache read is 200, and every cost is a sum of integer products:

<!-- check: in pricing.rs -->
```rust
//! Money as integers: nanodollars per token.
use crate::claude::Usage;
use std::fmt;
use std::ops::{Add, AddAssign};

/// $1 per million tokens is exactly 1,000 nanodollars per token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Price {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64, // 5-minute cache writes cost 1.25 × input
}

pub fn price(model: &str) -> Option<Price> {
    match model {
        "claude-opus-5-5" => Some(Price { input: 4_000, output: 20_000, cache_read: 200, cache_write: 5_000 }),
        "claude-sonnet-5-5" => Some(Price { input: 2_000, output: 10_000, cache_read: 100, cache_write: 2_500 }),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Nanodollars(pub u64);

impl Add for Nanodollars {
    type Output = Nanodollars;
    fn add(self, other: Nanodollars) -> Nanodollars {
        Nanodollars(self.0 + other.0)
    }
}

impl AddAssign for Nanodollars {
    fn add_assign(&mut self, other: Nanodollars) {
        self.0 += other.0;
    }
}

impl fmt::Display for Nanodollars {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "${:.4}", self.0 as f64 / 1e9) // floats only for display
    }
}

pub fn cost(p: Price, u: &Usage) -> Nanodollars {
    Nanodollars(
        u.input_tokens * p.input
            + u.output_tokens * p.output
            + u.cache_read_input_tokens * p.cache_read
            + u.cache_creation_input_tokens * p.cache_write,
    )
}
```

Three small decisions:

- **`Nanodollars` is a newtype, not a bare `u64`.** You can't add a token count to a cost by accident, and `Display` decides once how money is printed. A `u64` of nanodollars holds about $18 billion, so overflow isn't a practical concern for per-call or per-day sums.
- **`price` returns `Option`.** An unknown model ID isn't a crash and isn't silently free: the caller has to decide. In `tern` that's an error before sending (section 5) and "unpriced model" in reports. A real system loads prices from configuration and records when they were last checked.
- **The `Usage` fields are plain `u64` with `#[serde(default)]`** (chapter 1), so a response without cache counters prices them as zero instead of failing to parse.

## 5. Build and Run

This chapter gives `tern ask` three new abilities:

```console
$ tern ask --estimate src/parser.rs "Explain parse_header"   # count and price, don't send
$ tern ask src/parser.rs "Explain parse_header"              # streams the answer, then the cost
$ tern ask --max-input 50000 big_file.rs "..."               # refuse oversized requests
```

### Refactoring the client

Counting, sending and streaming all `POST` JSON with the same headers and the same error handling, so that moves into one private method. `count_tokens` gets its own small request type, because the endpoint doesn't accept `max_tokens` or `output_config`; it borrows from the `Request` instead of copying it, so the count is always of exactly what you're about to send:

<!-- check: in claude.rs -->
```rust
    /// POST a JSON body; turn any non-2xx status into `Error::Api`.
    async fn post(&self, path: &str, body: &impl Serialize) -> Result<reqwest::Response, Error> {
        let resp = self
            .http
            .post(format!("{BASE_URL}{path}"))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", API_VERSION)
            .json(body)
            .send()
            .await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let (status, request_id) = (resp.status(), request_id(&resp));
        let body = resp.text().await?;
        Err(Error::Api { status, request_id, body })
    }

    pub async fn create(&self, request: &Request) -> Result<Response, Error> {
        let resp = self.post("/v1/messages", request).await?;
        let request_id = request_id(&resp);
        let mut response: Response = resp.json().await?;
        response.request_id = request_id;
        Ok(response)
    }

    pub async fn count_tokens(&self, request: &Request) -> Result<u64, Error> {
        #[derive(Serialize)]
        struct Count<'a> {
            model: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            system: Option<&'a str>,
            messages: &'a [Message],
        }
        #[derive(Deserialize)]
        struct Counted {
            input_tokens: u64,
        }
        let body = Count {
            model: &request.model,
            system: request.system.as_deref(),
            messages: &request.messages,
        };
        let counted: Counted = self.post("/v1/messages/count_tokens", &body).await?.json().await?;
        Ok(counted.input_tokens)
    }
```

(`request_id` is chapter 1's header lookup, now a free function; `BASE_URL` is `https://api.anthropic.com`.)

Streaming needs `"stream": true` in the body. Rather than add a field to `Request` that every other caller has to remember to leave false, `stream` wraps the request in a type that adds it. `#[serde(flatten)]` serializes the inner request's fields at the top level, next to `stream`:

<!-- check: in claude.rs -->
```rust
    pub async fn stream(&self, request: &Request) -> Result<crate::stream::EventStream, Error> {
        #[derive(Serialize)]
        struct Streaming<'a> {
            #[serde(flatten)]
            request: &'a Request,
            stream: bool,
        }
        let resp = self.post("/v1/messages", &Streaming { request, stream: true }).await?;
        Ok(crate::stream::EventStream::new(resp))
    }
```

The `Error` enum gains two variants: `Decode(serde_json::Error)` for an event whose JSON doesn't parse, and `Stream(String)` for a stream that breaks its own rules.

### Parsing server-sent events

The response body arrives in **chunks**, whatever sizes the network and the server's buffering produce. A chunk can end in the middle of an event, in the middle of a line, or in the middle of a character. Events are separated by blank lines, so the parser keeps a byte buffer, appends each chunk, and splits off only *complete* frames:

![Chunks are not events: boundaries fall anywhere, so the parser buffers bytes and splits at blank lines](../diagrams/ch02-frames.svg)

<!-- check: in stream.rs -->
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub event: String,
    pub data: String,
}

/// Split complete SSE frames off the front of `buf`; leave any partial frame in it.
pub fn take_frames(buf: &mut Vec<u8>) -> Result<Vec<Frame>, std::str::Utf8Error> {
    let mut frames = Vec::new();
    while let Some(end) = find_blank_line(buf) {
        let raw: Vec<u8> = buf.drain(..end.0 + end.1).collect();
        let text = std::str::from_utf8(&raw[..end.0])?;
        if let Some(frame) = parse_frame(text) {
            frames.push(frame);
        }
    }
    Ok(frames)
}

/// Position of the first blank line (frame separator) and its length: "\n\n" or "\r\n\r\n".
fn find_blank_line(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.windows(2).position(|w| w == b"\n\n").map(|i| (i, 2));
    let crlf = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| (i, 4));
    match (lf, crlf) {
        (Some(a), Some(b)) => Some(if a.0 < b.0 { a } else { b }),
        (a, b) => a.or(b),
    }
}

fn parse_frame(text: &str) -> Option<Frame> {
    let mut event = String::from("message");
    let mut data: Vec<&str> = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("event:") {
            event = v.trim_start().to_string();
        } else if let Some(v) = line.strip_prefix("data:") {
            data.push(v.strip_prefix(' ').unwrap_or(v));
        } // comments (":...") and other fields are ignored
    }
    (!data.is_empty()).then(|| Frame { event, data: data.join("\n") })
}
```

The buffer holds **bytes**, and bytes become a `&str` only once a whole frame is present. That one decision is the difference between a correct parser and section 9's bug. The rest follows the SSE format: `data:` lines are joined with newlines, a missing `event:` means `"message"`, lines starting with `:` are comments, and `\r\n` line endings work too.

Each frame's `data` is a JSON event, typed the same way as chapter 1's blocks: known variants, plus a catch-all so a new event type can't break the stream:

<!-- check: in stream.rs -->
```rust
#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart { message: Response },
    ContentBlockStart { index: usize, content_block: ContentBlock },
    ContentBlockDelta { index: usize, delta: Delta },
    ContentBlockStop { index: usize },
    MessageDelta { delta: MessageDelta, usage: DeltaUsage },
    MessageStop,
    Ping,
    Error { error: serde_json::Value },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta { text: String },
    ThinkingDelta { thinking: String },
    SignatureDelta { signature: String },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Deserialize)]
pub struct MessageDelta {
    pub stop_reason: Option<StopReason>,
    #[serde(default)]
    pub stop_details: Option<StopDetails>,
}

#[derive(Debug, Deserialize)]
pub struct DeltaUsage {
    pub output_tokens: u64,
}
```

`message_start` carries a complete message object with empty `content` and a null `stop_reason`, so it deserializes into chapter 1's `Response` unchanged.

The stream itself wraps the HTTP response. `reqwest::Response::chunk` returns the next chunk of the body, or `None` at the end:

<!-- check: in stream.rs -->
```rust
pub struct EventStream {
    pub request_id: Option<String>,
    response: reqwest::Response,
    buf: Vec<u8>,
    pending: std::collections::VecDeque<Frame>,
}

impl EventStream {
    pub fn new(response: reqwest::Response) -> Self {
        let request_id = response.headers().get("request-id")
            .and_then(|v| v.to_str().ok()).map(str::to_owned);
        EventStream { request_id, response, buf: Vec::new(), pending: Default::default() }
    }

    pub async fn next(&mut self) -> Option<Result<StreamEvent, Error>> {
        loop {
            if let Some(frame) = self.pending.pop_front() {
                return Some(serde_json::from_str(&frame.data).map_err(Error::Decode));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => {
                    self.buf.extend_from_slice(&chunk);
                    match take_frames(&mut self.buf) {
                        Ok(frames) => self.pending.extend(frames),
                        Err(e) => return Some(Err(Error::Stream(e.to_string()))),
                    }
                }
                Ok(None) if self.buf.iter().all(u8::is_ascii_whitespace) => return None,
                Ok(None) => return Some(Err(Error::Stream("connection closed mid-event".into()))),
                Err(e) => return Some(Err(Error::Http(e))),
            }
        }
    }
}
```

`next` is an `async fn` returning `Option<Result<…>>`, the same shape as `Iterator::next` with errors. Callers write `while let Some(event) = events.next().await`. (Appendix A shows how to turn this into a `futures::Stream`, which composes with combinators; for one consumer, a plain method is easier to read.) A body that ends with half an event left in the buffer is an error, not a quiet end: a connection that drops mid-response must not look like a short answer.

### Assembling the response

The last piece applies events to a `Response` until it looks exactly like the one a non-streaming call would return:

<!-- check: in stream.rs -->
```rust
/// Builds the same Response a non-streaming call would have returned.
#[derive(Default)]
pub struct Accumulator {
    message: Option<Response>,
}

impl Accumulator {
    pub fn apply(&mut self, event: &StreamEvent) -> Result<(), Error> {
        match event {
            StreamEvent::MessageStart { message } => self.message = Some(message.clone()),
            StreamEvent::ContentBlockStart { index, content_block } => {
                let m = self.message_mut()?;
                if *index != m.content.len() {
                    return Err(Error::Stream(format!("block {index} started out of order")));
                }
                m.content.push(content_block.clone());
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                let block = self.message_mut()?.content.get_mut(*index)
                    .ok_or_else(|| Error::Stream(format!("delta for unknown block {index}")))?;
                match (block, delta) {
                    (ContentBlock::Known(Block::Text { text }), Delta::TextDelta { text: t }) => text.push_str(t),
                    (ContentBlock::Known(Block::Thinking { thinking, .. }), Delta::ThinkingDelta { thinking: t }) => thinking.push_str(t),
                    (ContentBlock::Known(Block::Thinking { signature, .. }), Delta::SignatureDelta { signature: s }) => signature.push_str(s),
                    (_, d) => return Err(Error::Stream(format!("can't apply {d:?} to block {index}"))),
                }
            }
            StreamEvent::MessageDelta { delta, usage } => {
                let m = self.message_mut()?;
                m.stop_reason = delta.stop_reason;
                m.stop_details = delta.stop_details.clone();
                m.usage.output_tokens = usage.output_tokens; // cumulative, not an increment
            }
            StreamEvent::Error { error } => return Err(Error::Stream(error.to_string())),
            StreamEvent::ContentBlockStop { .. } | StreamEvent::MessageStop | StreamEvent::Ping | StreamEvent::Unknown => {}
        }
        Ok(())
    }

    fn message_mut(&mut self) -> Result<&mut Response, Error> {
        self.message.as_mut().ok_or_else(|| Error::Stream("event before message_start".into()))
    }

    pub fn finish(self) -> Result<Response, Error> {
        self.message.ok_or_else(|| Error::Stream("stream ended before message_start".into()))
    }
}
```

Notice an asymmetry with chapter 1. A *complete* block we don't understand can be kept as raw JSON. A *delta* we don't understand can't be applied to anything, so the accumulator refuses it rather than return a response that silently differs from the non-streaming one. Ignoring it would be the easy choice and the wrong one: you'd get a block with missing content and no error. Chapter 9 adds the delta tool calls use (`input_json_delta`).

The `(block, delta)` match is where Rust earns its keep: each legal combination is one arm, and everything else, including a text delta aimed at a thinking block, falls into the error arm. There's no way to write `text.push_str` on a block that isn't text.

### Wiring it into `tern`

Before sending, count and check. The worst case for one call is known in advance: the input is counted exactly, and output can't exceed `max_tokens`. Pricing the worst case reuses `cost` with a made-up `Usage`:

```rust
# use anyhow::{bail, Context};
/// Count the input exactly, refuse oversized requests, and print the worst-case cost.
async fn preflight(client: &Client, request: &Request, max_input: u64) -> anyhow::Result<u64> {
    let n = client.count_tokens(request).await?;
    if n > max_input {
        bail!("request is {n} input tokens; the limit is {max_input}");
    }
    let p = price(&request.model).with_context(|| format!("no price for {}", request.model))?;
    let worst = cost(p, &Usage {
        input_tokens: n,
        output_tokens: u64::from(request.max_tokens),
        ..Usage::default()
    });
    eprintln!("[{n} input tokens; worst case {worst}]");
    Ok(n)
}
```

Then stream the answer, timing the first event and the first visible text separately, because with thinking they're different moments:

```rust
# use std::io::Write;
# use std::time::{Duration, Instant};
struct Timing {
    first_event: Option<Duration>,
    first_text: Option<Duration>,
    total: Duration,
}

async fn stream_answer(client: &Client, request: &Request) -> anyhow::Result<(Response, Timing)> {
    let start = Instant::now();
    let (mut first_event, mut first_text) = (None, None);
    let mut events = client.stream(request).await?;
    let mut acc = Accumulator::default();
    while let Some(event) = events.next().await {
        let event = event?;
        let now = start.elapsed();
        first_event.get_or_insert(now);
        if let StreamEvent::ContentBlockDelta { delta: Delta::TextDelta { text }, .. } = &event {
            first_text.get_or_insert(now);
            print!("{text}");
            std::io::stdout().flush()?;
        }
        acc.apply(&event)?;
    }
    let mut response = acc.finish()?;
    response.request_id = events.request_id.take();
    Ok((response, Timing { first_event, first_text, total: start.elapsed() }))
}
```

`Option::get_or_insert` records the first time and ignores the rest. `print!` doesn't flush, so without the explicit `flush` the text would appear in bursts when stdout's buffer fills, which defeats the point of streaming.

`main` wires these together: parse the flags (`--estimate`, `--max-input`, `--effort`), build the request, `preflight`, and either stop (with `--estimate`) or `stream_answer`. Chapter 1's `stop_reason` match still applies to the assembled response.

**Try it.** Run the same question on a small file and on a large one (a few thousand lines). What to look for:

- **Input tokens vs file size.** Divide the file's length in bytes by `input_tokens`. Is it close to the three-to-four rule for prose, or lower, as code usually is?
- **First event vs first text.** The gap between them is mostly the model thinking. Run with `--effort low` and `--effort high`: how does the gap change? How do `output_tokens` change, even when the visible answer is about the same length?
- **TTFT vs input size.** Does the large file's first event arrive noticeably later than the small file's?
- **Estimate vs actual.** Is `preflight`'s count equal to the response's `input_tokens`? (It should be, for the same request and model.) How close was the worst-case price to the actual price?

## 6. What the Model Saw

The model saw the same request as in chapter 1, plus `"stream": true`, which changes how the response is delivered and nothing about how it's generated. What's new is that we can now see what that request *cost*, and how the cost of a conversation grows.

Take `tern chat` from chapter 1's exercises: a 20,000-token file plus system prompt (*F* = 20,000), and ten follow-up questions of about 100 tokens (*u*), each answered in about 600 tokens including thinking (*a*). Using the formula from section 2:

| Turn | Input tokens this turn | Running total of input |
|---|---|---|
| 1 | 20,100 | 20,100 |
| 2 | 20,800 | 40,900 |
| 5 | 22,900 | 107,500 |
| 10 | 26,400 | 232,500 |

![Every turn re-sends the whole history](../diagrams/ch02-growth.svg)

Over ten turns the model read 232,500 input tokens to produce 6,000 output tokens. At Opus 5.5 prices, in nanodollars:

```text
input:  232,500 × 4,000  =   930,000,000  ($0.93)
output:   6,000 × 20,000 =   120,000,000  ($0.12)
total                      1,050,000,000  ($1.05)
```

(A unit test in the reference crate checks that `cost` prints `$1.0500` for this usage.) Input dominates, even though it's five times cheaper per token, because the file is re-read on every turn. And this is a conversation with a fixed file: the *F* term is 200,000 of those 232,500 tokens. Without the file, the growing history (the *n²* term) would be the part that dominates, and it keeps growing for as long as the conversation does.

Now scale it. Suppose `tern chat` becomes a feature used by 2,000 developers, each having five such ten-turn conversations a day:

```text
10,000 conversations/day × $1.05 = $10,500/day ≈ $315,000/month
```

That's the number that decides whether a feature ships. The prompt cache (chapter 11) is the first lever: the file prefix is identical on every turn, so turns 2–10 could read it at $0.20 per million instead of $4. Applied to the 180,000 tokens of file re-read on turns 2–10:

```text
without cache: 180,000 × $4.00 / 1M = $0.72
with cache:    180,000 × $0.20 / 1M = $0.036   (plus a one-time cache write premium on turn 1)
```

Even after paying the turn-1 write premium (20,000 tokens at $5 instead of $4 per million, $0.02), that one change takes the conversation from $1.05 to about $0.39. Chapter 19 goes through the other levers: effort, smaller models for easy turns, trimming history, and batching work nobody's waiting for.

## 7. What the Code Guarantees

**Guaranteed by the code:**

- **An upper bound on the cost of every call, known before sending.** `preflight` counts the input exactly; `max_tokens` caps the output. Worst case = counted input × input price + `max_tokens` × output price.
- **Oversized requests are refused before they cost anything.** The `--max-input` check runs on an exact count, not an estimate.
- **Every call's actual cost is recorded,** from `usage`, priced in one place, in integer arithmetic. An unpriced model is reported as such, never as $0.
- **The streamed response equals the non-streamed one** for every block type the accumulator understands, wherever the chunk boundaries fall (section 9 tests this at every possible split point). A delta it doesn't understand is an error, not a silent gap.
- **A connection that drops mid-event is an error,** not a short answer.
- **Long responses don't hit HTTP timeouts,** because they're streamed.

**Not guaranteed: depends on the model and the provider.**

- **How many output tokens a response uses.** Anywhere from a handful to `max_tokens`. Effort shifts the distribution; the prompt can ask for brevity; neither sets an exact number.
- **How much the model thinks.** Thinking is output, and it varies with the question and the effort level.
- **TTFT and tokens per second.** They depend on load on the provider's side, the time of day, and the size of your input. Measure them, and design for their variation, not their average (chapter 5).
- **That tomorrow's price is today's price.** Prices are configuration, not constants.

## 8. Observe

**Log cost and latency for every call.** Add to chapter 1's transcript: the model, the four usage fields, the computed cost in nanodollars, time to first event, time to first text, and total time. With those in every transcript, questions like "what does a `tern ask` cost on average?" and "how slow is the slowest 5%?" become a short function over a directory of JSON files.

**Summarize with percentiles, not averages.** Latency distributions have long tails. Report the median (p50) and the 95th percentile (p95):

```rust
# use std::path::Path;
/// Nearest-rank percentile of an ascending slice (p in 0..=100).
fn percentile(sorted: &[f64], p: f64) -> Option<f64> {
    if sorted.is_empty() {
        return None;
    }
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    Some(sorted[rank.clamp(1, sorted.len()) - 1])
}

fn summarize(root: &Path) -> anyhow::Result<()> {
    let mut totals = Vec::new();
    let mut spent = 0u64;
    for entry in std::fs::read_dir(root)? {
        let record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(entry?.path())?)?;
        if let Some(t) = record["timing"]["total_secs"].as_f64() {
            totals.push(t);
        }
        spent += record["cost_nanodollars"].as_u64().unwrap_or(0);
    }
    totals.sort_by(f64::total_cmp);
    match (percentile(&totals, 50.0), percentile(&totals, 95.0)) {
        (Some(p50), Some(p95)) if totals.len() >= 20 => println!(
            "{} calls: p50 {p50:.2}s, p95 {p95:.2}s, total {}",
            totals.len(),
            Nanodollars(spent)
        ),
        _ => println!("{} calls so far; percentiles need at least 20", totals.len()),
    }
    Ok(())
}
```

`f64` isn't `Ord` (NaN isn't comparable), so `sort` doesn't compile on a `Vec<f64>`; `sort_by(f64::total_cmp)` gives a total order that does. Reading transcripts as `serde_json::Value` instead of typed structs is deliberate here: old transcripts written before a field existed still load, and a missing field reads as `None`.

What to look for once you have twenty or more calls: how far apart are p50 and p95? A wide gap means some calls are much slower than typical, and a user will hit one of those regularly. Which calls are slow: the ones with the largest input, the most output, or neither (suggesting provider-side variation)?

**Watch output tokens per question type.** Group your transcripts by the kind of question. Explanations produce long outputs; yes/no questions short ones. Output tokens are where both cost and latency hide.

## 9. Break It

### Decode each chunk as it arrives

The obvious streaming parser converts each chunk to a string as soon as it arrives, then looks for blank lines in the string. With `String::from_utf8_lossy` it even compiles without an error to handle. It works in every demo, because most chunk boundaries fall between characters.

Not all of them. UTF-8 encodes characters outside ASCII in two to four bytes, and the network has no idea where characters begin. A recorded stream of eleven events (1,215 bytes, with one em dash in the answer) has 1,214 possible split points; 2 of them fall inside the em dash. Split there, decode each chunk on its own, and the answer becomes:

```text
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Requests ��� slow down."}}
```

The em dash's three bytes became three replacement characters. Nothing fails: the JSON still parses, the event is still a valid `text_delta`, and the user sees garbage. With `String::from_utf8` instead of the lossy version, the same chunk is an error and a correct response is reported as a failure. Both outcomes come from the same mistake: decoding before you have a complete unit. In code that's mostly non-English text, multi-byte characters are everywhere, and this failure is frequent rather than rare.

`take_frames` avoids it by buffering bytes and decoding only complete frames, and a test can prove it on every split point instead of hoping:

```rust,ignore
#[test]
fn every_split_point_gives_the_same_message() {
    let bytes = RECORDED.as_bytes();
    let whole = assemble(&[bytes]);
    for cut in 1..bytes.len() {
        let r = assemble(&[&bytes[..cut], &bytes[cut..]]);
        assert_eq!(r.content, whole.content, "split at byte {cut}");
    }
}
```

(`assemble` feeds the chunks through `take_frames` and the `Accumulator`. The reference crate's version also tries a few thousand three-way splits and checks `\r\n` endings, multi-line `data:` and comments.) All 1,214 two-way splits give the same message. This is the stress-testing habit from the problem-solving book applied to I/O: when a bug depends on *where* the input is cut, test every cut.

### Let the prompt grow

Run `tern chat` for twenty turns on a medium-sized file and print each turn's `input_tokens`. What to look for: input grows by roughly the size of each exchange, every turn. Plot input tokens against turn number. Then compute the cumulative cost and compare turn 20's price to turn 1's. Nothing about the conversation looked expensive from the inside; every individual turn felt like "one question".

### Run out of output budget while thinking

Set `max_tokens` to 1,000 and ask a hard question about a complicated function at `--effort high`. What to look for: `stop_reason` is `max_tokens`, and the visible answer is short or empty, because the model used most of the budget thinking before it reached the answer. The fix isn't to lower effort blindly. Give the call room, and decide the effort level on purpose.

### Estimate with the wrong tokenizer

Count a file with a tokenizer crate meant for a different model family, then with `count_tokens`. What to look for: the counts differ, and the difference is larger for code than for prose. A budget check built on the wrong tokenizer either refuses requests that would fit or lets through ones that don't.

## 10. Improve It

**Budget per session, not just per call.** A conversation or an agent run is many calls. Track the running total and stop (or ask) before it passes a limit:

```rust
#[derive(Debug, thiserror::Error)]
#[error("over budget: spent {spent} of {limit}; the next call could cost {next}")]
pub struct OverBudget {
    spent: Nanodollars,
    limit: Nanodollars,
    next: Nanodollars,
}

pub struct Budget {
    limit: Nanodollars,
    spent: Nanodollars,
}

impl Budget {
    pub fn new(limit: Nanodollars) -> Self {
        Budget { limit, spent: Nanodollars::default() }
    }

    pub fn charge(&mut self, amount: Nanodollars) {
        self.spent += amount;
    }

    pub fn check(&self, next_call_worst_case: Nanodollars) -> Result<(), OverBudget> {
        if self.spent + next_call_worst_case > self.limit {
            return Err(OverBudget { spent: self.spent, limit: self.limit, next: next_call_worst_case });
        }
        Ok(())
    }
}
```

The fields are private: the only way to change `spent` is `charge`, so nothing can reset the budget by accident. Chapter 13 gives agents a budget like this, and chapter 18 makes it per user, shared across tasks (which means `Arc` and atomics instead of `&mut self`).

**Choose effort per task.** A yes/no classification doesn't need deep reasoning; a tricky debugging question does. Effort is the cheapest lever on output tokens: try `low` for simple routes and measure whether quality holds (chapter 8 shows how to measure).

**Send less.** The cheapest token is the one you don't send. Send the function the question is about, not the whole file, once you can find it (chapter 7's retrieval). Drop or summarize old turns (chapter 11).

**Cache what repeats.** System prompts, tool definitions and large documents that appear in every call are the prompt cache's job (chapter 11).

**Batch what nobody's waiting for.** Work without a user waiting on it, such as nightly summaries or eval runs, can go through the Message Batches API at half price, in exchange for results arriving within hours instead of seconds (chapter 19).

## 11. Exercises

1. Use `count_tokens` on three files of the same size in bytes: English documentation, Rust source, and a JSON file full of UUIDs. Compute bytes per token for each. Which is the most expensive per byte, and why?
2. Add `--effort` to the `--estimate` path. Why can't `preflight` tell you how effort will change the cost? What *can* it tell you?
3. Add batch pricing to `pricing.rs` (half price on every token) as a `Price::batch(self) -> Price` method. Use it to price section 6's 10,000-conversations-a-day example as an overnight batch job. Which parts of a product could actually wait for a batch? Why does halving integer nanodollar prices stay exact for every model in the table?
4. Measure tokens per second: in `stream_answer`, record when the first and last text deltas arrive, and divide the output tokens by the time between them. Run it ten times. How much does the rate vary? Why is "output tokens divided by total time" the wrong formula?
5. Write `tern chat --budget 0.50`, which stops a conversation before it would exceed 50 cents, using `Budget` and `preflight`. What should it tell the user, and what should it offer to do instead?
6. Make `EventStream` implement `futures::Stream<Item = Result<StreamEvent, Error>>` using `futures::stream::unfold`, and rewrite `stream_answer` with `StreamExt::next`. What did you gain, and what got harder to read?
7. Write the split-point test from section 9 for your parser, then introduce the per-chunk decoding bug and confirm the test catches it. How many split points does your recorded stream have, and how many fall inside a multi-byte character? Add a four-byte character (an emoji) and count again.
8. Redo section 6's arithmetic for Claude Sonnet 5.5 and Claude Haiku 5.5. At what point would you rather pay for a stronger model on fewer turns than a cheaper one on more? (Chapter 19 measures this for real.)

## 12. Checkpoint

You should now be able to answer these:

- What is a token, and why does the same number of bytes cost different amounts in prose, code and encoded data?
- Why does output cost more per token than input, and why does thinking count as output?
- What are the two parts of a call's latency, and which input or output property drives each?
- Why do conversation costs grow quadratically, and what's the formula?
- Why are prices stored as integer nanodollars per token, and what's the conversion from dollars per million tokens?
- Why must an SSE parser buffer bytes rather than decode each chunk, and how do you test that it does?
- What does `count_tokens` let you guarantee before a call, and what can't it tell you?
- Why should any call that might produce a long response be streamed, even when no human is watching?

Next, [chapter 3](03-prompts-as-interfaces.md) looks at what goes inside those tokens: the prompt as a specification the model has to follow, and how to tell a precise one from a vague one.
