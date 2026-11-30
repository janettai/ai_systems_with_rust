# 19. Cost and Latency Engineering

## 1. Why This Exists

Chapter 2 put a price and a stopwatch on a single call. Since then, `tern` has grown into an agent that makes dozens of calls per task, delegates to sub-agents, verifies its work and runs as a service for many users. Its cost and latency are now properties of a whole system, and they're product requirements: a fix that costs $5 and takes twenty minutes is a different product from one that costs 40 cents and takes three.

The trap in this area is optimizing the wrong number. Cost per call goes down when you switch to a cheaper model, and cost per *task* can go up, because the cheaper model needs more turns and fails more often. Latency per call goes down when you cap output, and time to a *working fix* goes up, because answers get cut off. This chapter measures the right numbers (cost per completed task, time to a verified result, and their distributions), works through the levers in the order that's safest to pull them, and uses chapter 8's evals to decide which changes are real improvements. All of the money in it is chapter 2's integer nanodollars, so every figure below is exact.

## 2. Mental Model

### Cost per completed task

The number that matters is:

```text
cost per completed task = total spend on all attempts / number of tasks completed successfully
```

Failed attempts count in the numerator. Retries count. Verification, sub-agents and judges count. Here's why it matters, with illustrative numbers (assumptions for the sake of the arithmetic, not measurements):

| Configuration | Turns per run | Input (mostly cached) | Output | Cost per run | Success | **Cost per completed task** |
|---|---|---|---|---|---|---|
| Opus 5.5, medium effort | 14 | 422,000 tokens | 9,000 | $0.464 | 85% | **$0.546** |
| Sonnet 5.5, medium effort | 30 | 1,144,000 tokens | 20,000 | $0.538 | 70% | **$0.769** |

The model with half the price per token cost more per run, because it took twice the turns and re-read a longer history on each one, and it cost 41% more per completed task, because it succeeded less often. Per-token price lists don't predict this ranking; only measurement on your own tasks does.

![Cost per run versus cost per completed task](../diagrams/ch19-per-task.svg)

(Per run, with Opus 5.5 prices: 380,000 cache-read tokens × $0.20/M + 40,000 cache-write tokens × $5.00/M + 2,000 uncached × $4.00/M + 9,000 output × $20/M = $0.464. With Sonnet 5.5 prices: 1,050,000 × $0.10/M + 90,000 × $2.50/M + 4,000 × $2.00/M + 20,000 × $10/M = $0.538. The reference crate prices both `Usage` values with chapter 2's `cost` and gets `$0.4640` and `$0.5380`, then `$0.5459` and `$0.7686` per completed task.)

### Latency is a distribution, and users feel the tail

Report latency as percentiles (chapter 2): the median says what's typical, the 95th percentile says what users regularly put up with. For an agent, measure three things:

- **time to first event**: how long before anything appears (queueing for a permit, sandbox start, the first model call's prefill);
- **time to first text**: when the user sees the agent's progress;
- **time to a verified result**: what the user actually wanted.

### The order to pull levers

Some changes cut cost or latency without any risk to quality. Others trade quality for savings. Do the free ones first, and treat each trade as an experiment:

![Free wins first, then trade-offs, each checked against the eval](../diagrams/ch19-levers.svg)

**Free (no quality risk):**

1. **Prompt caching** (chapter 11): the biggest single lever for agent loops. Verify the hit rate. Section 2's two runs would cost $1.8680 and $2.4880 without it, four times as much.
2. **Input hygiene**: bounded tool outputs, focused retrieval, tool definitions loaded on demand (chapters 7, 10, 11).
3. **Loop hygiene**: sub-agents for bulky, self-contained reading (chapter 14); compaction for very long runs. Note what's *not* here: clearing old tool results makes room in the context window, but each clearing rewrites the cached prefix, so with caching on it often costs more than it saves. Use it for room, not for money.
4. **Output hygiene**: ask for the output shape you need. Not a tight `max_tokens`: that cuts answers off, and a cut-off attempt is a failed attempt.
5. **Batch processing**: half price for work nobody is waiting for.

**Trade-offs (measure each against the eval):**

6. **Effort**: lower effort, less thinking, fewer tokens, faster turns. Often the largest trade-off lever, and frequently free on easy workloads.
7. **Task budgets** (chapter 13): the model paces itself to a token allowance.
8. **Model choice**: last, and priced in cost per completed task, including "the stronger model at lower effort".
9. **Multi-model designs**: routing, escalation and sub-agents on cheaper models (chapters 6 and 14).

### Escalate instead of choosing

When you have a reliable signal of failure (tests, a validator, chapter 13's verification), you don't have to pick one setting for everything. Run every task at a cheaper setting and re-run only the failures at a more expensive one. With illustrative numbers: suppose low effort costs 55% as much per run and succeeds 75% of the time, and medium effort succeeds on 40% of the tasks low effort failed.

```text
medium for everything:              $0.464 per run,  85% success  →  $0.546 per completed task
low first, medium on failures:      0.55 × $0.464 + 25% × $0.464 = $0.371 per run
                                    75% + 25% × 40% = 85% success  →  $0.437 per completed task
```

Same success rate, 20% cheaper per completed task, in this example. The price is latency: tasks that fail the first time take two attempts.

### Latency levers

| Lever | Helps | Costs |
|---|---|---|
| streaming (chapter 2) | perceived latency: text appears immediately | nothing |
| prompt caching | time to first token, on long prefixes | nothing |
| pre-warming the cache (chapter 11) | the first request of a session | a cache write |
| less input | prefill time | needs retrieval to work |
| lower effort | time per turn | possibly quality |
| parallel tool calls and sub-agents | wall-clock time for independent work | more tokens, coordination |
| fewer turns (better tools, clearer tasks) | everything | design work |
| **fast mode** | output speed: up to 2.5× more tokens per second | double the price per token |

## 3. The Interface

**Batches.** `POST /v1/messages/batches` takes up to 100,000 requests, each a `custom_id` and the `params` of an ordinary Messages request. Results arrive within 24 hours (usually much sooner) at 50% off every token, including cache reads and writes. `GET /v1/messages/batches/{id}` reports `processing_status`; once it's `ended`, the batch's `results_url` returns one JSON object per line, each a `custom_id` and a result: `succeeded` with the message, or `errored`, `canceled` or `expired`. Each request in a batch is a single call: there's no tool loop inside a batch. So batches suit single-call work (classification, triage, grading, summarizing), not multi-turn agent runs.

**Fast mode.** On Claude Opus 5.5, `"speed": "fast"` runs the same model with up to 2.5 times higher output speed, at twice the standard price per token. It has its own rate limit, and it isn't available in batches. `usage.speed` says which speed actually served the request. `Request` and `Usage` both gain the field:

<!-- check: in claude.rs -->
```rust
    /// "fast" for higher output speed at a higher price (Opus 5.5); absent for standard.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed: Option<Speed>,
```

<!-- check: in claude.rs -->
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Speed {
    Standard,
    Fast,
}
```

(Adding `speed` to `Usage` broke one struct literal in the reference crate's tests, a `Usage { … }` that listed every field. `..Default::default()` in the literal, as chapter 3 recommended for `Request`, would have absorbed it.)

**Effort** is `output_config.effort` (chapter 1). **Task budgets** are `output_config.task_budget` (chapter 13). Changing the top-level effort between requests in one conversation invalidates the cached conversation; current models also accept a per-message effort change, as a mid-conversation system message, that keeps the cache.

## 4. Small Example

Compute cost per completed task, and latency percentiles, from eval results:

<!-- check: in cost.rs -->
```rust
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
```

`cost_per_completed_task` is an `Option`: a variant that completed nothing doesn't have a cost per completed task, and `None` says so instead of a division by zero or an infinity that sorts strangely in a report. For three tasks costing $0.40, $0.90 and $0.50, where the $0.90 one failed, the reference crate's test prints `cost_per_run: $0.60`, `cost_per_completed_task: Some($0.90)`: the failure's cost is spread over the two successes. Every comparison in this chapter is two calls to this function on the same tasks, under different settings.

## 5. Build and Run

### Variants as data

A variant is a named set of settings applied to the same agent, and every experiment compares variants on the same eval tasks (chapter 8):

<!-- check: in cost.rs -->
```rust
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
```

`apply_variant` takes a `Request` and returns one, changing exactly the fields the variant names. Because `Request` is a typed struct, turning caching off means two assignments the compiler checks, not a search through a JSON dictionary for keys that might be spelled two ways. The reference crate's test applies a variant (Sonnet, low effort, no caching, a task budget) to a cached request and diffs the serialized results:

```text
changed fields: ["model", "system", "output_config", "-cache_control"]; cache_control anywhere: false
output_config: {"effort":"low","task_budget":{"type":"tokens","total":100000}}
```

The model, the system prompt (its breakpoint removed), the output configuration, and the top-level `cache_control` (gone); nothing else. That's the property that makes a sweep compare like with like, and it's cheap to keep as a test.

### Run an effort sweep

The first experiment for any workload, because it's the cheapest trade-off to test and the most often worthwhile:

```rust
async fn run_sweep<F, Fut>(tasks: &[String], variants: &[Variant], run_task: F)
where
    F: Fn(String, Variant) -> Fut,
    Fut: Future<Output = TaskResult>,
{
    println!("{:10} {:>8} {:>9} {:>9} {:>7} {:>7}", "variant", "success", "$/run", "$/done", "p50 s", "p95 s");
    for v in variants {
        let mut results = Vec::new();
        for t in tasks {
            results.push(run_task(t.clone(), v.clone()).await); // one setting at a time, same task order
        }
        let s = summarize(&results);
        let done = s.cost_per_completed_task.map_or("n/a".to_string(), |c| c.to_string());
        println!(
            "{:10} {:>7.0}% {:>9} {:>9} {:>7.0} {:>7.0}",
            v.name, s.success_rate * 100.0, s.cost_per_run.to_string(), done, s.p50_seconds, s.p95_seconds
        );
    }
}
```

Run it with `[Variant::effort("low", Effort::Low), Variant::effort("medium", Effort::Medium), Variant::effort("high", Effort::High)]`. Running each setting over all tasks before starting the next keeps cache behaviour comparable between settings. What to look for in the result: a **flat** curve (lower effort does the job: take the savings), a **steep** one (higher effort earns its cost: keep it), or a **mixed** one, where some tasks flip between settings. A mixed curve is the case for escalation.

### Escalate on failure

<!-- check: in cost.rs -->
```rust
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
```

`escalate` is generic over the function that runs a task, so the same ladder works for the real agent, for a recorded replay of past runs, and for a test double. It only works because "succeeded" is decided by code: chapter 13's verification, not the model's opinion of its own work. Each rung should start from a fresh worktree (chapter 15), so a failed cheap attempt doesn't leave its changes behind for the expensive one.

### Move waiting work to batches

Nightly jobs have nobody waiting: triaging every failing test in CI (chapter 4's `tern triage`, a single structured call per failure), grading yesterday's eval runs, summarizing the day's agent runs for a report. Each is a batch of single calls:

<!-- check: in cost.rs -->
```rust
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
```

The batch body borrows each `Request` (`params: &'a Request`), so submitting 50,000 requests serializes them without cloning them. Results are matched by `custom_id`, never by position, and `BatchResult` is an enum, so code that reads the results has to decide what to do with an errored, canceled or expired item: usually, collect them for resubmission. (`collect_batch` reads the whole results file into memory; for very large batches, stream it line by line with `chunk()`, the way chapter 2 read SSE.) The client gained a small `get` method with the same headers and errors as `post`, and `post` became `pub(crate)` so modules like this one can use it.

Half price for every one of those calls, with no change to their quality: it's the same model, the same prompt and the same output.

### Spend fast mode where a person is waiting

Fast mode doubles the price for faster output, which is worth it only where a person is watching output arrive: the final explanation a user reads, an interactive question. It's rarely worth it for an agent's intermediate turns, where the time is dominated by tool execution and nobody reads the text as it streams. Make it a per-route decision (a `Variant` with `speed: Speed::Fast` for the `ask` route), measured by time to first text and time to result.

**Try it.** Take your `tern fix` eval set (chapter 9's exercise 6) and run the effort sweep: low, medium and high. Then run the escalation ladder. What to look for: the shape of the curve, cost per completed task for each, and the p95 time to result. Are there tasks that only high effort solves? Those are your hard tail, and they decide whether escalation pays.

## 6. What the Model Saw

Under different variants, the model saw almost the same requests: the same tools, system prompt and task. What changed was the effort setting (how much it was allowed to think), sometimes a task budget countdown, and sometimes a different model reading it entirely.

That's worth keeping in mind when reading sweep results. Lower effort doesn't change the prompt; it changes how much reasoning the model does before acting. When low effort fails a task medium solves, the transcripts usually show why: a skipped check, a hastier first guess, fewer files read. Reading a few failing transcripts at each level tells you more about where the effort goes than the numbers alone.

Batch requests saw exactly what the equivalent real-time requests would have seen. Fast mode served the same model, with the same behaviour, faster. Neither changed the model's world at all. That's why they're on the free side of the ledger: batching changes when you get the answer, and fast mode changes what you pay for speed.

## 7. What the Code Guarantees

**Guaranteed by the harness:**

- **Cost per completed task includes everything**: failed attempts, escalations, verification, sub-agents and judges are all in the numerator, in exact integer arithmetic.
- **A variant that completes nothing has no cost per completed task**, rather than an infinity.
- **Variants differ only in the settings they name.** `apply_variant` changes nothing else, and a test diffs the serialized request to prove it.
- **Escalation is decided by verification, not by the model.**
- **Batch results are matched by `custom_id`**, never by position, and every non-success is a variant the reading code must handle.
- **Fast mode is used only where configured**, and `usage.speed` records which speed actually served each request.

**Not guaranteed: needs measurement.**

- **That a cheaper setting keeps quality.** Only the eval, on your tasks, says so, with chapter 8's caveats about sample size.
- **That a result from last month still holds.** New models and prompt changes move these curves. Re-sweep after any change to the model or the prompt.
- **That averages represent users.** A setting that's cheaper on average can be much worse on the hardest tenth of tasks, which is where users notice.

## 8. Observe

**Break cost down by component.** For each route (`ask`, `triage`, `fix`) and each day: uncached input, cache writes, cache reads and output, plus each component's share of the bill. What to look for: cache reads small relative to input (caching isn't working, chapter 11), output dominating (effort or verbose answers), or one route accounting for most of the spend.

**Watch the tail.** Rank tasks by cost. In agent workloads, a small fraction of tasks often accounts for a large share of the spend. Read the most expensive runs: are they hard tasks that deserved the cost, or runs that looped (chapter 13's stuck detection) and should have been stopped earlier?

**Track cost per completed task over time.** Plot it weekly, next to success rate. A rise with no rise in success rate is a regression: a cache break, a prompt change that added turns, a tool that started returning bigger outputs.

## 9. Break It

### A cheaper model that needs three times the turns

Switch `tern fix`'s main loop to a cheaper model and run the eval. What to look for: cost per call down, turns per task up, input tokens per run up even more (more turns, each re-reading a longer history), success rate down, and cost per completed task possibly *higher*, as in section 2's table. Then try the strong model at low effort instead. It's often the cheaper configuration of the two.

### Cap the output

Set `max_tokens` to 2,000 across the agent "to save money". What to look for: responses ending with `stop_reason: "max_tokens"`, some mid-way through a tool call (chapter 9: never executed), failed runs, and cost per completed task rising, because capped attempts are cheaper per attempt but solve proportionally fewer tasks.

### Batch something interactive

Route `tern ask` through the Batches API to halve its cost. What to look for: answers arriving minutes or hours later. Batching is for work nobody is waiting on. Price is one requirement; latency is another.

### Break the cache with a variant

Run a sweep that changes effort at the top level *between turns* of each run (low for the first turns, high after), and watch the cache. What to look for: cache reads dropping on every change, because a top-level effort change invalidates the cached conversation. Use the per-message effort form if you need to change effort mid-conversation.

## 10. Improve It

**Make cost per completed task a release metric.** Report it next to success rate in every eval run (chapter 21), and treat a significant rise as a regression, like a drop in accuracy.

**Budget by percentile.** Set per-run budgets from the cost distribution of successful runs: the 90th percentile is a sensible starting point, and runs that exceed it are worth reading before raising it.

**Separate interactive and background capacity.** Interactive runs get priority, fast mode where it's measured to help, and the main rate limit. Background work goes to batches, or to a separate `Client` with its own concurrency limit and, ideally, its own workspace (chapter 5).

**Re-sweep after every model release.** The best setting moves when models change. The cheapest upgrade is often the newer model at a lower effort setting than the old one needed, but only a sweep on your tasks shows it.

**Remember people are a cost too.** A run that costs 30 cents and needs a developer to fix its half-right patch is more expensive than a $2 run that's right. Include review time in your sense of cost per completed task, even when you can't put an exact number on it.

## 11. Exercises

1. Reproduce section 2's per-run arithmetic with `pricing::cost` from the stated token counts, then redo it with the cache turned off for both configurations (all input at the uncached price). How does the ranking change, and by how much?
2. Run the effort sweep on ten `tern fix` tasks with three repetitions each. Plot success rate against cost per completed task for each effort level. Is the curve flat, steep or mixed?
3. Implement the escalation ladder against the real agent and compare it with the best single setting from exercise 2 on cost per completed task, success rate and p95 time to result.
4. Move `tern triage` for a batch of 50 CI failures to the Batches API with `submit_batch` and `collect_batch`. Compare the total cost with the same 50 run in real time, and record how long the batch took. Add batch pricing to `pricing.rs` first (chapter 2's exercise 3).
5. Measure fast mode on `tern ask` for twenty questions: time to first text, total time and cost, standard versus fast. For which questions does the speed-up matter to you? Price fast mode correctly: add a `Price::fast()` that doubles each rate, and choose it from `usage.speed`.
6. Write a weekly cost report from your transcripts: cost per completed task by route, the five most expensive runs, and the cache hit rate, with a comparison to the previous week.

## 12. Checkpoint

You should now be able to answer these:

- Why is cost per completed task the right metric, what goes in its numerator, and why is it an `Option`?
- In section 2's example, why did the cheaper model cost more per completed task?
- Which levers are free and which are trade-offs, and in what order should you try them?
- When does escalating on failure beat choosing one setting, and what does it need to work?
- What does `apply_variant` guarantee, and how is that tested?
- What are batches good for, and why can't they run an agent loop?
- When is fast mode worth double the price?

Next, [chapter 20](20-observability-for-ai-systems.md) makes all of these numbers visible in one place: traces of every run, metrics for cost and latency, and the logs you need when something goes wrong.
