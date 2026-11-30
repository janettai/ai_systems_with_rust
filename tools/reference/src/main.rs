mod claude;
mod pricing;
mod prompts;
mod schema;
mod triage;
mod reliability;
mod workflows;
mod retrieval;
mod rag;
mod eval;
mod tools;
mod agent;
mod workspace;
mod context;
mod memory;
mod long;
mod subagents;
mod sandbox;
mod policy;
mod injection;
mod oversight;
mod server;
mod cost;
mod observe;
mod trials;
mod ship;
mod mcp_hand;
mod hosted;
mod stream;

use std::io::Write;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use claude::{Client, Effort, Message, OutputConfig, Request, Response, StopReason, Usage};
use pricing::{Nanodollars, cost, price};
use stream::{Accumulator, Delta, StreamEvent};

const MODEL: &str = "claude-opus-5-5";
const MAX_OUTPUT: u32 = 16_000;
const SYSTEM: &str = "You answer questions about a single source file.";

fn build_request(path: &Path, source: &str, question: &str, effort: Effort) -> Request {
    let numbered: String = source
        .lines()
        .enumerate()
        .map(|(i, line)| format!("{:4} {line}\n", i + 1))
        .collect();
    let prompt = format!("<file path=\"{}\">\n{numbered}</file>\n\n{question}", path.display());
    Request {
        model: MODEL.to_string(),
        max_tokens: MAX_OUTPUT,
        system: Some(SYSTEM.into()),
        messages: vec![Message::user(prompt)],
        output_config: Some(OutputConfig { effort, ..Default::default() }),
        ..Request::default()
    }
}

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

fn report(response: &Response, t: &Timing) {
    let secs = |d: Option<Duration>| d.map_or(0.0, |d| d.as_secs_f64());
    let u = &response.usage;
    let price = price(&response.model).map(|p| cost(p, u).to_string());
    eprintln!(
        "\n[first event {:.2}s, first text {:.2}s, total {:.2}s; {} in, {} out; {}]",
        secs(t.first_event),
        secs(t.first_text),
        t.total.as_secs_f64(),
        u.input_tokens,
        u.output_tokens,
        price.as_deref().unwrap_or("unpriced model"),
    );
}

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

#[tokio::main]
async fn main() -> ExitCode {
    let _ = (build_request, preflight, stream_answer, report, summarize, Budget::new);
    let _ = StopReason::EndTurn;
    println!("ask {} {}", prompts::ASK.version(), prompts::ASK.text().len());
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new(); prompts::ASK.text().hash(&mut h); println!("defaulthasher {:x}", h.finish());
    let v = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0];
    println!("{:?} {:?}", percentile(&v, 50.0), percentile(&v, 95.0));
    ExitCode::SUCCESS
}
