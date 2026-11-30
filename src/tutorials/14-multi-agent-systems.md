# 14. Multi-Agent Systems

## 1. Why This Exists

`tern` is now one agent doing everything in one context: searching the codebase, reading files, editing, testing, and checking its own work. Two problems grow with the size of the task. Its context fills with material that mattered for five minutes (thirty files read to find one function) and then sits there for the rest of the run, diluting its attention. And it's checking its own work, with the same blind spots that produced the work.

**Multi-agent systems** address both by giving parts of a task to separate agents, each with its own context, instructions and sometimes its own model. A **sub-agent** can search through thirty files and return one paragraph. A **reviewer** that never saw the reasoning behind a change can look at the diff with fresh eyes.

They also add cost, latency, coordination problems and new ways to fail: sub-agents that lack context the main agent had, two agents changing the same file, and results that degrade as they pass from agent to agent. This chapter adds two sub-agents to `tern`, an investigator and a reviewer, and is equally concerned with when *not* to split work. In Rust, the most important rule of the chapter, "only one agent writes", stops being a convention and becomes a constructor that refuses to build anything else.

## 2. Mental Model

### A sub-agent is a tool that runs an agent

![A sub-agent: its own context and loop, returning only a result](../diagrams/ch14-subagent.svg)

From the main agent's point of view, a sub-agent is just a tool: it calls `investigate("where are HTTP headers parsed?")` and gets back a short report. Behind that tool, the harness runs a complete agent loop (chapter 9) with its own system prompt, its own tools, its own limits and its own context window. When the sub-agent finishes, its context is thrown away. Only the report crosses back.

That boundary is the point:

- **Context isolation.** Everything the sub-agent read stays in the sub-agent's context. The main agent's context grows by the size of the report, not by the size of the investigation.
- **Focus.** The sub-agent's prompt and tools are specific to its job, so it isn't weighing unrelated instructions or tools.
- **Choice of model.** Reading-heavy work can run on a cheaper, faster model. The main loop stays on one model, so its prompt cache keeps working (caches are per model, chapter 11).
- **Parallelism.** Independent investigations can run at the same time.

### What isolation costs

The same boundary that keeps the main context clean also cuts off information in both directions:

- **The sub-agent knows only what it's told.** If the main agent learned that `parse_header` was deliberately changed last week, and doesn't say so in the task, the sub-agent doesn't know.
- **The main agent knows only what's reported.** If the report leaves out a detail, it's gone. Each hand-off is a lossy summary, and errors compound across hand-offs like chapter 6's chains.
- **Total tokens go up.** Each sub-agent re-reads its own prefix and builds its own history.

Is that worth it? Some arithmetic. Suppose an investigation reads 60,000 tokens of files, and the main agent continues for another 20 turns afterwards.

```text
main agent carries the 60,000 tokens for 20 turns:
    uncached at $4.00/M:          60,000 × 20 × $4.00 / 1M = $4.80
    cached at $0.20/M:            60,000 × 20 × $0.20 / 1M = $0.24
main agent carries a 1,000-token report instead:
    cached:                        1,000 × 20 × $0.20 / 1M = $0.004

the sub-agent's own run (10 turns, 300,000 input and 4,000 output tokens, uncached):
    on Claude Sonnet 5.5:   $0.64          on Claude Haiku 5.5:   $0.03
```

The money case is weaker than it first looks: with caching, carrying the files costs only $0.24, and a sub-agent on a mid-sized model costs more than that. Sub-agents mostly pay for themselves in **attention and room**, not dollars: a main context that's 60,000 tokens smaller is easier for the model to work with, and a long run has more room before it needs clearing or compaction. When the work is reading-heavy and a small model can do it, they save money too.

### When to split, when not to

Split when:

- a sub-task is **reading-heavy** and its result is **small** (search, investigation, summarizing a large log);
- sub-tasks are **independent** and can run in parallel (investigate three hypotheses at once);
- you want an **independent check** that doesn't share the worker's reasoning (review).

Don't split when:

- the sub-task needs **most of what the main agent knows** (you'd have to pass the whole context anyway);
- the work is **tightly coupled** (two agents editing related code need each other's every change);
- the task is **small** (the overhead of another agent costs more than it saves).

### One writer

The simplest rule that prevents most multi-agent failures: **only one agent changes things.** Sub-agents read, search, test and report; the main agent edits. Two agents editing the same files need locking, merging and conflict resolution, a distributed-systems problem that agents handle poorly. `tern` enforces this where it can't be forgotten: the investigator's constructor rejects any tool that isn't read-only.

## 3. The Interface

There's no special API for sub-agents on the Messages API: a sub-agent is another loop, with another message list, possibly another model, run by your harness. Everything from chapters 9–13 applies to each one.

Two practical points:

- **Pass the task, not the transcript.** A sub-agent's first user message is a task written by the main agent (or by your code), stating everything the sub-agent needs. Don't give it the main agent's full history; that defeats the isolation.
- **Get structured results.** Have the sub-agent end by calling a `report` tool with a schema (chapter 4), so the main agent and the harness get something they can validate, not a free-form essay.

Hosted agent platforms (Appendix C) offer multi-agent orchestration as a built-in feature, with a lead agent delegating to a roster of sub-agents. The design questions in this chapter are the same either way.

## 4. Small Example

A sub-agent is chapter 9's loop with a different configuration, ending on a typed report instead of `end_turn`. Written once, generically:

<!-- check: in subagents.rs -->
```rust
/// Everything that makes one agent different from another. The loop is shared.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub name: &'static str,
    pub model: &'static str,
    pub system: &'static str,
    pub effort: Effort,
    pub max_turns: u32,
    pub max_cost: Nanodollars,
}

#[derive(Debug, thiserror::Error)]
pub enum SubagentError {
    #[error("{0} stopped: {1}")]
    Stopped(&'static str, String),
    #[error(transparent)]
    Call(#[from] crate::reliability::CallError),
}

/// Run an agent until it calls `report` with a value of type R that passes `check`.
pub async fn run_reporting_agent<R>(
    client: &Client,
    config: &AgentConfig,
    tools: &[Box<dyn Tool>],
    task: String,
    check: impl Fn(&R) -> Vec<String>,
) -> Result<(R, Nanodollars), SubagentError>
where
    R: DeserializeOwned + JsonSchema,
{
    let mut definitions: Vec<ToolSpec> = tools.iter().map(|t| t.definition()).collect();
    definitions.push(ToolSpec::Custom(ToolDefinition {
        name: "report".into(),
        description: "End your work by reporting your result. It is checked before it's accepted.".into(),
        input_schema: crate::schema::output_schema::<R>(),
        strict: true,
    }));
    definitions.sort_by(|a, b| a.name().cmp(b.name()));
    let mut request = Request {
        model: config.model.into(),
        max_tokens: 16_000,
        system: Some(config.system.into()),
        messages: vec![Message::user(task)],
        output_config: Some(OutputConfig { effort: config.effort, ..Default::default() }),
        tools: definitions,
        ..Request::default()
    };
    let mut spent = Nanodollars::default();
    for _turn in 1..=config.max_turns {
        let response = call(client, &request, &RetryPolicy::default()).await?;
        spent += price(&response.model).map(|p| cost(p, &response.usage)).unwrap_or_default();
        let calls: Vec<(String, String, serde_json::Value)> = response.content.iter().filter_map(|b| match b {
            ContentBlock::Known(Block::ToolUse { id, name, input }) => Some((id.clone(), name.clone(), input.clone())),
            _ => None,
        }).collect();
        let stop = response.stop_reason;
        request.messages.push(Message { role: Role::Assistant, content: response.content });
        if stop != Some(StopReason::ToolUse) || calls.is_empty() {
            return Err(SubagentError::Stopped(config.name, format!("ended without a report ({stop:?})")));
        }
        let others: Vec<_> = calls.iter().filter(|(_, name, _)| name != "report").cloned().collect();
        let mut done = run_turn(tools, &others).await.into_iter();
        let mut results = Vec::new();
        for (id, name, input) in &calls {
            if name != "report" {
                results.push(done.next().expect("one result per call"));
                continue;
            }
            let problems = match R::deserialize(input) {
                Ok(report) => {
                    let problems = check(&report);
                    if problems.is_empty() {
                        return Ok((report, spent));
                    }
                    problems
                }
                Err(e) => vec![format!("The report doesn't match its schema: {e}")],
            };
            let content = format!("Report not accepted:\n- {}", problems.join("\n- "));
            results.push(ContentBlock::Known(Block::ToolResult { tool_use_id: id.clone(), content, is_error: true }));
        }
        request.messages.push(Message { role: Role::User, content: results });
        if spent >= config.max_cost {
            return Err(SubagentError::Stopped(config.name, format!("budget spent ({spent})")));
        }
    }
    Err(SubagentError::Stopped(config.name, "turn limit".into()))
}
```

The type parameter does most of the work. `R` is the report's type: its schema becomes the `report` tool's `input_schema`, the model's call is deserialized into an `R`, and `check` decides whether that `R` is acceptable. A rejected report goes back as an error result, exactly as chapter 13's `finish` did, and the loop continues. The same function runs an investigator returning findings, a test-runner returning a pass/fail summary, or anything else: an agent is a configuration plus a report type, and a multi-agent system is several of them run by the same harness.

`AgentConfig` uses `&'static str` for its text fields, so configurations can be `const`s (section 5's `INVESTIGATOR` is one) with no allocation. A configuration built at run time from a file would use `String` instead.

## 5. Build and Run

### The investigator

The investigator answers a question about the codebase using read-only tools, on a model that's cheaper than the main one, and ends with a structured report whose claims the harness checks:

<!-- check: in subagents.rs -->
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    /// What this location shows, in one sentence
    pub claim: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvestigationReport {
    /// Up to 8 code locations that support the answer
    pub findings: Vec<Finding>,
    /// Direct answer to the question, in at most five sentences
    pub answer: String,
    pub confidence: Confidence,
}

pub const INVESTIGATOR: AgentConfig = AgentConfig {
    name: "investigator",
    model: "claude-sonnet-5-5",
    system: "You investigate questions about a Rust codebase for another agent, which will act on \
             your report without seeing what you read. Search and read as needed, then call report. \
             Every finding must cite a file and line you actually read, because each one is checked. \
             If you can't find the answer, say so in the answer and set confidence to low, rather \
             than guessing.",
    effort: Effort::Low,
    max_turns: 15,
    max_cost: Nanodollars(400_000_000), // $0.40
};
```

The fields are in evidence-first order (chapter 4): findings, then the answer that rests on them, then confidence. The harness validates every finding against the repository before anything reaches the main agent, and formats a report that passes compactly:

<!-- check: in subagents.rs -->
```rust
pub fn check_findings(repo: &std::path::Path, report: &InvestigationReport) -> Vec<String> {
    let mut problems = Vec::new();
    if report.findings.len() > 8 {
        problems.push(format!("Report at most 8 findings, not {}.", report.findings.len()));
    }
    for f in report.findings.iter().take(8) {
        match safe_path(repo, &f.file) {
            Err(e) => problems.push(e.to_string()),
            Ok(path) => {
                let lines = std::fs::read_to_string(&path).map(|t| t.lines().count()).unwrap_or(0);
                if !(1..=lines as u32).contains(&f.line) {
                    problems.push(format!("{} has no line {} (it has {lines} lines)", f.file, f.line));
                }
            }
        }
    }
    problems
}

pub fn format_report(r: &InvestigationReport, spent: Nanodollars) -> String {
    let mut lines = vec![r.answer.clone(), String::new(), format!("Confidence: {:?}. Evidence:", r.confidence)];
    lines.extend(r.findings.iter().take(8).map(|f| format!("- {}:{}: {}", f.file, f.line, f.claim)));
    lines.push(format!("(investigation cost {spent})"));
    lines.join("\n")
}
```

### Delegation as a tool

The main agent gets one new tool, and its sub-agent can only read:

<!-- check: in subagents.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvestigateArgs {
    /// A specific question about the codebase
    pub question: String,
    /// Anything you already know that the investigator needs: constraints, what you've ruled out, relevant names
    pub context: String,
}

/// The main agent's delegation tool. Its sub-agent can only read.
pub struct Investigate {
    client: Arc<Client>,
    repo: PathBuf,
    read_tools: Vec<Box<dyn Tool>>,
    slots: Arc<tokio::sync::Semaphore>, // at most this many investigations at once
}

impl Investigate {
    /// Refuses any tool that isn't read-only: sub-agents never write.
    pub fn new(client: Arc<Client>, repo: PathBuf, read_tools: Vec<Box<dyn Tool>>, concurrency: usize) -> Result<Self, String> {
        if let Some(t) = read_tools.iter().find(|t| !t.read_only()) {
            return Err(format!("{} is not read-only; investigators can't have it", t.name()));
        }
        Ok(Investigate { client, repo, read_tools, slots: Arc::new(tokio::sync::Semaphore::new(concurrency)) })
    }
}

impl TypedTool for Investigate {
    type Args = InvestigateArgs;
    const NAME: &'static str = "investigate";
    const DESCRIPTION: &'static str = "Delegate a reading-heavy question to an investigator agent with its own \
        context, and get back a short report with checked file:line evidence. Use it for questions that need many \
        files read (where is X handled, how does Y work end to end), not for reading one known file. The \
        investigator sees only your question and context, not this conversation. Several investigate calls in one \
        turn run in parallel.";

    async fn run(&self, a: InvestigateArgs) -> Result<String, ToolError> {
        let _slot = self.slots.acquire().await.map_err(|_| ToolError::Failed("investigations are shut down".into()))?;
        let task = format!("Question: {}\n\nWhat the requesting agent already knows:\n{}", a.question, a.context);
        let check = |r: &InvestigationReport| check_findings(&self.repo, r);
        match run_reporting_agent(&self.client, &INVESTIGATOR, &self.read_tools, task, check).await {
            Ok((report, spent)) => Ok(format_report(&report, spent)),
            Err(e) => Err(ToolError::Failed(format!("Investigation failed: {e}"))),
        }
    }
}
```

Three decisions are encoded here:

- **One writer, enforced at construction.** `Investigate::new` checks every tool's `read_only()` and refuses the set if any can write. There's no way to build an investigator that edits files; the error is `edit_file is not read-only; investigators can't have it`. And because the investigator's tool list is fixed when it's built, and doesn't contain `investigate`, delegation depth is one.
- **The `context` field matters more than it looks.** The investigator sees *nothing* of the main conversation, so the description says so, and the schema makes the main agent write down what it knows. A delegation without context is a common source of reports that answer the wrong question.
- **At most three at once.** `Investigate` is read-only as a tool, so chapter 10's scheduler runs several from one turn concurrently. The `Arc<Semaphore>` caps how many run at a time, which bounds both the rate-limit pressure (chapter 5) and the cost of a burst of delegation. The permit is held for the whole investigation (`_slot` lives until `run` returns).

The reference crate tests both halves against a fake API. An investigator whose first report cites `src/lib.rs` line 999 in a four-line file has it sent back, and its corrected report comes through formatted:

```text
Empty input is handled in parse, which returns None.

Confidence: High. Evidence:
- src/lib.rs:2: parse returns None for empty input
(investigation cost $0.0110)
```

The $0.0110 is two Sonnet 5.5 calls at the scripted 2,000 input and 150 output tokens each: the rejected report was paid for too. And six investigations started at once, each taking 300 ms at the fake server, with three slots, finish in `0.61s`: two batches of three.

### The reviewer

The reviewer runs when the main agent calls `finish`, after chapter 13's tests pass. It's deliberately given less than the main agent had: the task, the diff, and a narrow rubric. Not the reasoning, not the transcript.

<!-- check: in subagents.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Review {
    /// Specific problems, each citing a file and line from the diff; empty if none
    pub concerns: Vec<String>,
    /// True if the change special-cases test inputs instead of fixing the logic
    pub special_cases_tests: bool,
    /// True if the diff changes code unrelated to the task
    pub unrelated_changes: bool,
}

pub const REVIEW_SYSTEM: &str = "\
You review a code change made by another agent, before it's handed to a developer. You \
see the task and the diff only. Check the criteria in the schema; report only specific \
problems you can point to in the diff. A clean change with no concerns is a good outcome.";

pub async fn review(client: &Client, task: &str, diff: &str) -> Result<Review, crate::claude::Error> {
    let request = crate::workflows::ask(REVIEW_SYSTEM, format!("<task>\n{task}\n</task>\n<diff>\n{diff}\n</diff>"), 8_000, Effort::Medium);
    Ok(client.parse::<Review>(&request).await?.0)
}
```

This reviewer is a single call, not a looping agent: it doesn't need tools to judge a diff against a task. That's a deliberate choice worth generalizing: **use the least machinery that does the job.** If a review needed to run code or read surrounding files, it would become a `run_reporting_agent` with read-only tools and `Review` as its report type.

If the review flags a problem, `finish` returns its concerns to the main agent as an error, and the main agent decides what to do. The reviewer advises; the harness and the tests decide.

### The whole system

![tern with an investigator and a reviewer](../diagrams/ch14-system.svg)

Three roles, one writer:

| Role | Model | Tools | Writes? | Sees |
|---|---|---|---|---|
| main agent | `claude-opus-5-5` | read, edit, run, plan, investigate, finish | yes | the task and its own history |
| investigator | `claude-sonnet-5-5` | search, read, list (read-only, checked) | no | one question and the context it was given |
| reviewer | `claude-opus-5-5` | none | no | the task and the diff |

**Try it.** Run `tern fix` on a bug in a large repository with and without the `investigate` tool. What to look for: how often the main agent delegates, and with what kind of question; the main agent's input tokens per turn after an investigation, compared with the run that read the files itself; total cost of each run, including the investigators; and whether the investigators' reports ever miss something the main agent then has to find itself. Then look at what the reviewer flags: real problems, or noise?

## 6. What the Model Saw

Each agent saw a different world.

The **main agent** saw its usual context, plus, after delegating, a tool result of a dozen lines: an answer, a confidence level, and several `file:line` citations. It never saw the twelve files the investigator read. If it needs more, it can read the cited lines itself, which is a much smaller read than repeating the investigation.

The **investigator** saw a short system prompt, read-only tools, and a task consisting of the question and whatever context the main agent wrote. It had no idea a bug was being fixed, which tests were failing, or what the main agent had already tried, unless the context said so. When reports are wrong, this is usually why.

The **reviewer** saw the task and the diff. It didn't see the reasoning that led to the change, so it couldn't be persuaded by it, which is exactly what makes its judgment independent. It's the same model as the main agent, though, so it can share the same general blind spots. Independence of context isn't independence of judgment. A reviewer on a different model, or a human, is more independent still.

## 7. What the Code Guarantees

**Guaranteed by the harness:**

- **Only the main agent can change files.** An investigator can't be constructed with a tool that writes.
- **Every finding in a report cites a file and line that exist in the repository**, checked before the report reaches the main agent.
- **Every report matches its type**, because it's deserialized into `R` before `check` sees it.
- **Each sub-agent run is bounded** by its own turn and cost limits, and at most three run concurrently.
- **Sub-agents can't delegate further**: their tool list is fixed at construction and doesn't include `investigate`, so delegation depth is one.
- **The main loop's model never changes**, so its prompt cache is unaffected by sub-agents on other models.
- **A run can't be marked done until tests pass and the reviewer's concerns have been returned to the main agent.**

**Not guaranteed: depends on the models and the hand-offs.**

- **That a report is right.** Its citations exist; whether they support its answer is the investigator's judgment.
- **That the main agent passes enough context.** The schema asks for it; the main agent decides what to write.
- **That the reviewer catches real problems, or only real problems.**
- **That splitting the work made the run better or cheaper.** Measure it (section 8).

## 8. Observe

**Trace across agents.** Give each sub-agent run a span under the main run's trace (chapter 20), recording the task it was given, its tool calls, its cost and its report. When a run goes wrong, you need to see which agent introduced the error: often a report that was confidently wrong, or a delegation that left out a crucial constraint.

**Account for cost by role.** Report each run's cost split into main agent, investigators and reviewer. `format_report` already puts each investigation's cost in its result; sum them. What to look for: investigators costing more than the context they save, or a reviewer whose cost isn't justified by what it catches.

**Measure the system against the single agent.** The question that justifies a multi-agent design is whether it beats the simpler one. Run the same eval (chapter 8) with and without sub-agents, and compare success rate, cost per task and latency together.

## 9. Break It

### Two agents editing the same file

Bypass the check (build `Investigate` directly with `edit_file` in its tools, which the field privacy prevents outside the module; do it inside) and ask the main agent to fix a bug while delegating a related cleanup. What to look for: the main agent's edit failing chapter 10's staleness check because the investigator changed the file, or, if both edits are compatible, a final diff neither agent fully planned. Without the staleness check, one agent's change silently overwrites the other's. One writer avoids all of this, and the constructor is what makes it the only option.

### Delegate without context

Remove the `context` field from `InvestigateArgs`. Give the main agent a task with a constraint it discovers early ("the bug only happens with chunked responses"), and watch what it delegates. What to look for: investigations that answer a broader question than the main agent needed, reports pointing at code paths the main agent had already ruled out, and repeated delegations to get what one well-specified delegation would have.

### Let agents spawn agents

Give the investigator its own `investigate` tool. Ask a broad question ("how does this whole service work?"). What to look for: investigators delegating to investigators, each summarizing the summaries of the one below, with cost rising quickly and detail lost at every level. Delegation depth needs a hard limit, and one is usually enough. (In Rust this also takes some doing: an `Investigate` that contains itself needs an `Arc` cycle, which is a hint from the type system about what you're building.)

### Review with the worker's reasoning

Pass the main agent's full transcript to the reviewer along with the diff. What to look for: approvals that echo the main agent's justifications. A reviewer that has read the argument for a change tends to be persuaded by it. The diff alone is a better test of whether the change stands on its own.

## 10. Improve It

**Write delegation tasks like prompts.** The task a main agent writes for a sub-agent is a prompt (chapter 3): audience, goal, constraints with reasons, expected output. You can shape it with the tool's description and schema, and evaluate it like any other prompt.

**Return evidence, not conclusions.** Reports that cite `file:line` let the main agent verify a claim with a tiny read. Reports that only state conclusions must be trusted.

**Use cheaper models where measurement says you can.** Try the investigator on Claude Haiku 5.5 and Claude Sonnet 5.5 against the same eval. If the cheaper model's reports are as useful, use it; if not, the savings aren't real (chapter 19 measures cost per completed task, not per call). Note that `pricing::price` only knows Opus and Sonnet so far: a Haiku investigator's cost would be recorded as zero until you add it, which is chapter 2's reason for returning `Option`.

**Keep sub-agent tasks idempotent.** An investigation can be retried freely because it changes nothing. Keep it that way: any sub-agent that needs to change something is a sign the task split is wrong.

**Prefer a single agent until you have a reason.** Every sub-agent adds a hand-off where information is lost. Start with one agent, measure where its context and attention break down, and split there.

## 11. Exercises

1. Refactor chapter 9's `run_agent` to take an `AgentConfig`, so the main agent and the sub-agents share one configuration type. What hard-coded values did you have to move?
2. Run the investigator on Claude Sonnet 5.5 and Claude Haiku 5.5 for ten questions with known answers (use chapter 7's labelled questions). Compare answer accuracy, citation accuracy and cost. Add Haiku to `pricing::price` first.
3. Add a depth counter so sub-agents may delegate at most one level deeper, and test that a third level is refused. When, if ever, is depth two worth it?
4. Write an eval comparing `tern fix` with and without the reviewer on bugs where the obvious fix special-cases a test. How often does the reviewer catch it, and how often does it raise concerns on good fixes?
5. Turn the reviewer into a `run_reporting_agent::<Review>` with read-only tools, so it can read the code around the diff. Does it catch more? What does it cost?
6. Design a three-hypothesis investigation: the main agent proposes three possible causes for a failure and delegates each to an investigator in parallel, then reads the three reports. Compare the latency and cost with investigating them one after another in the main agent.
7. Make "read-only" a type rather than a runtime check: give `Tool` an associated marker (or split it into `ReadTool` and `WriteTool` traits) so that `Investigate::new` only *accepts* read-only tools, and passing `EditFile` is a compile error. What does that cost the rest of the harness, which currently keeps all tools in one list?

## 12. Checkpoint

You should now be able to answer these:

- What is a sub-agent, from the main agent's point of view and from the harness's?
- What does context isolation buy, and what does it cost, in both directions?
- From section 2's arithmetic, why is the case for sub-agents mostly about attention and room rather than money?
- How does `run_reporting_agent` use its type parameter, and why does a rejected report cost money?
- How does `tern` make sure only one agent can change files, and limit delegation to one level?
- Why does the reviewer see the diff but not the main agent's reasoning?
- When should you not split work across agents?

This completes Part III. [Chapter 15](15-sandboxing-and-permissions.md) begins Part IV: containing an agent that runs code, so that what it can do is limited by the system, not by its good behaviour.
