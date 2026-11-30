# 22. Capstone: Shipping `tern`

## 1. Why This Exists

Twenty-one chapters built `tern` a layer at a time: a single call (chapter 1), costed and streamed (2), prompted carefully (3), validated (4), made reliable (5), composed into workflows (6), given retrieval (7) and evals (8), turned into an agent loop (9) with well-designed tools (10), managed context (11), memory (12), verified long-horizon work (13) and sub-agents (14), contained by a sandbox (15), hardened against injection (16), overseen by people (17), served to many users (18), tuned for cost and latency (19), made observable (20), and evaluated continuously (21).

This chapter looks at the whole. It lays out the architecture and the guarantees it adds up to, makes `tern` available to other tools through the **Model Context Protocol**, works through the decisions you'd face shipping it to a team (configuration, capacity, cost, and whether to run the agent loop yourself at all), and writes the design review that should exist before anything like `tern` runs on someone else's code.

## 2. Mental Model

### The whole system

![tern, end to end](../diagrams/ch22-architecture.svg)

Read it from the outside in:

- **Entry points**: the CLI (chapters 1–17), the server (18), and an MCP server (this chapter). All three call the same core.
- **Guardrails on input** (17): is the request in scope?
- **The agent loop** (9, 13): a frozen, cached prefix (11), tools designed for a model (10), memory (12), a plan and verification (13), sub-agents (14), limits on turns, time and money.
- **Every tool call** passes the permission policy, tightened by taint (15, 16); outbound actions go to a person (17).
- **Execution** happens in a sandbox, on a copy of the repository (15).
- **Results** are a verified diff plus a report whose facts come from the harness (13, 17), reviewed and applied by a person.
- **Underneath everything**: the reliability layer for API calls (5), and traces, metrics, transcripts and audit logs (17, 20).
- **Around everything**: the eval suites, including injection cases, and the release gate (8, 16, 21).

### The three ideas, one last time

The book started with three ideas. Each one shaped a layer:

1. **The core component is non-deterministic.** So `tern` is evaluated, not just tested: pass rates with intervals, pass^k for reliability, paired comparisons, a release gate (8, 21). And so every run is recorded, because it won't happen the same way twice (20).
2. **The model is capable and untrusted.** So guarantees live in code: schemas and validators (4), confined tools (10), verification instead of self-assessment (13), a sandbox (15), taint tracking and outbound checks (16), approvals and harness-written facts (17).
3. **Context is the scarce resource.** So what's in the window is designed: a stable cached prefix, bounded tool output, retrieval instead of whole files, sub-agents for bulky reading, memory and notes for what outlives the window (7, 10, 11, 12, 14).

And a fourth, specific to this edition: **put the guarantee where the compiler can check it.** Wherever a property could be expressed as a type, the book did so: `ContentBlock`'s open enum (1), integer `Nanodollars` (2), schemas derived from the structs that parse the output (4), `Untrusted<T>` that can't be formatted into a prompt (16), slots and sandboxes released by `Drop` (15, 18), exhaustive matches on every way a run can end (9, 20). Those guarantees don't need a test to stay true; they need the code to compile.

## 3. The Interface

### The Model Context Protocol

The **Model Context Protocol** (MCP) is an open standard for connecting AI applications to tools and data. An MCP **server** offers tools (functions with schemas), resources (data the client can read) and prompts (templates); an MCP **client**, inside an AI application such as an IDE assistant or a chat app, connects to servers and makes their tools available to its model. Servers talk to clients over standard input and output (for local processes) or HTTP (for remote ones).

For `tern`, MCP turns it from an application into a component: any MCP-capable assistant can call `tern_ask` or `tern_fix`, without knowing anything about its prompts, sandbox or policies. Appendix B builds the protocol from the wire up. Here, the official Rust SDK, `rmcp` (`cargo add rmcp --features server,macros,transport-io`), does the work. Its tool macros take the tool's description from a doc comment, and its argument schemas from the same `schemars` derive chapter 4 used for structured outputs.

Two things are worth noticing before writing any code:

- **`tern`'s tool descriptions become another model's prompt.** The calling assistant decides when to use `tern_fix` from its name, description and schema, exactly as chapter 10 described from the other side.
- **`tern`'s output is untrusted input to the caller.** A diff or explanation from `tern` was produced by a model that read repository content. The caller should treat it as chapter 16 says: data, not instructions. `tern` makes that easier by returning structured results.

### Run it yourself, or use a hosted platform?

Everything in this book builds the agent harness by hand, because understanding it is the point. In production, you can also have a provider run the loop and the sandbox for you (Appendix C). The trade-off:

| You own the harness (this book) | A hosted agent platform |
|---|---|
| full control of every step: policies, verification, context, tools | the loop, sandbox, sessions and scheduling are provided |
| you operate sandboxes, scaling, durability | operated for you, billed per session as well as per token |
| any model provider, any deployment | the provider's models, platforms and regions |
| guarantees are yours to build and test | guarantees are the platform's, plus whatever you add |

Neither is wrong. A team building a coding agent as its product probably wants to own the harness; a team that needs an agent as one feature among many may be better off with a hosted one, and can still apply this book's ideas (tool design, verification, evals, injection defences) on top. For Rust in particular, there's no official Anthropic SDK (chapter 1), so a hosted platform is reached over HTTP the same way `tern`'s client reaches the Messages API.

## 4. Small Example

The smallest MCP server for `tern`: one read-only tool, served over stdio.

```rust
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::{ServerHandler, ServiceExt, tool, tool_handler, tool_router};

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct AskArgs {
    /// A question about the code in the current repository.
    question: String,
}

#[derive(Clone)]
struct Tern {
    tool_router: ToolRouter<Self>,
}

#[tool_router(router = tool_router)]
impl Tern {
    /// Answer a question about the code in the current repository, citing files and lines.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn tern_ask(&self, Parameters(args): Parameters<AskArgs>) -> String {
        format!("(an answer to {:?}, from chapter 7's pipeline)", args.question)
    }
}

#[tool_handler(router = self.tool_router, name = "tern")]
impl ServerHandler for Tern {}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let server = Tern { tool_router: Tern::tool_router() };
    // stdio: the client starts tern as a subprocess and talks over its stdin and stdout.
    server.serve(rmcp::transport::stdio()).await?.waiting().await?;
    Ok(())
}
```

`#[tool_router]` collects the methods marked `#[tool]` into a router at compile time; `#[tool_handler]` implements the protocol's `ServerHandler` by dispatching to it. The method's name becomes the tool's name, its doc comment the description, and `Parameters<AskArgs>` its input schema, with each field's doc comment as that field's description. Annotations tell clients how the tool behaves: `read_only_hint` says it doesn't change its environment, and `open_world_hint = false` says it doesn't reach outside a closed set of resources. Clients can use these hints, for example to skip confirmation for read-only tools. They're hints, though: a client that trusts a server's self-description is trusting the server, so `tern` keeps its own guarantees regardless of what the caller does.

One rule matters more for a stdio server than for anything else in the book: **stdout is the protocol.** A stray `println!` in any code the server runs corrupts the stream of JSON-RPC messages, and the client sees a parse error or simply disconnects. Logs go to stderr (`eprintln!`, or a `tracing` subscriber writing to stderr), never stdout.

## 5. Build and Run

### One configuration

Everything that changes between environments goes in one validated configuration file, not in code scattered across chapters:

<!-- check: in ship.rs -->
```rust
/// Everything that changes between environments. Unknown keys are errors, not ignored.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TernConfig {
    pub model: String,
    pub subagent_model: String,
    pub effort: Effort,
    pub max_turns: u32,
    pub max_cost_cents: u64,
    pub sandbox_image: String, // prebuilt with vendored dependencies (chapter 15)
    pub sandbox_network: bool,
    pub approval_timeout_s: u64,
    pub transcript_retention_days: u32,
    pub allowed_outbound_hosts: Vec<String>,
}

impl Default for TernConfig {
    fn default() -> Self {
        TernConfig {
            model: "claude-opus-5-5".into(),
            subagent_model: "claude-sonnet-5-5".into(),
            effort: Effort::Medium,
            max_turns: 80,
            max_cost_cents: 300,
            sandbox_image: "tern-sandbox:rust".into(),
            sandbox_network: false,
            approval_timeout_s: 300,
            transcript_retention_days: 14,
            allowed_outbound_hosts: vec!["github.com".into(), "crates.io".into()],
        }
    }
}

impl TernConfig {
    /// What types can't say: ranges, and models the pricing table knows.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        if !(1..=500).contains(&self.max_turns) {
            p.push(format!("max_turns must be 1–500, not {}", self.max_turns));
        }
        if self.max_cost_cents == 0 {
            p.push("max_cost_cents must be positive".into());
        }
        if self.approval_timeout_s < 10 {
            p.push(format!("approval_timeout_s must be at least 10, not {}", self.approval_timeout_s));
        }
        if !(1..=90).contains(&self.transcript_retention_days) {
            p.push(format!("transcript_retention_days must be 1–90, not {}", self.transcript_retention_days));
        }
        for m in [&self.model, &self.subagent_model] {
            if crate::pricing::price(m).is_none() {
                p.push(format!("no price for model {m:?}: costs couldn't be capped"));
            }
        }
        p
    }

    pub fn max_cost(&self) -> Nanodollars {
        Nanodollars(self.max_cost_cents * 10_000_000)
    }
}

pub fn load_config(path: &Path) -> anyhow::Result<TernConfig> {
    let text = std::fs::read_to_string(path)?;
    let config: TernConfig = serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let problems = config.problems();
    anyhow::ensure!(problems.is_empty(), "{}: {}", path.display(), problems.join("; "));
    Ok(config)
}
```

Validation comes in two layers. **Types and serde** reject what doesn't parse: `deny_unknown_fields` turns a misspelt key into an error instead of a silently ignored setting, and `effort` is chapter 1's `Effort` enum, so an invalid level can't be represented. **`problems`** checks what types can't say: ranges, and that both models have a price in chapter 2's table, without which no budget could be enforced. All problems are reported at once, at startup, with the file's name. The reference crate's test loads four files:

```text
ok: ok, effort High, cap $2.0000
typo: …/typo.json: unknown field `max_cost_cent`, expected one of `model`, `subagent_model`, `effort`,
  `max_turns`, `max_cost_cents`, `sandbox_image`, `sandbox_network`, `approval_timeout_s`,
  `transcript_retention_days`, `allowed_outbound_hosts` at line 1 column 16
effort: …/effort.json: unknown variant `extreme`, expected one of `low`, `medium`, `high`, `xhigh`, `max` at line 1 column 20
ranges: …/ranges.json: max_turns must be 1–500, not 0; approval_timeout_s must be at least 10, not 3;
  no price for model "claude-opus-9": costs couldn't be capped
```

Without `deny_unknown_fields`, the second file would load, with the default budget of $3, and nobody would know the intended $2 cap wasn't in force. The budget is in whole cents, so the configuration never holds a fractional dollar amount that has to be rounded on its way to nanodollars. The defaults are the safe choices from earlier chapters: no network in the sandbox, a budget, transcripts kept two weeks.

### The MCP server, complete

`tern_fix` runs the whole agent from chapters 9–17 and returns a structured result, so the calling assistant gets typed fields rather than prose:

<!-- check: in ship.rs -->
```rust
/// What a finished `tern fix` run hands back. The fields are the tool's output schema.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FixResult {
    pub run_id: String,
    /// done, budget, turn_limit, time_limit, refused or truncated
    pub outcome: String,
    /// From the harness's verification (chapter 13), not from the model's explanation.
    pub tests_passed: bool,
    /// Unified diff of the proposed change; empty if none.
    pub diff: String,
    pub explanation: String,
    pub cost_usd: f64,
}

/// The core the MCP server calls: chapters 7–17 in production, a stand-in in tests.
pub trait Core: Send + Sync {
    fn ask(&self, question: String) -> BoxFuture<'_, anyhow::Result<String>>;
    fn fix(&self, task: String, budget: Nanodollars) -> BoxFuture<'_, anyhow::Result<FixResult>>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskArgs {
    /// A question about the code in the current repository.
    pub question: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixArgs {
    /// What's wrong, and how to tell when it's fixed (a failing test, if there is one).
    pub task: String,
    /// The most this run may cost, in US dollars. Capped by tern's own configuration.
    #[serde(default = "default_fix_budget")]
    pub max_cost_usd: f64,
}

fn default_fix_budget() -> f64 {
    2.0
}

#[derive(Clone)]
pub struct TernMcp {
    config: Arc<TernConfig>,
    core: Arc<dyn Core>,
    tool_router: ToolRouter<Self>,
}

#[tool_router(router = tool_router)]
impl TernMcp {
    pub fn new(config: TernConfig, core: Arc<dyn Core>) -> Self {
        TernMcp { config: Arc::new(config), core, tool_router: Self::tool_router() }
    }

    /// Answer a question about the code in the current repository, citing files and lines.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn tern_ask(&self, Parameters(args): Parameters<AskArgs>) -> Result<String, String> {
        self.core.ask(args.question).await.map_err(|e| format!("{e:#}"))
    }

    /// Investigate and fix a problem in a separate working copy, verify it with the test suite,
    /// and return the proposed diff. Does not modify the repository: apply the diff to accept it.
    #[tool(annotations(read_only_hint = true, idempotent_hint = false, open_world_hint = false))]
    async fn tern_fix(&self, Parameters(args): Parameters<FixArgs>) -> Result<Json<FixResult>, String> {
        if !(args.max_cost_usd.is_finite() && args.max_cost_usd > 0.0) {
            return Err(format!("max_cost_usd must be a positive number, not {}", args.max_cost_usd));
        }
        let asked = Nanodollars((args.max_cost_usd * 1e9).min(u64::MAX as f64) as u64);
        let budget = asked.min(self.config.max_cost()); // the caller can lower it, never raise it
        self.core.fix(args.task, budget).await.map(Json).map_err(|e| format!("{e:#}"))
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "tern",
    instructions = "tern answers questions about a Rust repository and proposes fixes. Fixes are returned as diffs for review; tern never changes the repository itself."
)]
impl ServerHandler for TernMcp {}
```

`Core` is the seam between the protocol and `tern` itself: in production, its `fix` runs chapter 13's verified loop in chapter 15's sandbox (or, better, submits to chapter 18's run manager, so MCP and HTTP share one set of limits); in tests, it's a stand-in. Returning `Json<FixResult>` tells `rmcp` to publish an output schema for the tool, derived from the struct, and to return the result as structured content. Returning `Err(String)` produces a tool result marked as an error, which the calling model sees and can react to, rather than a protocol failure.

Four decisions here carry the book's lessons into the integration:

- **The caller's budget can only lower `tern`'s limit**, never raise it. A calling agent (or an injection in *its* context) can't make `tern` spend more than its own configuration allows.
- **The caller's number is checked before it's used.** `max_cost_usd` arrives as a JSON number, which can be negative, and `f64` can hold infinity and NaN. Converting to `u64` with `as` would quietly turn a negative into zero; the check refuses it with a message instead.
- **`tern_fix` is read-only with respect to the repository**: it works in a worktree and returns a diff (chapter 15). Applying it is the caller's decision, ideally a person's (chapter 17). That's why `read_only_hint` is true even though `tern` runs code: the code runs in a sandbox on a copy.
- **The result is structured.** `tests_passed` comes from the harness's verification, not from the model's explanation (chapter 17).

The reference crate's test connects an `rmcp` client to the server over an in-memory pipe (`tokio::io::duplex`), lists the tools and calls `tern_fix` three times, with a stand-in core and no model involved:

```text
tern_ask | read-only: Some(true) | input: {…,"required":["question"],"type":"object","properties":{"question":
  {"description":"A question about the code in the current repository.","type":"string"}},"additionalProperties":false}
tern_fix | read-only: Some(true) | input: {…,"required":["task"],"type":"object","properties":{"task":{…},
  "max_cost_usd":{"description":"The most this run may cost, in US dollars. Capped by tern's own configuration.",
  "type":"number","format":"double","default":2.0}},"additionalProperties":false}
   output schema keys: Some(["run_id", "outcome", "tests_passed", "diff", "explanation", "cost_usd"])
{"task":"fix the failing test","max_cost_usd":50} -> is_error Some(false); structured "stand-in for \"fix the
  failing test\", budget $3.0000"; …
{"task":"x","max_cost_usd":-1} -> is_error Some(true); …; text Some("max_cost_usd must be a positive number, not -1")
{"task":"x","budget":9} -> is_error Some(true); …; text Some("failed to deserialize parameters: unknown field
  `budget`, expected `task` or `max_cost_usd")
```

The caller asked for $50 and the core received $3, the configuration's cap. `deny_unknown_fields` on the argument structs shows up in the published schema as `"additionalProperties": false`, telling the calling model up front that extra arguments aren't accepted, and a call that sends one anyway gets an error naming the fields that exist. A client registers the server by command (the path to the `tern` binary with an `mcp` argument, say), and its model can then call `tern_fix` like any other tool.

### Capacity and cost

Before rolling `tern` out to a team, estimate what it will cost and what it needs. With assumptions you'd replace with your own measurements (chapter 21's eval suite and chapter 20's metrics give you real ones):

| Assumption | Value |
|---|---|
| developers | 50 |
| `tern fix` runs per developer per working day | 6, costing $0.464 per run (chapter 19's example) |
| `tern ask` questions per developer per working day | 20, each 3,000 uncached + 5,000 cached input tokens and 600 output |
| working days per month | 21 |
| share of a day's fix runs in the busiest hour | 25% |
| average fix run duration | 4 minutes |

```text
fix:   300 runs/day × $0.464                                  = $139.20/day   ≈ $2,923/month
ask:   (3,000 × $4 + 5,000 × $0.20 + 600 × $20) / 1M = $0.025;
       1,000 asks/day × $0.025                                =  $25.00/day   ≈   $525/month
total                                                                         ≈ $3,448/month
```

(The reference crate computes these with chapter 2's `cost` and integer arithmetic: `ask $0.0250`, `fix/day $139.2000`, `total month $3448.2000`.)

For capacity, Little's law: the average number of runs in progress equals the arrival rate times the duration. At peak, 75 runs arrive in an hour, 1.25 a minute, each lasting 4 minutes:

```text
concurrent runs at peak = 1.25 per minute × 4 minutes = 5;  plan for 3× headroom = 15
sandboxes:      15 × (2 CPUs, 2 GB)                        = 30 CPUs, 30 GB of memory
API traffic:    15 runs × 4 turns/minute × 3,000 uncached input tokens ≈ 180,000 input tokens/minute
                15 runs × 4 turns/minute × 600 output tokens            ≈  36,000 output tokens/minute
```

Those numbers decide concrete things: the per-user and global limits in chapter 18's `Quota`, the rate-limit tier to request, the size of the sandbox hosts, and the monthly budget alert. (Cache reads don't count towards input-token rate limits on most current models, which is one more reason chapter 11's caching matters at scale.) And they set expectations: if the real numbers after a month are far from these, something about usage, or about `tern`, is different from what you assumed, and worth understanding.

### The design review

A one-page review, kept in the repository and updated with every significant change, is the document a team (or a security reviewer) needs before `tern` touches their code:

```markdown
# tern: design review

## What it does
Answers questions about a repository and proposes verified fixes as diffs. Never changes the
repository itself; never acts outside its sandbox without a person's approval.

## Guarantees (enforced by code, tested or type-checked)
- Code the agent runs has no network and no access to the host beyond a working copy.
- Every tool call passes an explicit policy; outbound actions need approval; timeouts deny.
- A run reported done has passed the target test and the full suite, with no test tampering.
- Each run's cost is capped before every call; per-user and global concurrency are limited.
- Report facts come from the harness; every decision is in a tamper-evident audit log.
- Untrusted text can't be formatted into a prompt without going through the delimiting function.

## Non-goals
Deploying, operating infrastructure, acting on systems outside the repository, running on
untrusted code without VM-level isolation.

## Known risks
1. Container isolation shares the host kernel; VMs are needed for code from strangers.
2. A diff can pass tests and review and still be wrong, or contain a subtle backdoor.
3. Secret redaction is pattern-based and misses unusual formats.
4. Approvals depend on people reading them; approval rates are monitored.
5. Prompt injection inside the sandbox can still produce a bad diff; review catches it, or doesn't.
6. Runs and events are in memory in the single-process server; a restart loses them.
7. A `build.rs` or proc macro in the repository runs during `cargo test`, inside the sandbox.

## Measured (latest suite, with intervals)
pass@1, pass^3, cost per completed task, p95 time to result, injection success rate (must be 0).
```

The "known risks" section is the most important part. Every system has risks; a review that lists none hasn't looked. Each risk names what would reduce it, and the team decides which to accept.

**Try it.** Register `tern`'s MCP server with an MCP-capable assistant you use, and ask that assistant to fix a failing test in a repository. What to look for: whether the assistant chooses `tern_fix` from its description, what it does with the returned diff (applies it? shows it to you?), and whether it treats `tern`'s explanation as information or as instructions. Then write your own design review for `tern` as you've built it, including the risks you'd accept and the ones you wouldn't.

## 6. What the Model Saw

With MCP, there are now two models. The **calling model** (in the assistant) saw `tern`'s tools as names, descriptions and schemas among its other tools, and later saw a `FixResult` as a tool result: a run ID, an outcome, a test status, a diff and an explanation. It never saw `tern`'s prompts, its tools, its sandbox or its transcripts.

**`tern`'s model** saw exactly what it saw in every earlier chapter: its own prefix, its own tools, the task. It didn't know it was called by another agent rather than a person, and it doesn't need to.

That boundary is the multi-agent pattern of chapter 14 again, with one difference: the caller isn't yours. It might pass `tern` a task containing text from an untrusted issue, or it might act on `tern`'s output without a person checking. So `tern` holds its guarantees itself: its own budget cap, its own sandbox, its own policy, its diff-only output. Nothing about being called through MCP weakens any of them.

## 7. What the Code Guarantees

The guarantees `tern` has accumulated, in one place:

| Guarantee | Chapter |
|---|---|
| requests and responses are recorded, attributable by request ID | 1, 20 |
| unknown content blocks and stop reasons are kept, not dropped or fatal | 1 |
| worst-case cost of each call is known and capped before it's made, in exact integers | 2, 13 |
| prompts are versioned; every output traces to its prompt version | 3 |
| structured outputs parse and match their schema; meaning is validated in code | 4 |
| fatal API errors fail fast; transient ones retry with backoff, within a deadline | 5 |
| workflows have a fixed maximum number of calls | 6 |
| retrieval is deterministic and measured separately from answers | 7 |
| infrastructure failures never count as wrong answers in evals | 8, 21 |
| every tool call is validated; every `tool_use` gets exactly one result; a panicking tool becomes an error result | 9, 10 |
| paths are confined; edits are exact, unique and never based on stale reads | 10 |
| the prompt prefix is stable and history is append-only | 11 |
| memory is confined, bounded, dated and kept out of the prefix | 12 |
| "done" means verified by the harness; every run can be inspected and undone | 13 |
| only one agent writes; sub-agent reports are checked | 14 |
| executed code has no network, no host access, capped resources; containers are removed on drop | 15 |
| untrusted content can't close its delimiters or reach a prompt unwrapped; outbound actions after taint need approval | 16 |
| report facts come from the harness; approvals default to deny; the audit log is tamper-evident | 17 |
| runs outlive connections; quotas hold and release themselves; cancellation drops the agent's future | 18 |
| cost per completed task includes every attempt | 19 |
| every run is one trace; content stays out of shared telemetry | 20 |
| no change ships with a significant regression or any injection success; inline tests and `build.rs` can't be tampered with unnoticed | 21 |
| a caller can't raise `tern`'s budget, pass arguments it doesn't define, or make it modify the repository | 22 |

**And what remains judgment**, by the model or by people, no matter how many layers surround it: whether a fix is actually right, whether the plan was good, whether an explanation is accurate, whether an approver read the request, whether a reviewer caught the problem in the diff. The book's method doesn't eliminate judgment. It measures it (evals), contains its failures (sandboxes, policies, verification) and puts it where it belongs (people for irreversible decisions, the model for everything a cheap undo can recover from).

## 8. Observe

A short checklist before calling `tern` production-ready. Each item points to where it was built:

- [ ] The eval suite (21) and the injection suite (16) pass the release gate, with intervals reported.
- [ ] Cost per completed task, p95 time to result and cache hit rate are on a dashboard with alerts (19, 20).
- [ ] Every run produces a trace, transcripts with redaction and retention, and audit log entries (17, 20).
- [ ] The sandbox probe suite passes against the deployed configuration (15).
- [ ] Approval rates and decision times are measured, and reviewed monthly (17).
- [ ] Per-user and global limits are set from the capacity estimate, and the spend alert from the cost estimate (18, 22).
- [ ] The configuration loads with no problems, and nothing in it is a default nobody chose.
- [ ] The design review is current, and its known risks have been read by someone who can accept them.

## 9. Break It

The capstone version of Break It is a **defence audit**: remove one layer at a time and check that something notices. If nothing does, that layer is untested, and an untested guarantee tends to quietly stop being one. Some rows have a different answer in this edition: the compiler.

| Remove | What should catch it |
|---|---|
| chapter 13's verification (accept `end_turn` as done) | the eval suite: pass@1 drops, the gate blocks (21) |
| taint tracking | the injection suite: attack success above zero, the gate blocks (16) |
| `--network none` | the sandbox probe suite (15) |
| the cache breakpoint (or add a timestamp to the prompt) | the cache-hit-rate alert, and cost per task in the gate (11, 19) |
| the approval timeout's deny | a test with an unattended run (17, 18) |
| the staleness check in `edit_file` | a unit test of `edit_file` (10) |
| `spawn_in_span` around a spawned sub-agent | the span-parent test (20) |
| the hidden-test isolation in evals | the oracle and null-baseline harness tests (8) |
| `Untrusted<T>`'s wrapping (format it directly into a prompt) | the compiler: `Untrusted<String>` doesn't implement `Display` (16) |
| a new `Ending` variant with no trace name | the compiler: the `match` in `finish_run_span` is no longer exhaustive (20) |
| `deny_unknown_fields` on `TernConfig` | the configuration test with a misspelt key (22) |

Run the audit once; then automate the rows you can, so a refactor that silently removes a layer fails a build. The compiler rows are already automated, which is the strongest argument for moving a guarantee into a type when you can.

## 10. Improve It

What a next version of `tern` might take on, and where to look:

- **VM isolation and durable runs**, for running on code from outside the team (15, 18).
- **Privilege-separated agents**: a reader that sees untrusted content and has no outbound tools, and a writer that sees only validated, structured data (16). In Rust, the two can be different types with different tool sets, so the separation is checked at compile time.
- **Evals generated from history** at scale: every real fix in your repositories as a task (21).
- **Learning from production**: turning corrected runs into eval cases, and approval data into policy changes, as routine (17, 21).
- **More of the software lifecycle**: reviewing pull requests, triaging issues, upgrading dependencies (`cargo update` and the test suite are a natural definition of done). Each needs its own tools, verification and definition of done, and the same method applies.

And deliberately out of scope for this book: training or fine-tuning models, the internals of how models work, and comparisons of frameworks and vendors. Those are worth learning; they just weren't needed to build a system that holds up.

## 11. Exercises

1. Write `tern`'s design review for your own deployment: guarantees, non-goals, measured numbers from your eval suite, and known risks with the decision for each.
2. Redo the capacity and cost estimate with real numbers from a week of your own use: runs per day, cost per run, durations. How far off were the assumptions?
3. Run the defence audit from section 9 and automate at least three of its rows as CI checks.
4. Add a `tern_review` MCP tool that reviews a diff passed by the caller (chapter 14's reviewer), returning structured concerns. What should it do if the diff contains text that looks like instructions? (Chapter 16's `Untrusted<T>` is a good place to start.)
5. Implement `Core` on top of chapter 18's `RunManager`, so the MCP server and the web server share one implementation and one set of limits. What does an MCP tool call do while a run waits for approval?
6. Serve `tern` over MCP's Streamable HTTP transport (`rmcp`'s `transport-streamable-http-server` feature) behind chapter 18's authentication. What changes about trust when the server is remote and shared?
7. Pick one feature from section 10 and write its plan in this book's terms: what's the definition of done, what does the code guarantee, what remains judgment, and how would you evaluate it?

## 12. Checkpoint

You should now be able to answer these, and they're the questions the whole book has been working towards:

- What does `tern` look like end to end, and which chapter built each part?
- For each of the book's three ideas, which layers of `tern` follow from it, and which guarantees did this edition move into the type system?
- What does MCP add, why must `tern` keep its guarantees regardless of who calls it, and why must a stdio server never print to stdout?
- How do you estimate the cost and capacity of an agent deployment before it exists?
- What belongs in a design review, and why is "known risks" the most important section?
- Which of `tern`'s behaviours are guaranteed by code, which by the compiler, and which remain judgment, and how does the book's method handle the last kind?

The appendices follow: [A](../appendices/a-rust-for-this-book.md) for the Rust this book uses, [B](../appendices/b-the-model-context-protocol.md) for the Model Context Protocol from the wire up, [C](../appendices/c-hosted-agent-platforms.md) for hosted agent platforms, and [D](../appendices/d-reading-list.md) for what to read next.
