//! Cost and latency engineering: cost per completed task, variants, escalation, batches.
use crate::claude::{Client, Effort, Error, Request, Response, Speed, System, TaskBudget};
use crate::pricing::Nanodollars;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone)]
pub struct TaskResult {
    pub task_id: String,
    pub succeeded: bool,
    pub cost: Nanodollars,
    pub seconds_to_result: f64,
}

#[derive(Debug)]
pub struct Summary {
    pub success_rate: f64,
    pub cost_per_run: Nanodollars,
    pub cost_per_completed_task: Option<Nanodollars>, // None if nothing succeeded
    pub p50_seconds: f64,
    pub p95_seconds: f64,
}

/// Nearest-rank percentile (chapter 2).
fn percentile(sorted: &[f64], p: f64) -> f64 {
    let rank = (p / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

pub fn summarize(results: &[TaskResult]) -> Summary {
    let n = results.len().max(1) as u64;
    let successes = results.iter().filter(|r| r.succeeded).count() as u64;
    let total: u64 = results.iter().map(|r| r.cost.0).sum(); // failed attempts count
    let mut times: Vec<f64> = results.iter().map(|r| r.seconds_to_result).collect();
    times.sort_by(f64::total_cmp);
    Summary {
        success_rate: successes as f64 / n as f64,
        cost_per_run: Nanodollars(total / n),
        cost_per_completed_task: (successes > 0).then(|| Nanodollars(total / successes)),
        p50_seconds: if times.is_empty() { 0.0 } else { percentile(&times, 50.0) },
        p95_seconds: if times.is_empty() { 0.0 } else { percentile(&times, 95.0) },
    }
}

/// A named set of settings. Applying it changes exactly these fields and nothing else.
#[derive(Debug, Clone)]
pub struct Variant {
    pub name: &'static str,
    pub model: &'static str,
    pub effort: Effort,
    pub caching: bool,
    pub task_budget: Option<u64>,
    pub speed: Speed,
}

impl Variant {
    pub const fn effort(name: &'static str, effort: Effort) -> Self {
        Variant { name, model: "claude-opus-5-5", effort, caching: true, task_budget: None, speed: Speed::Standard }
    }
}

pub fn apply_variant(mut r: Request, v: &Variant) -> Request {
    r.model = v.model.into();
    let config = r.output_config.get_or_insert_with(Default::default);
    config.effort = v.effort;
    if let Some(total) = v.task_budget {
        config.task_budget = Some(TaskBudget { total });
        r.betas.push("task-budgets-2026-03-13".into());
    }
    if !v.caching {
        r.cache_control = None;
        if let Some(System::Blocks(blocks)) = &mut r.system {
            blocks.iter_mut().for_each(|b| b.cache_control = None);
        }
    }
    r.speed = (v.speed == Speed::Fast).then_some(Speed::Fast);
    r
}

/// Run each rung until one succeeds; every attempt's cost and time count.
pub async fn escalate<F, Fut>(task_id: &str, ladder: &[Variant], run: F) -> TaskResult
where
    F: Fn(Variant) -> Fut,
    Fut: Future<Output = TaskResult>,
{
    let (mut cost, mut seconds) = (Nanodollars::default(), 0.0);
    for v in ladder {
        let r = run(v.clone()).await;
        cost += r.cost;
        seconds += r.seconds_to_result;
        if r.succeeded {
            return TaskResult { task_id: task_id.into(), succeeded: true, cost, seconds_to_result: seconds };
        }
    }
    TaskResult { task_id: task_id.into(), succeeded: false, cost, seconds_to_result: seconds }
}

#[derive(Serialize)]
struct BatchItem<'a> {
    custom_id: &'a str,
    params: &'a Request, // a single call: no tool loop inside a batch
}

#[derive(Debug, Deserialize)]
pub struct Batch {
    pub id: String,
    pub processing_status: String, // "in_progress", "canceling", "ended"
    #[serde(default)]
    pub results_url: Option<String>,
}

pub async fn submit_batch(client: &Client, requests: &[(String, Request)]) -> Result<Batch, Error> {
    #[derive(Serialize)]
    struct Body<'a> {
        requests: Vec<BatchItem<'a>>,
    }
    let body = Body { requests: requests.iter().map(|(id, r)| BatchItem { custom_id: id, params: r }).collect() };
    Ok(client.post("/v1/messages/batches", &body, &[]).await?.json().await?)
}

#[derive(Debug, Deserialize)]
pub struct BatchLine {
    pub custom_id: String,
    pub result: BatchResult,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BatchResult {
    Succeeded { message: Response },
    Errored { error: serde_json::Value },
    Canceled,
    Expired,
}

/// Wait for a batch to end, then read its results: one JSON object per line, matched by custom_id.
pub async fn collect_batch(client: &Client, batch_id: &str) -> Result<Vec<BatchLine>, Error> {
    let url = format!("{}/v1/messages/batches/{batch_id}", client.base_url());
    let results_url = loop {
        let batch: Batch = client.get(&url).await?.json().await?;
        if batch.processing_status == "ended" {
            break batch.results_url.ok_or_else(|| Error::Stream("ended batch has no results_url".into()))?;
        }
        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    };
    let text = client.get(&results_url).await?.text().await?;
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).map_err(Error::Decode)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::{CacheControl, SystemBlock, Usage, Message};
    use crate::pricing::{cost, price};

    #[test]
    fn per_task_arithmetic() {
        let opus = cost(price("claude-opus-5-5").unwrap(), &Usage { cache_read_input_tokens: 380_000, cache_creation_input_tokens: 40_000, input_tokens: 2_000, output_tokens: 9_000, ..Default::default() });
        let sonnet = cost(price("claude-sonnet-5-5").unwrap(), &Usage { cache_read_input_tokens: 1_050_000, cache_creation_input_tokens: 90_000, input_tokens: 4_000, output_tokens: 20_000, ..Default::default() });
        println!("per run: opus {opus}, sonnet {sonnet}");
        println!("per completed task: opus {}, sonnet {}", Nanodollars(opus.0 * 100 / 85), Nanodollars(sonnet.0 * 100 / 70));
        let escalated = Nanodollars(opus.0 * 55 / 100 + opus.0 * 25 / 100);
        println!("escalation per run {escalated}, per completed task {}", Nanodollars(escalated.0 * 100 / 85));
        let opus_nc = cost(price("claude-opus-5-5").unwrap(), &Usage { input_tokens: 422_000, output_tokens: 9_000, ..Default::default() });
        let sonnet_nc = cost(price("claude-sonnet-5-5").unwrap(), &Usage { input_tokens: 1_144_000, output_tokens: 20_000, ..Default::default() });
        println!("no cache per run: opus {opus_nc}, sonnet {sonnet_nc}");
        let results = vec![
            TaskResult { task_id: "a".into(), succeeded: true, cost: Nanodollars(400_000_000), seconds_to_result: 120.0 },
            TaskResult { task_id: "b".into(), succeeded: false, cost: Nanodollars(900_000_000), seconds_to_result: 600.0 },
            TaskResult { task_id: "c".into(), succeeded: true, cost: Nanodollars(500_000_000), seconds_to_result: 180.0 },
        ];
        println!("{:?}", summarize(&results));
    }

    #[test]
    fn variant_changes_only_what_it_names() {
        let base = Request {
            model: "claude-opus-5-5".into(), max_tokens: 32_000,
            system: Some(System::Blocks(vec![SystemBlock { text: "You are tern.".into(), cache_control: Some(CacheControl::default()) }])),
            messages: vec![Message::user("fix it")], cache_control: Some(CacheControl::default()), ..Default::default()
        };
        let v = Variant { name: "sonnet-low-nocache", model: "claude-sonnet-5-5", effort: Effort::Low, caching: false, task_budget: Some(100_000), speed: Speed::Standard };
        let (a, b) = (serde_json::to_value(&base).unwrap(), serde_json::to_value(apply_variant(base.clone(), &v)).unwrap());
        let mut changed: Vec<String> = Vec::new();
        for (k, val) in b.as_object().unwrap() { if a.get(k) != Some(val) { changed.push(k.clone()); } }
        for k in a.as_object().unwrap().keys() { if b.get(k).is_none() { changed.push(format!("-{k}")); } }
        println!("changed fields: {changed:?}; cache_control anywhere: {}", b.to_string().contains("cache_control"));
        println!("output_config: {}", b["output_config"]);
    }
}
