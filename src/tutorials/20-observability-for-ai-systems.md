# 20. Observability for AI Systems

## 1. Why This Exists

When a conventional program misbehaves, you can usually reproduce the problem: same input, same bug. AI systems take that away. A user reports that `tern` "deleted the wrong function", and running the same task again produces a perfect fix, because the model sampled differently. The run that went wrong exists only once, and if you didn't record it, it's gone.

Every chapter has added a piece of recording: transcripts (chapter 1), cost and latency per call (chapter 2), workflow run IDs (chapter 6), trajectories (chapter 9), cache reports (chapter 11), audit logs (chapter 17), run events (chapter 18). This chapter pulls them into one coherent system using the standard tools, so that any run can be found, read and understood after the fact, and the system's health is visible at a glance. In Rust that means the `tracing` crate for spans, exported as **OpenTelemetry** traces, plus OpenTelemetry metrics. The chapter also deals with the uncomfortable side of recording everything: prompts and transcripts contain code, secrets and personal data, and an observability pipeline is a place where those leak.

## 2. Mental Model

### Three signals

![Traces, metrics and transcripts: one run, three views](../diagrams/ch20-signals.svg)

| Signal | Answers | Shape | Kept for |
|---|---|---|---|
| **Traces** | what happened in *this* run, step by step, and how long each step took | a tree of spans per run | days to weeks, sampled |
| **Metrics** | how the system is doing *overall*: rates, costs, percentiles | numbers aggregated over time | months |
| **Transcripts** | exactly what the model saw and said | full request and response bodies | short, access-controlled |

They're linked by identifiers: a metric spike leads to the runs behind it, a run's trace leads to its transcripts, and every model call carries the provider's request ID for when you need the provider's help.

### A run is a tree of spans

A **span** is a timed operation with a name, a start and end time, attributes (key-value data) and a parent. A **trace** is all the spans of one operation, linked by parentage into a tree. For `tern`, the tree mirrors the agent loop:

```text
tern.run  run_id=7f3a  outcome=done  cost_usd=0.84                       (2m 41s)
├── tern.turn 1                                                          (6.2s)
│   ├── chat claude-opus-5-5   input=6,350 output=410                    (5.1s)
│   └── tern.tool run_shell  exit=1                                      (1.0s)
├── tern.turn 2
│   ├── chat claude-opus-5-5
│   ├── tern.tool read_file  src/parser.rs
│   └── tern.tool investigate
│       └── tern.run (sub-agent)  investigator
│           └── …
└── tern.verify  target=passed suite=passed                              (38s)
```

(An illustrative tree, not a recorded one.) With that tree, "why did this run take ten minutes?" is a glance: one span is long. "Why did it cost $4?" is the sum of the model-call spans' token attributes, grouped by turn. "Which tool failed?" is a filter on errors.

### Standard names

OpenTelemetry defines **semantic conventions** for AI workloads: attributes named `gen_ai.*`, such as `gen_ai.request.model`, `gen_ai.usage.input_tokens` and `gen_ai.usage.output_tokens`. Using them means any observability backend that understands the conventions can show token usage and model calls without custom mapping. The official SDKs emit spans like these for their own API calls. `tern`'s client is hand-built (chapter 1), so it adds its own model-call span, using the same names.

### Content is the hard part

The most useful thing to record is the content: the prompts and responses. It's also the most dangerous. A coding agent's prompts contain your source code, file contents, test output with stack traces and environment details, and occasionally secrets that slipped into a file. Sending all of that to a third-party observability service, kept for 90 days and visible to everyone with dashboard access, is a data leak with good intentions.

So `tern` separates the two:

- **Traces and metrics carry metadata only**: identifiers, timings, token counts, tool names, outcomes. Safe to send to a shared backend.
- **Transcripts carry content**, stored separately, redacted for known secret patterns, access-controlled, and deleted after a short retention period.

## 3. The Interface

Rust's ecosystem splits the work across a few crates (`cargo add tracing tracing-subscriber tracing-opentelemetry opentelemetry opentelemetry_sdk`):

- **`tracing`** is what your code calls: `info_span!` creates a span, `.instrument(span)` attaches one to a future, `span.record(…)` fills in a field. Libraries like `tokio`, `reqwest` and `axum` emit `tracing` spans and events too.
- **`tracing-subscriber`** decides what happens to them, as a stack of *layers*.
- **`tracing-opentelemetry`** is a layer that turns `tracing` spans into OpenTelemetry spans.
- **`opentelemetry_sdk`** batches them and hands them to an **exporter**: an in-memory one for tests, or an OTLP exporter (from `opentelemetry-otlp`) pointed at a collector or a backend (Jaeger locally; Honeycomb, Grafana, Datadog and others hosted).

These crates move quickly and their versions must match each other: `tracing-opentelemetry` 0.34 works with `opentelemetry` 0.33, and Cargo will happily compile two incompatible versions side by side and then report a confusing trait error. Check `cargo tree -i opentelemetry` shows one version. The setup, once, at startup:

<!-- check: in observe.rs -->
```rust
/// Once, at startup: `tracing` spans go to OpenTelemetry, batched, through `exporter`
/// (an OTLP exporter from `opentelemetry-otlp` in production; an in-memory one in tests).
pub fn init_tracing<E>(exporter: E) -> opentelemetry_sdk::trace::SdkTracerProvider
where
    E: opentelemetry_sdk::trace::SpanExporter + 'static,
{
    use opentelemetry::trace::TracerProvider as _;
    use tracing_subscriber::layer::SubscriberExt;
    let provider = opentelemetry_sdk::trace::SdkTracerProvider::builder().with_batch_exporter(exporter).build();
    let layer = tracing_opentelemetry::layer()
        .with_tracer(provider.tracer("tern"))
        .with_location(false) // no source file and line on every span
        .with_threads(false); // nor thread names
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).expect("set once, at startup");
    provider // keep it: call shutdown() before exit, or the last batch is lost
}
```

The returned provider is the handle that owns the batching worker. Drop it without calling `shutdown()`, and the last batch of spans, typically the end of the run you most wanted to see, is never exported.

A few `tracing-opentelemetry` conventions turn `tracing` fields into OpenTelemetry concepts: a field named `otel.name` sets the span's name (so it can be dynamic, like `chat claude-opus-5-5`), `otel.kind` its kind, and `otel.status_code = "error"` marks it failed. And one `tracing` rule matters more than any other: **a field you want to record later must be declared when the span is created**, as `field::Empty`. `span.record("x", …)` on a field the span wasn't created with does nothing, silently.

The API can also export its own server-side spans (each model request inside an API call, and server-side tools) to an OTLP endpoint your organization configures. Together with `tern`'s spans they form one trace.

## 4. Small Example

A span around a tool call, with attributes and error status:

<!-- check: in observe.rs -->
```rust
/// A tool call as a span: name, path, size and failure. Never the result's content.
pub async fn traced_tool<F>(name: &str, path: Option<&str>, run: F) -> Result<String, String>
where
    F: Future<Output = Result<String, String>>,
{
    let span = tracing::info_span!(
        "tern.tool",
        otel.name = format!("tern.tool {name}"),
        tern.tool.name = name,
        tern.tool.path = path.unwrap_or(""),
        tern.tool.result_chars = field::Empty,
        tern.tool.error = field::Empty,
        otel.status_code = field::Empty,
    );
    let result = run.instrument(span.clone()).await;
    match &result {
        Ok(text) => span.record("tern.tool.result_chars", text.len()),
        Err(_) => span.record("tern.tool.error", true).record("otel.status_code", "error"),
    };
    result
}
```

`.instrument(span)` makes the span current whenever the future is being polled, so any span created inside the tool, including a model call made by a sub-agent, becomes its child. That's how the tree in section 2 builds itself: each layer of `tern` creates a span and instruments the work inside it.

Notice what the tool span records: the tool name, the path (useful, and not secret), whether it failed and how big the result was. Not the result's content. The fields filled in after the call (`result_chars`, `error`, the status) were declared up front as `Empty`.

## 5. Build and Run

### Spans for runs and turns

<!-- check: in observe.rs -->
```rust
/// A run's root span. Fields filled in at the end must be declared now, as `Empty`.
pub fn run_span(run_id: &str, user: &str, kind: &'static str) -> Span {
    tracing::info_span!(
        "tern.run",
        tern.run.id = run_id,
        tern.run.kind = kind,      // "fix", "ask", "investigator"…
        enduser.id = user,         // an opaque ID, never an email
        tern.run.outcome = field::Empty,
        tern.run.turns = field::Empty,
        tern.run.cost_usd = field::Empty,
        otel.status_code = field::Empty,
    )
}

pub fn finish_run_span(span: &Span, outcome: &Outcome) {
    let status = match &outcome.ending {
        Ending::Done => "done",
        Ending::TurnLimit => "turn_limit",
        Ending::TimeLimit => "time_limit",
        Ending::Budget => "budget",
        Ending::Refused => "refused",
        Ending::Truncated => "truncated",
        Ending::Unexpected(_) => "unexpected",
    };
    span.record("tern.run.outcome", status);
    span.record("tern.run.turns", outcome.turns);
    span.record("tern.run.cost_usd", outcome.cost.0 as f64 / 1e9);
    if status != "done" {
        span.record("otel.status_code", "error"); // tracing-opentelemetry maps this to the span's status
    }
}
```

The `match` on `Ending` is exhaustive, so when a future chapter adds a way for runs to end, this function stops compiling until someone decides what the new ending is called in traces. The agent loop wraps each turn in a `tern.turn` span with the turn number, and verification in a `tern.verify` span with the results. Sub-agents (chapter 14) create their own `tern.run` span inside the main agent's `investigate` tool span, so a whole multi-agent run is one trace.

### Model calls, with the standard names

<!-- check: in observe.rs -->
```rust
/// A model call as a span, with OpenTelemetry's `gen_ai.*` names. Metadata only: no content.
pub async fn traced_create(client: &Client, request: &Request) -> Result<Response, Error> {
    let span = tracing::info_span!(
        "gen_ai.chat",
        otel.name = format!("chat {}", request.model),
        otel.kind = "client",
        gen_ai.operation.name = "chat",
        gen_ai.provider.name = "anthropic",
        gen_ai.request.model = %request.model,
        gen_ai.request.max_tokens = request.max_tokens,
        gen_ai.response.id = field::Empty,
        gen_ai.response.finish_reasons = field::Empty,
        gen_ai.usage.input_tokens = field::Empty,
        gen_ai.usage.output_tokens = field::Empty,
        gen_ai.usage.cache_read.input_tokens = field::Empty,
        gen_ai.usage.cache_creation.input_tokens = field::Empty,
        tern.request_id = field::Empty,
        otel.status_code = field::Empty,
    );
    let result = client.create(request).instrument(span.clone()).await;
    match &result {
        Ok(r) => {
            let u = &r.usage;
            span.record("gen_ai.response.id", r.id.as_str());
            if let Some(Ok(serde_json::Value::String(reason))) = r.stop_reason.as_ref().map(serde_json::to_value) {
                span.record("gen_ai.response.finish_reasons", reason.as_str()); // "end_turn", the wire name
            }
            // The convention's input count includes cached tokens; the API's `input_tokens` doesn't.
            span.record("gen_ai.usage.input_tokens", u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens);
            span.record("gen_ai.usage.output_tokens", u.output_tokens);
            span.record("gen_ai.usage.cache_read.input_tokens", u.cache_read_input_tokens);
            span.record("gen_ai.usage.cache_creation.input_tokens", u.cache_creation_input_tokens);
            span.record("tern.request_id", r.request_id.as_deref().unwrap_or(""));
        }
        Err(e) => {
            span.record("otel.status_code", "error");
            if let Error::Api { request_id: Some(id), .. } = e {
                span.record("tern.request_id", id.as_str());
            }
        }
    }
    result
}
```

The reference crate's test runs this against a small local `axum` server that answers like the Messages API (no real call is made), inside a turn span, and reads the result from an in-memory exporter:

```text
chat claude-opus-5-5 parent is turn: true; ["gen_ai.operation.name=chat", "gen_ai.provider.name=anthropic",
  "gen_ai.request.model=claude-opus-5-5", "gen_ai.request.max_tokens=16000", "gen_ai.response.id=msg_01",
  "gen_ai.response.finish_reasons=end_turn", "gen_ai.usage.input_tokens=6350", "gen_ai.usage.output_tokens=410",
  "gen_ai.usage.cache_read.input_tokens=6000", "gen_ai.usage.cache_creation.input_tokens=0",
  "tern.request_id=req_mock_1"]
```

One detail to get right: the convention's `gen_ai.usage.input_tokens` counts *all* input, cached or not, while the API's `usage.input_tokens` excludes cache reads and writes. The mock's response had 350 uncached and 6,000 cache-read tokens, and the span says 6,350. A dashboard that adds the cache attributes to `gen_ai.usage.input_tokens` again counts them twice. (The finish reason is the wire name, `end_turn`, produced by serializing `StopReason` with serde, not its Rust `Debug` form, which a first version of this function recorded as `Some(EndTurn)`.)

### Don't lose the parent in a spawned task

`tracing`'s current span is per-thread and per-task: entering a span (or polling an instrumented future) sets it, and leaving restores the previous one. A new task starts with no current span. `tern` spawns tasks in several places: chapter 6's orchestrator fans workers out with `JoinSet::spawn`, chapter 14's sub-agents run as spawned tasks, and chapter 10's `search_code` walks the tree inside `spawn_blocking`. (Chapter 10's concurrent read-only tools don't spawn: `join_all` polls their futures inside the turn's own task, so they keep the turn as parent.) A span created in a spawned task without its parent's span has no parent, and shows up as a separate, orphaned trace. Here's what the in-memory exporter recorded for the same tool span created five ways inside a `tern.turn` span (from the reference crate's test, on a two-worker multi-threaded runtime):

```text
tern.tool plain tokio::spawn         parent is turn: false
tern.tool spawn_in_span              parent is turn: true
tern.tool plain spawn_blocking       parent is turn: false
tern.tool spawn_blocking_in_span     parent is turn: true
tern.tool awaited in place           parent is turn: true
```

Awaiting a future in place keeps the parent, because it's polled inside the instrumented turn. Spawning doesn't, whether onto the async workers or onto the blocking pool. Two small helpers carry the span across:

<!-- check: in observe.rs -->
```rust
/// `tokio::spawn`, keeping the caller's span as the task's parent.
pub fn spawn_in_span<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(work.in_current_span())
}

/// `spawn_blocking`, likewise: enter the caller's span on the blocking thread.
pub fn spawn_blocking_in_span<F, T>(work: F) -> tokio::task::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let span = Span::current();
    tokio::task::spawn_blocking(move || span.in_scope(work))
}
```

`in_current_span()` (from `tracing::Instrument`) captures the current span when it's called, in the spawning task, and enters it whenever the new task is polled. For a blocking closure, `Span::current()` is captured before the spawn and entered with `in_scope` on the blocking thread. Use these helpers wherever `tern` spawns (`JoinSet` has the same problem; spawn `work.in_current_span()` into it), and a test like the one above keeps it that way.

### Metrics

Metrics answer questions about the whole system. A handful cover most of what matters for `tern`:

<!-- check: in observe.rs -->
```rust
/// A handful of metrics. Every attribute value comes from a small, fixed set.
pub struct Metrics {
    runs: Counter<u64>,
    spend: Counter<f64>,
    tokens: Counter<u64>,
    turn_seconds: Histogram<f64>,
    pub approvals: Counter<u64>,
}

impl Metrics {
    pub fn new(meter: &Meter) -> Self {
        Metrics {
            runs: meter.u64_counter("tern.runs").with_description("Runs finished, by kind and outcome").build(),
            spend: meter.f64_counter("tern.cost").with_unit("USD").with_description("Spend, by kind and model").build(),
            tokens: meter.u64_counter("tern.tokens").with_description("Tokens, by kind: input, cache_read, cache_write, output").build(),
            turn_seconds: meter.f64_histogram("tern.turn.duration").with_unit("s").with_description("Time per agent turn").build(),
            approvals: meter.u64_counter("tern.approvals").with_description("Approval decisions, by tool and result").build(),
        }
    }

    pub fn record_call(&self, kind: &'static str, model: &str, usage: &Usage, elapsed: Duration) {
        let attrs = |token_kind: &'static str| {
            [KeyValue::new("tern.run.kind", kind), KeyValue::new("gen_ai.request.model", model.to_string()), KeyValue::new("tern.token.kind", token_kind)]
        };
        self.tokens.add(usage.input_tokens, &attrs("input"));
        self.tokens.add(usage.cache_read_input_tokens, &attrs("cache_read"));
        self.tokens.add(usage.cache_creation_input_tokens, &attrs("cache_write"));
        self.tokens.add(usage.output_tokens, &attrs("output"));
        let base = [KeyValue::new("tern.run.kind", kind), KeyValue::new("gen_ai.request.model", model.to_string())];
        if let Some(p) = price(model) {
            self.spend.add(cost(p, usage).0 as f64 / 1e9, &base); // chapter 2's cost, in dollars for the backend
        }
        self.turn_seconds.record(elapsed.as_secs_f64(), &base);
    }

    pub fn record_run(&self, kind: &'static str, outcome: &'static str) {
        self.runs.add(1, &[KeyValue::new("tern.run.kind", kind), KeyValue::new("tern.run.outcome", outcome)]);
    }
}
```

Every metric's attributes are drawn from small, fixed sets: run kinds, outcomes, model names, token kinds, tool names. That's deliberate (section 9): an attribute whose values are unbounded, like a run ID or the task text, multiplies the number of time series until the metrics backend falls over. The `&'static str` on `kind` and `outcome` is a small nudge in the same direction: a value built at run time from user input can't be passed by accident.

Spend goes to the backend in dollars as a float, because that's what dashboards add up, but it's computed from chapter 2's exact nanodollars. From these few metrics come the numbers previous chapters asked for: cost per completed task (spend divided by runs whose outcome is `done`, chapter 19), cache hit rate (cache reads divided by all input, chapter 11), turn latency percentiles (chapter 2), approval rates (chapter 17).

### Transcripts: content, kept carefully

The full request and response for every model call go into a transcript store, separate from traces, with three protections. Redaction reuses chapter 12's credential patterns, now exposed as a function:

<!-- check: in memory.rs -->
```rust
/// Replace credential-shaped text before it's written anywhere (chapter 20's transcripts).
pub fn redact(text: &str) -> std::borrow::Cow<'_, str> {
    SECRET.replace_all(text, "[REDACTED]")
}
```

`replace_all` returns a `Cow`: borrowed, with no copy, when nothing matched, which is almost always.

<!-- check: in observe.rs -->
```rust
/// Content, kept carefully: redacted, private to the service account, deleted after a while.
pub struct TranscriptStore {
    pub root: PathBuf,
    pub retention: Duration,
}

impl TranscriptStore {
    pub fn save(&self, run_id: &str, turn: u32, request: &Request, response: &Response) -> std::io::Result<PathBuf> {
        let body = serde_json::json!({
            "run_id": run_id, "turn": turn, "request": request,
            "response": response, "request_id": response.request_id,
        });
        let dir = self.root.join(run_id);
        create_private_dir(&dir)?;
        let path = dir.join(format!("{turn:03}.json"));
        std::fs::write(&path, crate::memory::redact(&body.to_string()).as_bytes())?;
        Ok(path)
    }

    pub fn expire(&self) -> std::io::Result<usize> {
        let cutoff = SystemTime::now() - self.retention;
        let mut removed = 0;
        for run in std::fs::read_dir(&self.root)? {
            for file in std::fs::read_dir(run?.path())? {
                let file = file?;
                if file.metadata()?.modified()? < cutoff {
                    std::fs::remove_file(file.path())?;
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }
}

/// Created with mode 0700 from the start: there's no moment when it's readable by others.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)
}
```

Redaction catches common credential formats before anything is written (not everything; chapter 12 explained the limits). The directory is created with mode `0700` by `DirBuilder` itself, so there's no window between creating it and restricting it. And retention deletes transcripts after two weeks, so a leak of the transcript store exposes two weeks, not two years. The reference crate's test saves a transcript whose prompt contains a key-shaped string, then backdates the file 15 days:

```text
dir mode 700; contains key: false; the .env says [REDACTED]
expired: 1
```

The run ID links a transcript to its trace; the provider's request ID links it to the provider's records.

### Debugging a run

With all three signals in place, investigating a report ("`tern` deleted the wrong function in run 7f3a") is a sequence of lookups, not guesswork:

1. **Find the trace** for `tern.run.id = 7f3a`. Look at the tree: which turn contained the edit? Did verification pass? Were there approvals, denials or stuck nudges?
2. **Open that turn's transcript.** What did the model see before it made the edit: which files, which test output, and was anything in its context from an untrusted source (chapter 16)?
3. **Replay the turn.** Send the same request again a few times and look at the distribution of responses. Is this edit a likely response to that context, or a rare one? A likely response means the context misled it, so fix the context or the tools. A rare one means variance, which chapter 13's verification and chapter 17's review are there to catch.
4. **Turn it into an eval case** (chapter 8), so the fix is measured and the failure can't come back unnoticed.

**Try it.** Run `tern` for one task with `init_tracing` and an OTLP exporter pointed at a local Jaeger instance (one `docker run`), and look at the trace as a tree. What to look for: the tool spans nested under their turns (if any appear as separate traces, a spawn is losing its span), the model-call spans under each turn, and the run span's total cost matching the sum of the per-call costs.

## 6. What the Model Saw

Nothing. Observability happens entirely outside the model's context: spans, metrics and transcripts are written by the harness about the requests, not added to them. That's important to preserve. If trace IDs, timestamps or debugging annotations crept into prompts, they'd break the cache (chapter 11) and change the model's behaviour in ways you'd then have to observe.

The one point of contact is the transcript store, which records exactly what the model saw. When debugging, that's the ground truth: not what the code was *supposed* to send, but what it did send, as chapter 1 recommended from the start.

## 7. What the Code Guarantees

**Guaranteed by the instrumentation:**

- **Every run is one trace**, with turns, model calls, tools, verification and sub-agents nested in it, including work spawned through `spawn_in_span` and `spawn_blocking_in_span`.
- **Every run that didn't end `Done` is marked as an error**, with its outcome, and every ending has a name (the `match` is exhaustive).
- **Traces and metrics carry no prompt or response content**: the spans record names, paths, sizes, token counts and outcomes.
- **Model-call spans use the `gen_ai.*` conventions**, with input tokens counted the convention's way.
- **Metric attributes come from small, fixed sets**, so the number of time series is bounded.
- **Transcripts are redacted for known credential formats, created private to the service account, and deleted after the retention period.**
- **Every model call can be traced to the provider's records** through its request ID, on success and on API errors.

**Not guaranteed:**

- **That every spawn uses the helpers.** A plain `tokio::spawn` compiles fine and loses the parent. Only tests and review catch it.
- **That redaction catches every secret.** Patterns catch common formats.
- **That a replay reproduces a failure.** It shows how likely the failing response was, not that it will recur.
- **That nothing sensitive is in metadata.** File paths and tool names are usually harmless; in some repositories, a path is itself sensitive (a customer's name in a directory). Review what your spans record, including what the layer adds: without `with_location(false)` and `with_threads(false)`, every span also carries a source file, line number and thread name.
- **That the backend keeps everything.** Sampling and backend retention decide what's still there when you go looking (section 10).

## 8. Observe

The metrics above feed a small dashboard and a few alerts. What belongs on it:

| Panel | Built from | Alert when |
|---|---|---|
| runs per hour, by outcome | `tern.runs` | the failed or `turn_limit` share jumps |
| cost per completed task, by kind | `tern.cost`, `tern.runs{outcome=done}` | a significant rise week over week (chapter 19) |
| cache hit rate | `tern.tokens` by token kind | it falls well below its usual level (chapter 11) |
| turn duration p50 and p95 | `tern.turn.duration` | p95 doubles |
| approval rate and decision time | `tern.approvals` | approvals near 100% in seconds (chapter 17) |
| API errors by class | chapter 5's failure classes | any fatal errors; transient errors above background |

Alert on symptoms users feel (failed runs, slow results, cost) more than on causes. A cache-hit-rate alert is the exception worth having, because a broken cache is invisible to users and expensive.

## 9. Break It

### A failure you can't reproduce

Turn off transcript saving. Run `tern` on a task until one run goes wrong (a wrong edit, a needless detour). Then try to explain why, using only the final report and the diff. What to look for: you can see *what* went wrong, but not *why*: what the model saw just before, what it was told, what it read. Rerunning the task produces a different run. Without the transcript, the failure is a story you can't check.

### Lose the parent in a spawn

Use a plain `JoinSet::spawn` for chapter 6's orchestrator workers, or a plain `tokio::spawn` for chapter 14's sub-agents. Run a task that fans out. What to look for: the workers' model-call spans missing from the run's trace, appearing instead as separate traces with no parent, exactly as in section 5's test output. The fanned-out work disappears from the tree, exactly when the tree is most useful.

### Record a field you didn't declare

Remove `tern.run.cost_usd = field::Empty` from `run_span`, and run. What to look for: no error, no warning, and no cost on any run span. `record` on an undeclared field is silently ignored. The dashboard panel built on it shows nothing, and the first person to notice is whoever goes looking for an expensive run.

### Put content in a span

Add the tool's result as a span field, "just while debugging", and point the exporter at a hosted backend. Then run `tern` on a repository with a `.env` file that the agent reads during a task. What to look for: the file's contents in span attributes, searchable by everyone with dashboard access, retained for the backend's retention period. Full content belongs in a store with access control and short retention, not in a shared dashboard.

### Use the task as a metric label

Add the user's task text as an attribute on the `tern.runs` counter (you'll have to fight the `&'static str`, which is the point). Run a hundred varied tasks. What to look for: a hundred time series for one counter, and in a real deployment, a metrics bill and query latency that grow with every new task. High-cardinality data belongs on spans and in transcripts, not in metric labels.

## 10. Improve It

**Sample traces deliberately.** Keep every trace for runs that failed, cost more than a threshold, were slow, or involved an approval or a denial. Keep a fixed small percentage of the rest. You almost never look at a fast, cheap, successful run, and you always want the ones that weren't.

**Build evals from production.** The traces and transcripts of failed and corrected runs are the best eval cases you'll ever get, because they came from real use (chapter 8). Make "turn this run into an eval case" a one-command operation for the team.

**Connect to the provider's traces.** API-side tracing adds spans for each model request inside an API call and for server-side tools. Propagate your trace context on the request (a `traceparent` header, injected with `opentelemetry`'s propagator), and they appear inside your own trace. It's the fastest way to separate "the model was slow" from "our code was slow".

**Define service-level objectives.** For example: 95% of `tern ask` requests show first text within 5 seconds; 90% of `tern fix` runs that finish do so within 10 minutes; cost per completed `fix` under $1. Alert on the error budget being spent, not on every blip.

**Review what you record.** Periodically sample spans and transcripts and ask: is anything here that shouldn't be? Observability pipelines accrete data over time, and the default direction is always "more".

## 11. Exercises

1. Instrument `tern`'s agent loop with `run_span`, turn spans, `traced_create` and `traced_tool`, export to Jaeger, and check that one run produces one tree with model-call spans nested under turns.
2. Write a test with the in-memory exporter that runs two sub-agents concurrently and asserts that both of their `tern.run` spans have the parent's `investigate` tool span as parent. Then replace the helper with a plain `tokio::spawn` and watch it fail.
3. Implement tail-based sampling as a custom `SpanProcessor`: buffer a trace's spans until its root span ends, then keep them all if the run failed or cost more than $1, and keep 10% of the others.
4. Build the dashboard from section 8 in a local Grafana with Prometheus (or any backend you have), from a day of `tern` runs.
5. Write `tern debug RUN_ID`: it prints the run's span tree with timings and costs, then lists the transcripts for each turn and opens the one you choose.
6. Audit your transcripts: run a stronger secret scanner over a week of them and count what `redact` missed. What would you change?

## 12. Checkpoint

You should now be able to answer these:

- What are traces, metrics and transcripts each for, and how are they linked?
- What does a `tern` run look like as a tree of spans?
- Why does a span created in a spawned task lose its parent, and what do `in_current_span` and `in_scope` do about it?
- Why must a span's fields be declared when it's created?
- Why do `tern`'s traces carry metadata only, and where does content go instead?
- What makes a good metric attribute, and what happens with a bad one?
- How would you investigate a report about a single bad run, step by step?

Next, [chapter 21](21-evaluating-agents-in-production.md) brings evaluation to agents in production: grading trajectories and outcomes, running evals on every change, and migrating to a new model safely.
