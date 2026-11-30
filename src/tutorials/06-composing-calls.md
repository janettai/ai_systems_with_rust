# 6. Composing Calls

## 1. Why This Exists

Part I treated a model call as a component: what goes in, what comes out, what it costs, how it fails. Real features rarely fit in one call. Turning a bug report into a fix plan means understanding the report, finding the relevant code and proposing changes. Reviewing a pull request means checking style, correctness and security, which are different questions. Answering a user means first working out what kind of request it is.

There are two ways to build these. In a **workflow**, your code decides the steps: call the model to do A, check the result, call it to do B, maybe concurrently with C. In an **agent** (Part III), the model decides the steps: it's given tools and a goal, and it chooses what to do next in a loop. Agents are more flexible, and more expensive, slower, harder to test and harder to contain.

This chapter covers workflows first, deliberately. Most production AI features are workflows, and many systems that were built as agents would have been better as workflows. You'll learn five composition patterns, a test for deciding when an agent is worth it, and you'll give `tern` a router that sends each request down the right path. On the Rust side, the chapter is about the two ways to run calls at once, futures in one task and spawned tasks, and what each one asks of your data.

## 2. Mental Model

### Code decides, or the model decides

![Workflow: code chooses the path. Agent: the model chooses the path.](../diagrams/ch06-workflow-vs-agent.svg)

The difference between a workflow and an agent isn't how many model calls there are. It's **who decides what happens next**. In a workflow, control flow is ordinary Rust: `match`, `for`, function calls. You can read it, test it with fakes, and know in advance the maximum number of calls it can make. In an agent, control flow is a model's output, decided at run time.

Every pattern in this chapter keeps control flow in code. That's the property that makes workflows predictable: bounded cost, bounded latency, and testable paths.

### Five patterns

**1. Chaining.** Break a task into steps, each a model call whose output feeds the next. Between steps, code can check the intermediate result (a **gate**) and stop early if it's bad. Each step does one thing, so each prompt can be specific, and each can use the model and effort it needs.

**2. Routing.** Classify the input first, then send it to a specialized handler. A cheap classification call selects among prompts, models or entire pipelines. Questions go to one path, bug reports to another, anything unclear to a human.

**3. Parallelization.** Run independent calls at the same time, then combine the results. Two variants: **sectioning** splits a task into independent parts (check style, security and correctness separately); **voting** runs the same call several times and aggregates (majority vote, or "flag if any sample says so").

**4. Orchestrator-workers.** One call plans: it decides what the subtasks are, as structured output. Code runs a worker call per subtask, often concurrently, and a final call combines the results. The plan is dynamic, but the execution is still code: the orchestrator produces a list, and code iterates it.

**5. Evaluator-optimizer.** One call produces a draft; another evaluates it against criteria; if it falls short, the evaluation goes back to the producer for another attempt. Code bounds the number of rounds.

![The five composition patterns](../diagrams/ch06-patterns.svg)

### Errors compound through chains

If each step of a chain succeeds 95% of the time, independently, then a three-step chain succeeds 0.95³ ≈ 86% of the time, and a ten-step chain 0.95¹⁰ ≈ 60%. Gates between steps help by catching failures where they happen, before later steps build on them. Fewer, better steps beat many fragile ones.

### Should this be an agent?

Before building an agent, check four things. If the answer to any of them is no, a workflow (or a single call) is the better tool:

| Question | An agent is justified when… |
|---|---|
| **Complexity**: is the task hard to specify step by step in advance? | the steps depend on what's discovered along the way ("fix this failing test" might need one edit or twenty). |
| **Value**: is the outcome worth higher cost and latency? | a good result saves real time or money; a minute and a dollar of compute per task is acceptable. |
| **Viability**: can the model actually do this kind of task? | you've seen it succeed on realistic examples, not just demos. |
| **Cost of error**: can mistakes be caught and undone? | there are tests, reviews, sandboxes or rollbacks between the agent and lasting damage. |

"Extract the title from this PDF" fails the complexity test: one call. "Summarize these 200 tickets by theme" fails it too: an orchestrator-workers workflow. "Turn this bug report into a pull request" passes all four, which is why Part III builds an agent for it.

### Two ways to run calls at once

Rust gives you two tools for concurrent model calls, and they make different demands:

![join_all keeps futures inside one task, borrowing from the caller; JoinSet spawns tasks that must own their data](../diagrams/ch06-tasks.svg)

- **Futures in one task** (`futures::future::join_all`, `buffer_unordered`, `tokio::join!`). The calls are futures polled together by the task that awaits them. They can **borrow** from the caller (`&client`, `&diff`), because the caller is guaranteed to outlive them: it's waiting on them. They interleave on one thread, which costs nothing for I/O-bound work like HTTP calls. Drop the caller and every one of them is dropped too.
- **Spawned tasks** (`tokio::spawn`, `JoinSet`). Each call becomes an independent task the runtime can run on any worker thread. A task might outlive the function that spawned it, so it must be `'static` and `Send`: it owns its data, which means `move` closures, `Arc<Client>` and owned `String`s. A `JoinSet` aborts its remaining tasks when it's dropped, which keeps "spawned" from meaning "leaked".

The default for model calls is the first: it's simpler, and the work is waiting on the network, not using the CPU. Reach for tasks when the work needs to run on several threads, or to outlive the current function. Section 5 uses both, one for each.

## 3. The Interface

There's no new API in this chapter. Every pattern is built from the pieces Part I covered:

- **`call`** (chapter 5): one model call with retries and a deadline.
- **`Client::parse`** (chapter 4): how code reads a route, a plan or an evaluation, as a Rust type.
- **`join_all` and `JoinSet`**: how independent calls run concurrently.
- **Per-call choice of model and effort** (chapter 2): a router can run on a cheap, low-effort call; the hard step can get the strong model at high effort.

Two small helpers, used from here on. `Response` gets the method chapters 3–5 kept writing out by hand:

<!-- check: in claude.rs -->
```rust
impl Response {
    /// The concatenated text blocks.
    pub fn text(&self) -> String {
        self.content.iter().filter_map(ContentBlock::as_text).collect()
    }
}
```

and building a one-message request gets a function, since every step in a workflow needs one:

<!-- check: in workflows.rs -->
```rust
pub fn ask(system: &str, user: String, max_tokens: u32, effort: Effort) -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        max_tokens,
        system: Some(system.into()),
        messages: vec![Message::user(user)],
        output_config: Some(OutputConfig { effort, ..Default::default() }),
        ..Request::default()
    }
}
```

## 4. Small Example

A two-step chain with a gate: write a commit message from a diff, but only after checking that the diff is a single logical change.

<!-- check: in workflows.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub reason: String,
    pub single_change: bool,
}

pub async fn commit_message(client: &Client, diff: &str) -> anyhow::Result<String> {
    let check = ask(
        "Decide whether a git diff is one logical change or several unrelated ones.",
        format!("<diff>\n{diff}\n</diff>"),
        2_000,
        Effort::Low,
    );
    let (scope, _) = client.parse::<Scope>(&check).await?;
    if !scope.single_change {
        anyhow::bail!("split this commit first: {}", scope.reason); // the gate
    }
    let write = ask(
        "Write a git commit message: an imperative subject under 60 characters, \
         a blank line, then a short body explaining why.",
        format!("<diff>\n{diff}\n</diff>"),
        2_000,
        Effort::Low,
    );
    Ok(call(client, &write, &RetryPolicy::default()).await?.text())
}
```

The gate costs one cheap call and turns "a muddled commit message for a muddled commit" into a clear, early error. Each step's prompt does exactly one job. Note the field order in `Scope`: `reason` comes before `single_change`, so the decision is generated after the model has written down why (chapter 4's evidence-first rule, applied to a two-field struct).

## 5. Build and Run

`tern` now accepts free-form requests and routes them:

```console
$ tern "what does parse_header do?"            # → answer a question about code
$ tern "tests/parse.rs is failing"             # → triage (chapter 4)
$ tern "review my uncommitted changes"         # → concurrent review
$ tern "make it faster"                        # → unclear: ask the user
```

### The router

The Python edition of this router is a struct with a `route` string and two optional fields, `target` and `clarifying_question`, and a comment saying which goes with which. In Rust, the route *is* the data: an enum whose variants carry exactly the fields that route needs.

<!-- check: in workflows.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub enum Route {
    /// The user wants to understand existing code
    Question { target: Option<String> },
    /// The user reports a failing test or an error and wants to know why
    Triage { target: Option<String> },
    /// The user wants feedback on changes they've made
    Review,
    /// You can't tell which of these they want, or what about
    Unclear { clarifying_question: String },
}

pub const ROUTER_SYSTEM: &str = "\
You route requests for a command-line coding assistant to one of the routes in the \
schema. Choose unclear, with one short clarifying question, when you can't tell which \
route the user wants or what they want it about. Set target to a file or test path only \
if the request names one.";

pub async fn route(client: &Client, request: &str) -> Route {
    let req = ask(ROUTER_SYSTEM, request.to_string(), 1_000, Effort::Low);
    match client.parse::<Route>(&req).await {
        Ok((route, _)) => route,
        Err(_) => Route::Unclear { clarifying_question: "Could you rephrase that?".into() },
    }
}
```

`#[serde(tag = "route")]` makes this an **internally tagged** enum: the JSON is `{"route": "unclear", "clarifying_question": "…"}`, and serde uses the `route` field to pick the variant. `schemars` turns it into one object schema per variant, each with `route` fixed to a `const`. A `Review` route can't carry a clarifying question and an `Unclear` route can't lack one: not because the prompt says so, but because no schema the API will generate against allows it. The doc comments on the variants become each option's description, so the route definitions moved out of the system prompt and onto the routes themselves.

`schemars` writes the variants under `oneOf`, which structured outputs don't support. With distinct `const` tags, at most one variant can ever match, so `anyOf` means exactly the same thing, and `output_schema` gains one more rewrite:

<!-- check: in schema.rs -->
```rust
            if let Some(variants) = obj.remove("oneOf") {
                // schemars writes enums as oneOf; with distinct tags, anyOf means the same
                obj.insert("anyOf".into(), variants);
            }
```

Dispatch is a `match`, which makes every path visible, and exhaustive:

```rust
# use std::path::Path;
# async fn answer_question(_: &Client, _: &str, _: &Path, _: Option<&str>) -> anyhow::Result<String> { todo!() }
# async fn triage_from_request(_: &Client, _: &str, _: &Path, _: Option<&str>) -> anyhow::Result<String> { todo!() }
# async fn git_diff(_: &Path) -> anyhow::Result<String> { todo!() }
async fn handle(client: &Client, request: &str, repo: &Path) -> anyhow::Result<String> {
    match route(client, request).await {
        Route::Question { target } => answer_question(client, request, repo, target.as_deref()).await,
        Route::Triage { target } => triage_from_request(client, request, repo, target.as_deref()).await,
        Route::Review => Ok(review_changes(client, &git_diff(repo).await?).await),
        Route::Unclear { clarifying_question } => Ok(clarifying_question),
    }
}
```

Add a fifth route to `Route` and `handle` stops compiling until it has an arm.

### Concurrent review (sectioning)

Reviewing changes asks three different questions. Asked in one prompt, they compete for attention; asked separately, each reviewer can be specific, and they run at the same time:

<!-- check: in workflows.rs -->
```rust
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    pub line: Option<u32>,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Blocker,
    Warning,
    Nit,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Findings {
    pub findings: Vec<Finding>,
}

pub const REVIEWERS: [(&str, &str); 3] = [
    ("correctness", "Find bugs: wrong logic, unhandled errors, edge cases, broken invariants."),
    ("security", "Find security problems: injection, unsafe deserialization, secrets in code, \
                  missing authorization checks, unsafe file paths."),
    ("tests", "Find changes in behavior that no test covers, and tests that no longer test \
               what their names say."),
];

async fn review_one(client: &Client, diff: &str, instructions: &str) -> Result<Vec<Finding>, Error> {
    let system = format!(
        "You review a git diff for one concern only: {instructions} Report only real problems, \
         with the file and line from the diff. An empty list is a good answer when there are none."
    );
    let req = ask(&system, format!("<diff>\n{diff}\n</diff>"), 8_000, Effort::Medium);
    Ok(client.parse::<Findings>(&req).await?.0.findings)
}

pub async fn review_changes(client: &Client, diff: &str) -> String {
    if diff.trim().is_empty() {
        return "No uncommitted changes.".into();
    }
    let reviews = REVIEWERS.iter().map(|(_, instructions)| review_one(client, diff, instructions));
    let results = futures::future::join_all(reviews).await;

    let mut findings = Vec::new();
    let mut failed = Vec::new();
    for ((focus, _), result) in REVIEWERS.iter().zip(results) {
        match result {
            Ok(f) => findings.extend(f),
            Err(e) => failed.push(format!("{focus} reviewer failed: {e}")),
        }
    }
    findings.sort_by(|a, b| (a.severity, &a.file, a.line).cmp(&(b.severity, &b.file, b.line)));
    let mut lines: Vec<String> = findings
        .iter()
        .map(|f| {
            let line = f.line.map_or("?".into(), |l| l.to_string());
            format!("[{:?}] {}:{line} {}", f.severity, f.file, f.message)
        })
        .collect();
    lines.extend(failed);
    if lines.is_empty() { "No findings.".into() } else { lines.join("\n") }
}
```

The three reviews are futures in one task: they borrow `client` and `diff`, nothing is cloned, and `join_all` returns their results in the order they were given, so `zip` pairs each with its reviewer's name. `join_all` waits for all three even if one fails, which is what a review wants: two reviews and a note that the third failed beat no review at all. (`futures::future::try_join_all` would instead return the first error and drop the others mid-flight. Exercise 6 compares them.)

Combining is done in code: concatenate, sort. `Severity` derives `Ord`, and for an enum the order is declaration order, so sorting by `(severity, file, line)` puts blockers first without a lookup table. No model call is needed to merge three lists. A rule of thumb: **don't use a model for anything code can do exactly.**

### Orchestrator-workers

Some tasks can't be split until you've looked at them. "Explain how authentication works in this repository" depends on which files are involved. An orchestrator call plans; code executes. This time the workers are spawned tasks, to show what that takes:

<!-- check: in workflows.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subtask {
    pub file: String,
    pub question: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// At most 6, most relevant first
    pub subtasks: Vec<Subtask>,
}

pub async fn explain_topic(client: Arc<Client>, topic: &str, repo: &Path, files: &[String]) -> anyhow::Result<String> {
    let planner = ask(
        "Plan an explanation of a topic in a codebase. Choose at most 6 files from the list \
         that are most relevant, and one specific question to ask about each.",
        format!("Topic: {topic}\n<files>\n{}\n</files>", files.join("\n")),
        4_000,
        Effort::Medium,
    );
    let (plan, _) = client.parse::<Plan>(&planner).await?;
    let subtasks: Vec<Subtask> = plan.subtasks.into_iter().filter(|s| files.contains(&s.file)).take(6).collect();

    let mut workers = tokio::task::JoinSet::new();
    for (i, s) in subtasks.into_iter().enumerate() {
        let client = Arc::clone(&client);
        let path = repo.join(&s.file);
        workers.spawn(async move {
            let source = tokio::fs::read_to_string(&path).await?;
            let req = ask(
                "Answer a question about one file.",
                format!("<file path=\"{}\">\n{source}\n</file>\n\n{}", s.file, s.question),
                4_000,
                Effort::Low,
            );
            let answer = call(&client, &req, &RetryPolicy::default()).await?.text();
            anyhow::Ok((i, format!("## {}\n{answer}", s.file)))
        });
    }
    let mut notes = Vec::new();
    while let Some(joined) = workers.join_next().await {
        notes.push(joined??); // a panic in a worker becomes an error here, not a crash
    }
    notes.sort_by_key(|(i, _)| *i);
    let notes: Vec<String> = notes.into_iter().map(|(_, n)| n).collect();

    let combine = ask(
        "Combine notes about individual files into one explanation of the topic, \
         for a developer new to this codebase. Cite files by path.",
        format!("Topic: {topic}\n\n{}", notes.join("\n\n")),
        8_000,
        Effort::Medium,
    );
    Ok(call(&client, &combine, &RetryPolicy::default()).await?.text())
}
```

What spawning demanded, line by line:

- **`client: Arc<Client>`**, and `Arc::clone` per task. A spawned task can't borrow `client` from `explain_topic`, because nothing guarantees `explain_topic` outlives it. An `Arc` gives each task shared ownership; the client is freed when the last one is dropped.
- **`async move`**, and owned values going in: the `Subtask` itself and a `PathBuf` built before the spawn. Try to use `repo` (a borrowed `&Path`) inside the task and the compiler rejects it with "borrowed data escapes outside of function".
- **`joined??`**. `join_next` yields `Result<T, JoinError>`, where `JoinError` means the task panicked or was aborted, and `T` is the task's own `anyhow::Result`. The first `?` turns a worker panic into an ordinary error for this workflow; the second propagates the worker's own failure.
- **Results arrive in completion order.** Each worker returns its index, and the notes are sorted back into plan order before combining.
- **If anything returns early**, `workers` is dropped and every task still running is aborted. That includes the `?` on a failed worker: the other workers don't keep spending money on a workflow that has already failed.

The plan is model output, so it's validated like any other: files must exist in the list, and there's a hard cap of six subtasks. The orchestrator can suggest anything; code decides what actually runs. This workflow makes at most eight calls, always. (With `call`'s retries, at most eight *successful* calls; chapter 19 counts attempts too.)

**Try it.** Run `tern` on twenty varied requests you'd plausibly type, including a few deliberately vague ones. Log each route. What to look for: requests sent down the wrong path (a review request routed to `Question`), and how often `Unclear` is chosen. Then time `review_changes` against a sequential version that awaits the three reviews one after another: the concurrent version should take roughly as long as the slowest reviewer, not the sum of all three.

## 6. What the Model Saw

Each call in a workflow sees *only what that call needs*. The router saw the request and the route schema, nothing else: no files, no diff. Each reviewer saw the diff and one concern. Each worker saw one file and one question. The combiner saw the notes, not the original files.

That isolation is a feature. A smaller, focused context is cheaper (fewer input tokens), faster (shorter prefill) and usually better (no competing instructions). It's also a constraint: the combiner can't check a worker's claim against the file, because it never saw the file. If the combination step needs to verify something, it needs the evidence passed along, or a separate verification step.

Look at the total token cost across the workflow. For `explain_topic` with six files, the six file contents are each read exactly once, by one worker. A single-call version would read all six files in one large request, which is fine for six files and impossible for six hundred. Composition is also how you scale past the context window.

## 7. What the Code Guarantees

**Guaranteed by the code:**

- **A fixed maximum number of calls per workflow**, and so a maximum cost and latency. `explain_topic` makes at most 8; `review_changes` exactly 3.
- **Every route is handled.** `handle` matches on the `Route` enum, so a route without a handler is a compile error.
- **Each route carries exactly its own fields.** The tagged enum's schema makes a clarifying question on a `Review` route ungeneratable, and its absence on `Unclear` too.
- **Gates stop bad intermediate results** from flowing into later steps.
- **Orchestrator plans are validated**: unknown files are dropped, and the number of subtasks is capped.
- **No worker outlives a failed workflow**: the `JoinSet` aborts them when it's dropped.
- **Combination that can be done exactly is done in code** (sorting, merging, counting), not by a model.

**Not guaranteed: the model only usually does it.**

- **That the router picks the right route.** A misrouted request gets a confident answer to the wrong question.
- **That reviewers find real problems and only real problems.** Each finding still needs checking (chapter 4's validator approach applies: does the file and line exist in the diff?).
- **That the plan picks the right files.** Validation ensures they exist, not that they're the relevant ones.
- **That errors don't compound.** Gates reduce compounding; they don't eliminate it.

One limit on the type-level guarantee is worth knowing. serde's `deny_unknown_fields` doesn't reject extra fields on the *unit* variant of an internally tagged enum: in a unit test, `{"route": "review", "clarifying_question": "x"}` parses happily as `Route::Review`. The API won't produce that, because the schema's `additionalProperties: false` forbids it during generation, so the guarantee holds where it matters. But if you parse the same type from somewhere other than structured outputs, serde alone won't catch the stray field. Every guarantee has an enforcer; know which one you're relying on.

## 8. Observe

**Trace a workflow as one unit.** A workflow is many calls, and debugging one needs all of them together. Give every workflow run an ID and record each step's request, response, timing and cost under it. In Rust, "do something when this scope ends, however it ends" is a `Drop` implementation:

<!-- check: in workflows.rs -->
```rust
/// Times a workflow run and reports it when dropped, however the run ends.
pub struct Workflow {
    pub run_id: String,
    start: std::time::Instant,
}

impl Workflow {
    pub fn start(name: &str) -> Self {
        let suffix: u32 = rand::random();
        Workflow { run_id: format!("{name}-{suffix:08x}"), start: std::time::Instant::now() }
    }
}

impl Drop for Workflow {
    fn drop(&mut self) {
        eprintln!("[{} finished in {:.1}s]", self.run_id, self.start.elapsed().as_secs_f64());
    }
}
```

`let run = Workflow::start("review");` at the top of a function, and the report prints when `run` goes out of scope: on success, on an early `?` return, and when an enclosing timeout drops the whole future. (`let _ = Workflow::start(…)` would drop it, and print, immediately; the binding needs a name.) Pass `run.run_id` to every call inside the workflow and write it into each transcript. Chapter 20 replaces this with `tracing` spans, which are the same idea with a standard format.

**Count routes.** Over a week of use, what fraction of requests go to each route? What to look for: a route that's never used (remove it), `Unclear` above a few percent (the route descriptions or the routes themselves may be confusing), and requests the user re-types immediately after an answer (a likely misroute).

**Measure each step's contribution.** For a chain, record how often each gate stops a run. A gate that never fires is costing a call for nothing; one that fires constantly means an upstream step is broken.

## 9. Break It

### Compound a chain

Build a five-step chain for a task that doesn't need it: extract the function names from a file, then their signatures, then their doc comments, then a summary of each, then a summary of the summaries. Run it on ten files and check each step's output. What to look for: an early mistake (a missed function in step 1) that every later step faithfully builds on, so the final output is fluent and incomplete. Then do the whole thing in one call and compare quality and cost.

### Misroute silently

Give the router requests that sit between two routes: "is this test supposed to fail?" (question or triage?), "check my fix" (review or triage?). Run each ten times. What to look for: inconsistency between samples on the same request. A router that's 50/50 on a request is telling you the routes overlap. Either sharpen the variant descriptions or make those requests `Unclear`.

### Vote with correlated errors

Run a classification five times and take the majority, expecting the error rate to fall. Then try it on an input that's genuinely misleading, such as a test failure whose backtrace points away from the real cause. What to look for: all five samples making the same mistake. Voting reduces *random* errors; it does nothing for errors every sample shares, because they come from the same model reading the same misleading input.

### An evaluator that rubber-stamps

Build an evaluator-optimizer loop for commit messages where the evaluator is asked "is this commit message good?". What to look for: it approves almost everything on the first round, including messages that break your rules. Then give it concrete, checkable criteria ("subject under 60 characters, imperative mood, body says why"), and better still, check the length in code. Evaluators need criteria as specific as the generators' instructions.

### Spawn what should have been borrowed

Rewrite `review_changes` with `tokio::spawn` for each reviewer, keeping `diff: &str`. The compiler refuses: the task might outlive `diff`. The tempting fixes are `diff.to_string()` per task (three copies of a possibly large diff) or `Box::leak` (a permanent leak per review). What to look for in your own code: spawning used where concurrency in one task would do. The borrow checker's complaint is a signal that the work doesn't need its own task.

## 10. Improve It

**Start with one call.** Build the single-call version first and measure it. Split it into a workflow only when you can name what the split improves: a specific failure, cost, latency or the context limit.

**Give each step its own model and effort.** Routing and extraction rarely need the strongest model at high effort; the step that does the real reasoning might. Measure each step separately (chapter 8), and change one step at a time.

**Make steps checkable.** Prefer intermediate outputs code can validate: structured outputs, quotes, file paths. A gate that's a deterministic check is free and reliable; a gate that's another model call is neither.

**Cap everything.** Number of subtasks, number of evaluator rounds, total tokens per workflow run. A workflow whose cost depends on model output without a cap is an agent in disguise, without an agent's controls.

**Know when you've outgrown workflows.** When the code that decides the next step starts looking like "ask the model what to do next, then do it, in a loop", you're writing an agent. Part III does that on purpose, with the controls an agent needs.

## 11. Exercises

1. Apply the four-question test to five features you've seen in AI products. Which should have been workflows? Which genuinely needed agents?
2. Add a validation step to `review_changes` that drops findings whose file isn't in the diff, or whose line number isn't in a changed hunk. Parse the diff's `@@ -a,b +c,d @@` headers to find the changed lines. How many findings does it remove on a real diff?
3. Implement voting for the router: sample it three times concurrently with `join_all` and take the majority (compare variants with `std::mem::discriminant`), falling back to `Unclear` when all three disagree. What does it cost, and on which requests does it change the outcome?
4. Write an evaluator-optimizer loop for `commit_message` with at most three rounds, an evaluator with explicit criteria, and a code check for subject length. Log how many rounds each commit takes.
5. Write unit tests for `handle` with no model calls. Make the route a parameter (or put the router behind a trait) so a test can supply a fixed `Route`. What does the exhaustive `match` catch that the tests don't?
6. Make one reviewer fail (point it at a closed port with a separate `Client`) and compare `join_all`, `try_join_all` and a `JoinSet` version. When one fails, what happens to the other two: do they finish, get dropped, or get aborted? Which behaviour does a review want, and which would a chain want?
7. Make `explain_topic` take `client: &Client` instead of `Arc<Client>` by running the workers with `buffer_unordered` instead of a `JoinSet`. What did you have to stop doing to make that compile, and what did you give up?

## 12. Checkpoint

You should now be able to answer these:

- What distinguishes a workflow from an agent?
- Name the five composition patterns and a task that suits each.
- Why do errors compound through a chain, and what do gates do about it?
- What are the four questions to ask before building an agent?
- When do you run calls as futures in one task, and when as spawned tasks? What does each require of the data they use?
- Why is `Route` an enum with data rather than a struct with optional fields, and what does that guarantee?
- Why does `explain_topic` validate the orchestrator's plan, and what does validation guarantee?
- When does voting reduce errors, and when doesn't it?

Next, [chapter 7](07-retrieval.md) solves a problem every one of these workflows has: finding the right context to put in front of the model, from a codebase far too large to send whole.
