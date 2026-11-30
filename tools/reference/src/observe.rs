//! Observability: spans with `tracing`, exported through OpenTelemetry; metrics; transcripts.
use crate::agent::{Ending, Outcome};
use crate::claude::{Client, Error, Request, Response, Usage};
use crate::pricing::{cost, price};
use opentelemetry::KeyValue;
use opentelemetry::metrics::{Counter, Histogram, Meter};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use tracing::{Instrument, Span, field};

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

#[cfg(test)]
mod tests {
    use super::*;
    use opentelemetry::trace::TracerProvider as _;
    use opentelemetry_sdk::trace::{InMemorySpanExporter, SdkTracerProvider};
    use tracing_subscriber::layer::SubscriberExt;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn spans_keep_their_parents() {
        let exporter = InMemorySpanExporter::default();
        let provider = SdkTracerProvider::builder().with_simple_exporter(exporter.clone()).build();
        let subscriber = tracing_subscriber::registry().with(tracing_opentelemetry::layer().with_tracer(provider.tracer("tern")));
        tracing::subscriber::set_global_default(subscriber).unwrap();

        let run = run_span("7f3a", "u-123", "fix");
        async {
            let turn = tracing::info_span!("tern.turn", turn = 1);
            async {
                let tool = |label: &'static str| async move { tracing::info_span!("tern.tool", otel.name = label).in_scope(|| ()) };
                tokio::spawn(tool("tern.tool plain tokio::spawn")).await.unwrap();
                spawn_in_span(tool("tern.tool spawn_in_span")).await.unwrap();
                tokio::task::spawn_blocking(|| tracing::info_span!("tern.tool", otel.name = "tern.tool plain spawn_blocking").in_scope(|| ())).await.unwrap();
                spawn_blocking_in_span(|| tracing::info_span!("tern.tool", otel.name = "tern.tool spawn_blocking_in_span").in_scope(|| ())).await.unwrap();
                tool("tern.tool awaited in place").await;
                let _ = traced_tool("read_file", Some("src/parser.rs"), async { Err::<String, _>("no such file".to_string()) }).await;
                let mock = axum::Router::new().route("/v1/messages", axum::routing::post(|| async {
                    ([("request-id", "req_mock_1")], axum::Json(serde_json::json!({"id":"msg_01","model":"claude-opus-5-5","content":[{"type":"text","text":"ok"}],
                        "stop_reason":"end_turn","usage":{"input_tokens":350,"output_tokens":410,"cache_read_input_tokens":6000,"cache_creation_input_tokens":0}})))
                }));
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let base = format!("http://{}", listener.local_addr().unwrap());
                tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
                let client = Client::new("test-key", base);
                let req = Request { model: "claude-opus-5-5".into(), max_tokens: 16_000, messages: vec![crate::claude::Message::user("hi")], ..Default::default() };
                traced_create(&client, &req).await.unwrap();
            }
            .instrument(turn)
            .await;
        }
        .instrument(run.clone())
        .await;
        finish_run_span(&run, &Outcome { ending: Ending::TurnLimit, answer: String::new(), turns: 40, cost: crate::pricing::Nanodollars(2_310_000_000), messages: vec![] });
        drop(run);
        provider.force_flush().unwrap();
        let spans = exporter.get_finished_spans().unwrap();
        let id_of = |name: &str| spans.iter().find(|s| s.name == name).unwrap().span_context.span_id();
        let turn_id = id_of("tern.turn");
        for s in spans.iter().filter(|s| s.name.starts_with("tern.tool")) {
            println!("{:36} parent is turn: {}", s.name, s.parent_span_id == turn_id);
        }
        let r = spans.iter().find(|s| s.name == "tern.run").unwrap();
        let attrs: Vec<String> = r.attributes.iter().filter(|kv| kv.key.as_str().starts_with("tern.run.")).map(|kv| format!("{}={}", kv.key, kv.value)).collect();
        println!("run: {attrs:?} status {:?}", r.status);
        let t = spans.iter().find(|s| s.name == "tern.tool read_file").unwrap();
        let c = spans.iter().find(|s| s.name.starts_with("chat ")).unwrap();
        println!("{} parent is turn: {}; {:?}", c.name, c.parent_span_id == turn_id, c.attributes.iter().filter(|kv| kv.key.as_str().starts_with("gen_ai") || kv.key.as_str().starts_with("tern")).map(|kv| format!("{}={}", kv.key, kv.value)).collect::<Vec<_>>());
        println!("read_file: {:?} status {:?}", t.attributes.iter().map(|kv| format!("{}={}", kv.key, kv.value)).collect::<Vec<_>>(), t.status);
    }

    #[test]
    fn transcripts() {
        let root = std::env::temp_dir().join(format!("tern-transcripts-{}", std::process::id()));
        let store = TranscriptStore { root: root.clone(), retention: Duration::from_secs(14 * 86_400) };
        let req = Request { model: "claude-opus-5-5".into(), messages: vec![crate::claude::Message::user("the .env says API_KEY=sk-ant-REALLOOKINGKEY1234567890")], ..Default::default() };
        let resp: Response = serde_json::from_value(serde_json::json!({"id":"msg_1","model":"claude-opus-5-5","content":[],"stop_reason":"end_turn","usage":{"input_tokens":10,"output_tokens":2}})).unwrap();
        let p = store.save("7f3a", 1, &req, &resp).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let text = std::fs::read_to_string(&p).unwrap();
        println!("dir mode {:o}; contains key: {}; {}", std::fs::metadata(p.parent().unwrap()).unwrap().permissions().mode() & 0o777, text.contains("sk-ant-REAL"), text[text.find("the .env").unwrap()..].split('"').next().unwrap());
        let old = SystemTime::now() - Duration::from_secs(15 * 86_400);
        std::fs::File::options().write(true).open(&p).unwrap().set_modified(old).unwrap();
        println!("expired: {}", store.expire().unwrap());
        std::fs::remove_dir_all(root).unwrap();
    }
}
