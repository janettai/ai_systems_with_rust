# 11. Context Engineering

## 1. Why This Exists

Chapter 9 noted that an agent re-sends its whole history on every turn, and chapter 10 bounded each tool's output. This chapter deals with what's left: over a long run, the context window fills with old tool results, files read twenty turns ago, and reasoning about problems already solved. That has three costs, and they compound:

- **Money.** Every token in the window is paid for again on every turn.
- **Time.** Longer inputs mean a longer prefill before the first token.
- **Attention.** Models find details less reliably in a long, cluttered context than in a short, focused one. Context isn't free storage; it's working memory, and clutter degrades work.

**Context engineering** is deciding, deliberately, what's in the window on each turn: what stays, what goes, what gets summarized, what gets loaded only when needed, and in what order, so that the parts that never change are cached and cheap. It's the AI-systems equivalent of memory management, and for long-running agents it's the single biggest lever on cost and quality. `tern` gets a context strategy: a frozen, cached prefix, automatic clearing of stale tool results, and summarization when a run gets very long. In Rust, two of this chapter's usual cache-breakers turn out to be one standard-library default and one convenient constructor.

## 2. Mental Model

### The context is a stack of layers, ordered by stability

![Order the context by how often each part changes](../diagrams/ch11-layers.svg)

The API renders every request in a fixed order: **tools, then system, then messages**, whatever order the fields appear in the JSON. Within that, think of the context as layers ordered by how often they change:

1. **Static**: tool definitions and the system prompt. Identical for every request, every session.
2. **Per session**: the task, and anything fixed for this run (a repository summary, the user's settings).
3. **Growing**: the turns: assistant responses and tool results, appended one after another.
4. **Per request**: anything that changes every call. Ideally nothing, or only the very last message.

That order matters because of the prompt cache.

### Prompt caching is a prefix match

The provider can cache the processed form of a request's prefix and reuse it for later requests that start with exactly the same bytes. A cached prefix is billed at a fraction of the input price (for Opus 5.5, $0.20 per million tokens instead of $4.00) and skips most of the prefill work, so it's faster too. Writing a prefix to the cache costs a little more than normal input (1.25× for entries that live five minutes, 2× for an hour).

The rule that everything follows from: **any change anywhere in the prefix invalidates the cache for everything after it.** A timestamp in the system prompt, a tool list in a different order, a reworded instruction: each one makes everything after it a cache miss, on every request. So stable content must physically come first, and volatile content last.

For an agent loop, the arithmetic is dramatic. Take a 30-turn run with 6,000 tokens of tools and system prompt (plus a 200-token task), where each turn adds about 600 tokens of output and 2,500 tokens of tool results. Over the run, the model reads **1,534,500 input tokens**, and the last turn alone is 96,100. At Opus 5.5 prices:

```text
without caching:  1,534,500 input × $4.00/M            = $6.14
                  + 18,000 output × $20/M              = $0.36     total $6.50

with caching:     1,438,400 read from cache × $0.20/M  = $0.29
                  + 96,100 written to cache × $5.00/M  = $0.48
                  + 18,000 output × $20/M              = $0.36     total $1.13
```

(A unit test in the reference crate builds both `Usage` totals turn by turn and prices them with chapter 2's `cost`: `$6.4980` and `$1.1282`.)

![Per-turn input in a 30-turn run: nearly all of it read from cache](../diagrams/ch11-cache.svg)

Each turn reads everything up to the previous request from the cache and writes only what was appended since. Caching cut this run's cost by more than 80%, without changing a single token the model saw.

### Append-only

The cache rewards a conversation that only grows at the end. Current models add a second reason. Their thinking blocks are tied to the conversation that produced them: the API checks that the system prompt, the tools and every earlier message are unchanged when an old thinking block is sent back. Edit the middle of the history (delete an old tool result, rewrite the system prompt mid-run, insert a reminder and later remove it) and, depending on the account and settings, the old reasoning is dropped or the request is rejected.

So the default discipline is **append-only**: never edit what's already been sent. When something must change, use the mechanisms built for it:

| You want to | Instead of editing history | Use |
|---|---|---|
| change instructions mid-run | rewriting `system` | a mid-conversation `role: "system"` message (chapter 3) |
| drop stale tool results | deleting them client-side | server-side **context editing** |
| shrink a very long history | rewriting it yourself | server-side **compaction** |
| add tools mid-run | changing `tools` | **tool search**, which appends definitions (section 3) |

In Rust, append-only is also a property you can make structural: if the code that owns the message list only ever calls `push`, no edit can happen by accident. `tern`'s loop has kept that shape since chapter 9.

### Six strategies, from cheapest to most drastic

1. **Keep it out.** Bounded tool outputs (chapter 10), focused retrieval (chapter 7). The cheapest token is one that never enters the window.
2. **Load on demand.** Don't put every tool definition or every instruction in the prompt up front. Let the model find them when needed (tool search, skills).
3. **Clear what's stale.** A test run from 20 turns ago, a file the agent has since edited: replace old tool results with a short placeholder.
4. **Summarize.** When the history gets too long, replace older turns with a summary.
5. **Externalize.** Write state to files the agent can re-read: notes, a plan, a todo list (chapters 12 and 13).
6. **Isolate.** Give a sub-task to a sub-agent with its own fresh context, and keep only its result (chapter 14).

## 3. The Interface

### Prompt caching

Two ways to mark what to cache. **Automatic caching**: a top-level `cache_control` puts a cache breakpoint on the last cacheable block, and moves it forward as the conversation grows. **Explicit breakpoints**: a `cache_control` on a specific block caches the prefix up to and including that block. Up to four breakpoints per request.

The robust combination for an agent loop: an explicit breakpoint at the end of the static prefix (the system prompt, which also covers the tools rendered before it), plus automatic caching for the growing tail. In JSON:

```json
{
  "system": [{"type": "text", "text": "You are tern…", "cache_control": {"type": "ephemeral"}}],
  "cache_control": {"type": "ephemeral"},
  "tools": [ … ],
  "messages": [ … ]
}
```

`"ttl": "1h"` inside a `cache_control` keeps the entry for an hour instead of five minutes, at twice the write price. A cache entry's timer restarts every time it's read, so a loop whose turns are under five minutes apart keeps the default cache warm on its own. Prefixes shorter than a model-dependent minimum aren't cached at all (512 tokens on current Opus models), silently: no error, just zero cache tokens in `usage`.

### Context editing

The API can clear old tool results from the conversation for you, server-side, before the model sees it. It's a beta feature, enabled with the header `anthropic-beta: context-management-2025-06-27` and configured per request:

```json
"context_management": {"edits": [{
  "type": "clear_tool_uses_20250919",
  "trigger": {"type": "input_tokens", "value": 80000},
  "keep": {"type": "tool_uses", "value": 5},
  "clear_at_least": {"type": "input_tokens", "value": 20000}
}]}
```

Above 80,000 input tokens, old tool results are replaced by a short placeholder, always keeping the five most recent, so the model knows a result existed and can call the tool again if it needs it. Clearing changes the conversation's prefix from the first cleared point, so it costs cache hits; `clear_at_least` makes each clearing worth that cost by removing a large chunk at once instead of a trickle every turn. Your client-side message list stays as it was: you keep appending as usual.

### Compaction

For runs that would otherwise approach the context limit, the API can summarize the earlier part of the conversation server-side, with the header `anthropic-beta: compact-2026-01-12` and one more edit, `{"type": "compact_20260112"}`. When the input passes the trigger (150,000 tokens by default), the response includes a `compaction` block containing the summary. **Append the response's content to your history as always**, compaction block included: on the next request, the API uses that block in place of everything before it.

This is the payoff of a decision made in chapter 1. `tern`'s client has never heard of a `compaction` block, so it deserializes into `ContentBlock::Other` with its JSON intact, rides along in the assistant message, and goes back to the API byte for byte on the next turn. No new code is needed to support compaction, only to *display* it.

### Loading tools on demand

With dozens of tools, sending every definition on every turn wastes tokens and attention. **Tool search** lets you mark tools `defer_loading: true`: they're not sent up front, and the model uses a search tool to find and load the ones it needs. Loaded definitions are appended, not swapped in, so the cache survives. **Skills** apply the same idea to instructions: a short description of each skill is always in context, and the full instructions are read only when a task calls for them.

### The client, extended

All of this is new surface on `Request`. The system prompt becomes an enum, plain text or blocks that can carry breakpoints; caching, context management and beta features become fields:

<!-- check: in claude.rs -->
```rust
    /// Automatic caching: a breakpoint on the last cacheable block, moving as the conversation grows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_management: Option<ContextManagement>,
    /// Beta features, sent as the `anthropic-beta` header rather than in the body.
    #[serde(skip)]
    pub betas: Vec<String>,
}

/// The system prompt: plain text, or text blocks that can carry cache breakpoints.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum System {
    Text(String),
    Blocks(Vec<SystemBlock>),
}

impl From<&str> for System {
    fn from(text: &str) -> Self {
        System::Text(text.to_string())
    }
}

impl From<String> for System {
    fn from(text: String) -> Self {
        System::Text(text)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "text")]
pub struct SystemBlock {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<CacheControl>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(tag = "type", rename = "ephemeral")]
pub struct CacheControl {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl: Option<String>, // "1h" for an hour; absent for five minutes
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextManagement {
    pub edits: Vec<ContextEdit>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum ContextEdit {
    #[serde(rename = "clear_tool_uses_20250919")]
    ClearToolUses { trigger: Threshold, keep: Keep, clear_at_least: Threshold },
    #[serde(rename = "compact_20260112")]
    Compact,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "input_tokens")]
pub struct Threshold {
    pub value: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "tool_uses")]
pub struct Keep {
    pub value: u32,
}
```

Some notes on the serde shapes:

- **`System` is `#[serde(untagged)]`**, so `System::Text` serializes as a plain string and `System::Blocks` as a list, exactly the two forms the API accepts. The `From<&str>` and `From<String>` impls mean every `system: Some(PROMPT.into())` written since chapter 3 still compiles. Chapter 1's `Some(SYSTEM.to_string())` doesn't: `rustc` reports ``expected `System`, found `String` ``, and `.into()` fixes it.
- **Tagged structs** (`#[serde(tag = "type", rename = "ephemeral")]`) produce the API's small `{"type": "…", …}` objects without a single-variant enum for each. `CacheControl::default()` is `{"type": "ephemeral"}`.
- **`ContextEdit` renames its variants to dated type names** (`clear_tool_uses_20250919`). The Rust names say what an edit does; the wire names say which version of the behaviour you asked for. When a newer version appears, it's a new variant, and the old one keeps meaning what it meant.
- **`betas` is `#[serde(skip)]`**: beta features go in a header, not the body. `post` turns the list into one:

<!-- check: in claude.rs -->
```rust
fn beta_header(betas: &[String]) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    if !betas.is_empty() {
        let value = betas.join(",").parse().expect("beta names are valid header values");
        headers.insert("anthropic-beta", value);
    }
    headers
}
```

(`post` gained a `betas: &[String]` parameter, and `create`, `count_tokens` and `stream` pass `&request.betas`. `count_tokens` now also sends the tools, since tool definitions count towards the input.)

## 4. Small Example

Find out whether caching is working, in three turns. The `usage` of every response says how its input was billed:

```rust
fn cache_report(responses: &[Response]) {
    for (i, r) in responses.iter().enumerate() {
        let u = &r.usage;
        let (read, write) = (u.cache_read_input_tokens, u.cache_creation_input_tokens);
        let total = read + write + u.input_tokens;
        println!(
            "turn {}: {total:>7} input = {read:>7} read + {write:>6} written + {:>5} uncached",
            i + 1,
            u.input_tokens
        );
    }
}
```

A healthy agent loop looks like this (illustrative numbers):

```text
turn 1:    6350 input =       0 read +   6340 written +    10 uncached
turn 2:    9460 input =    6340 read +   3110 written +    10 uncached
turn 3:   12570 input =    9450 read +   3110 written +    10 uncached
```

From turn 2 onwards, everything up to the previous request is read from the cache, and only the newly appended turn is written. If `read` stays at zero, or `written` is close to the whole input on every turn, something is changing the prefix. Section 9 shows the usual suspects.

## 5. Build and Run

### Freeze the prefix

Everything that goes before the conversation must be byte-for-byte identical across requests and runs:

<!-- check: in context.rs -->
```rust
/// Tools and system prompt: built once per process, in a fixed order, never changed.
pub struct Prefix {
    pub tools: Vec<ToolDefinition>,
    pub system: System,
}

pub fn agent_prefix(tools: &[Box<dyn Tool>], system_prompt: &str) -> &'static Prefix {
    static PREFIX: OnceLock<Prefix> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let mut definitions: Vec<ToolDefinition> = tools.iter().map(|t| t.definition()).collect();
        definitions.sort_by(|a, b| a.name.cmp(&b.name)); // deterministic, whatever order the caller used
        let system = System::Blocks(vec![SystemBlock {
            text: system_prompt.to_string(),
            cache_control: Some(CacheControl::default()), // explicit breakpoint: end of the static prefix
        }]);
        Prefix { tools: definitions, system }
    })
}
```

Three rules, each enforced by that function:

1. **No volatile values in the prefix.** No dates, times, request IDs, user names or random values in the system prompt or tool descriptions. If the model needs today's date, put it in the task message, after the prefix.
2. **Deterministic order.** Tools sorted by name, whatever order the caller listed them in. Section 9 shows the Rust-specific way to get this wrong.
3. **Built once.** `OnceLock` builds the prefix on first use and returns the same `&'static Prefix` forever after, so every request in the process uses the same values. (It also means the first caller's tools and prompt win; a later call with different arguments gets the original. That's the right behaviour for a process-wide constant, and a reason this function's parameters should never vary.) The tool schemas inside are deterministic too: `schemars` builds them in a `serde_json::Map`, which since chapter 4 preserves insertion order.

### The context policy

`tern`'s loop now builds each request through one function that applies the whole strategy:

<!-- check: in context.rs -->
```rust
#[derive(Debug, Clone)]
pub struct ContextPolicy {
    pub clear_trigger: u64, // input tokens at which old tool results start being cleared
    pub keep_recent_results: u32,
    pub clear_at_least: u64,
    pub compact: bool, // summarize near the context limit
}

impl Default for ContextPolicy {
    fn default() -> Self {
        ContextPolicy { clear_trigger: 80_000, keep_recent_results: 5, clear_at_least: 20_000, compact: true }
    }
}

pub fn build_agent_request(prefix: &Prefix, messages: Vec<Message>, policy: &ContextPolicy) -> Request {
    let mut edits = vec![ContextEdit::ClearToolUses {
        trigger: Threshold { value: policy.clear_trigger },
        keep: Keep { value: policy.keep_recent_results },
        clear_at_least: Threshold { value: policy.clear_at_least },
    }];
    let mut betas = vec!["context-management-2025-06-27".to_string()];
    if policy.compact {
        edits.push(ContextEdit::Compact);
        betas.push("compact-2026-01-12".into());
    }
    Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 32_000,
        system: Some(prefix.system.clone()),
        messages,
        output_config: Some(OutputConfig::default()),
        tools: prefix.tools.clone(),
        cache_control: Some(CacheControl::default()), // automatic breakpoint on the growing tail
        context_management: Some(ContextManagement { edits }),
        betas,
        ..Request::default()
    }
}
```

The message list itself is handled exactly as in chapter 9: push each response's full content, then the tool results. Nothing in `tern`'s own code ever edits an earlier message. All trimming happens server-side, where it's compatible with both the cache and the model's preserved reasoning. The serialized request has the shape section 3 described; the reference crate's test prints the parts this chapter added:

```text
system: [{"type":"text","text":"You are tern.","cache_control":{"type":"ephemeral"}}]
cache_control: {"type":"ephemeral"}
context_management: {"edits":[{"type":"clear_tool_uses_20250919","trigger":{"type":"input_tokens","value":80000},"keep":{"type":"tool_uses","value":5},"clear_at_least":{"type":"input_tokens","value":20000}},{"type":"compact_20260112"}]}
tools order: ["list_files", "read_file"]
betas (header, not body): ["context-management-2025-06-27", "compact-2026-01-12"]; in body: false
```

The tools were passed in as `[read_file, list_files]` and come out sorted. The same test builds the next turn's request and checks that its tools, system prompt and earlier messages are identical to the first's: `tools, system and earlier messages identical in the next request: true`. That's the property the cache depends on, checked without spending a token; exercise 2 makes it a regression test.

### Put volatile context at the end

Some context changes per turn but helps the model, such as how much of the budget is left. Append it, after the tool results, as a short text block, rather than editing anything earlier:

<!-- check: in context.rs -->
```rust
/// Tool results, plus a short harness note appended after them (never edited later).
pub fn tool_results_message(mut results: Vec<ContentBlock>, spent: Nanodollars, budget: Nanodollars) -> Message {
    results.push(ContentBlock::text(format!("[harness] Budget used: {spent} of {budget}.")));
    Message { role: Role::User, content: results }
}

pub fn context_line(turn: u32, u: &Usage) -> String {
    let (read, write) = (u.cache_read_input_tokens, u.cache_creation_input_tokens);
    let total = read + write + u.input_tokens;
    let hit = if total == 0 { 0.0 } else { 100.0 * read as f64 / total as f64 };
    format!("[turn {turn}: {total} input tokens, {hit:.0}% from cache, {} output]", u.output_tokens)
}
```

The note becomes part of the history like everything else. It's never removed, so the prefix stays append-only, and each turn's note is a few tokens. `context_line` prints the cache picture on every turn: for section 4's third turn it gives `[turn 3: 12570 input tokens, 75% from cache, 410 output]`. (On a long run the hit rate climbs towards 97%, since the appended part is a shrinking share of the whole.)

**Try it.** Run `tern fix` on a task that takes 20 or more turns, with the context line printed on every turn. What to look for: the cache hit rate from turn 2 on (it should be high, typically above 90% once the prefix is established), the turn at which clearing first kicks in (a sudden drop in total input, and a dip in the hit rate on that turn), and whether the agent ever re-reads a file whose earlier result was cleared. Then run the same task with caching and context editing turned off, and compare total cost.

## 6. What the Model Saw

With caching, the model saw *exactly* what it would have seen without caching. Caching is invisible to the model; it only changes cost and speed. That's what makes it the first optimization to reach for: no quality risk at all.

Context editing is different. After clearing kicked in, the model saw its earlier tool calls still in place, but the results of all except the five most recent replaced by a placeholder saying the content was cleared. It still knows *that* it ran the tests on turn 3 and read `parser.rs` on turn 4. It no longer knows *what* they returned. If it needs that information again, it has to call the tool again, which is usually right: `parser.rs` has probably changed since turn 4 anyway, and the old content was misleading. (A re-read also refreshes chapter 10's version record, so a later edit isn't refused as stale.)

After compaction, the model saw a summary in place of the earliest turns, followed by the recent turns verbatim. The summary keeps what was decided and done; it loses detail. A detail the summary missed (say, a specific error message from turn 6) is gone unless the agent wrote it down somewhere it can re-read (chapter 12).

## 7. What the Code Guarantees

**Guaranteed by the code:**

- **The static prefix is byte-identical on every request in a process**: built once, sorted, with no volatile values.
- **History is append-only on the client.** `tern` never edits or deletes an earlier message, so it never invalidates the cache or the model's preserved reasoning through its own edits.
- **Old tool results are cleared above a size threshold, in large batches**, always keeping the five most recent.
- **Very long runs are summarized before they hit the context limit**, and the summary round-trips without the client understanding it.
- **Beta features are requested explicitly**, per request, in the header the API expects.
- **Cache behaviour is visible on every turn**, in the context line and the transcript.

**Not guaranteed: depends on the provider and the model.**

- **That the cache hits.** Entries expire after their time-to-live, are scoped to a workspace and model, and need a minimum prefix length. Verify with `usage`, every time anything changes.
- **That the model re-fetches what it needs** after clearing, rather than guessing from memory.
- **That a summary keeps what matters.** Compaction decides what to keep; anything critical should also live somewhere durable (chapter 12).
- **That a long context is used well.** Even within the limit, more context means more for the model to sift.

## 8. Observe

**Track the healthy-loop signature.** In a steady agent loop, each turn should read the whole previous prefix from cache and write only what was appended. Log `cache_read_input_tokens`, `cache_creation_input_tokens` and `input_tokens` on every call, and alert when a run's hit rate after turn 2 falls below what it usually is. Caching failures are silent: requests succeed, and the bill just goes up.

**Find invalidators by diffing requests.** When the hit rate drops, save two consecutive request bodies as JSON and diff them. Everything except the newly appended messages must be identical. The first difference before that point is the invalidator.

**Measure total input per run, not just per call.** Plot input tokens per turn over a run, with markers where clearing and compaction happened. The shape tells you whether the policy's thresholds suit your workload: clearing that never triggers, or that triggers every few turns, both suggest different settings.

## 9. Break It

### A timestamp in the system prompt

Add `format!("Current time: {:?}", std::time::SystemTime::now())` to the top of `tern`'s system prompt. Run a 10-turn task. What to look for: `cache_read_input_tokens` is zero on every turn, and `cache_creation_input_tokens` is the whole input every time, because the first line of the prefix changes every second. The run costs several times as much and nothing else looks different. Move the time to the task message and the cache comes back. (With `agent_prefix`'s `OnceLock`, the timestamp would be frozen at the first call, so within one process the cache would survive; across processes, and in any code that builds the prompt per request, it wouldn't.)

### Tools from a `HashMap`

A tool registry is naturally a `HashMap<&str, Box<dyn Tool>>`: look up by name in `dispatch`, iterate for definitions. Build the tool list by iterating it, and the order depends on the map's hasher. Rust's default `RandomState` seeds the hash randomly **per process**, as a defence against denial-of-service attacks on hash tables. The reference crate's example builds a map of `tern`'s six tool names and prints its keys, three times:

```text
["read_file", "list_files", "edit_file", "run_command", "search_code", "write_file"]
["write_file", "run_command", "read_file", "search_code", "edit_file", "list_files"]
["list_files", "read_file", "search_code", "edit_file", "write_file", "run_command"]
```

Within a process the order is stable, so a single run looks fine and caches well. Every *new* process sends its tools in a new order, misses the cache the previous one wrote, and pays to write its own. For a CLI that starts a process per command, that's every invocation. The fix is the sort in `agent_prefix`, or a `BTreeMap`, or a `Vec`: anything whose order doesn't come from a random seed. It's the same lesson as chapter 3's `DefaultHasher`: hashing in the standard library is tuned for in-memory tables, not for anything that has to be the same next time.

### Edit the middle of the history

Make `tern` delete old tool results from its own message list (client-side) instead of using context editing. What to look for: the cache misses from the first deleted point on every turn after the edit. Depending on your account and on `thinking.block_binding` settings, the API may also drop the model's earlier thinking blocks, or reject the request outright, because the conversation they belong to has changed.

### Clear what's still needed

Set `keep_recent_results` to 0 and the trigger low, then give the agent a task that needs to compare two test runs far apart in the conversation. What to look for: the agent re-running tests it already ran, or answering from an incorrect recollection of an earlier result. Clearing saves tokens by throwing information away; too aggressive a policy throws away work.

## 10. Improve It

**Treat cache hit rate as a metric with an alert.** It's the most common silent regression in AI systems: a refactor adds a field to the system prompt, the hit rate drops to zero, and the only symptom is cost. Put it on a dashboard (chapter 20) and fail CI if an eval run's hit rate falls well below its baseline.

**Pre-warm the cache for latency.** For an interactive tool, sending a request containing only the static prefix with `max_tokens: 0` when a session starts writes the prefix to the cache before the user's first question arrives, so the first real request is fast. (It can't be streamed: `max_tokens: 0` with `stream: true` is rejected.)

**Keep sub-tasks out of the main context.** Reading 30 files to find one function fills the main agent's window with 29 irrelevant files. A sub-agent with its own context can do the search and return one paragraph (chapter 14).

**Write things down.** Anything the agent will need after the context is cleared or compacted (the plan, decisions made, constraints discovered) belongs in a file the agent maintains. Chapter 12 builds that.

**Tune thresholds with evals.** The clearing trigger, the number of results kept and the compaction threshold trade cost against quality. Change one, run the agent eval, compare cost per task and success rate together (chapter 19).

## 11. Exercises

1. Reproduce section 2's arithmetic for your own agent: measure the static prefix with `count_tokens`, and the average output and tool-result size per turn from a few transcripts. What would caching save on a typical run?
2. Turn the reference crate's prefix check into a regression test: build two requests for the same session, one turn apart, and assert that tools, system and all earlier messages are equal (compare `serde_json::Value`s). Then add a timestamp to the system prompt and watch it fail.
3. Run a long task with context editing, and count how often the agent calls a tool whose earlier result was cleared. Is it re-fetching information it needed, or information it didn't?
4. Add the 1-hour cache TTL as an option on `ContextPolicy`, and work out from section 2's prices how many reads it takes for a 1-hour entry to pay for its higher write cost. When does a `tern` session benefit from it?
5. Implement pre-warming: when `tern chat` starts, send the prefix with `max_tokens: 0`. Measure time to first token on the first real question with and without it.
6. Give `ContentBlock` a way to recognise a `compaction` block (a method that inspects `Other`'s `"type"` field) so `tern` can print "[history compacted]" when one arrives, without adding a variant that might drop fields. Why is a method safer here than a new `Block` variant with `deny_unknown_fields`?

## 12. Checkpoint

You should now be able to answer these:

- What are the three costs of a large context, and why do they compound over an agent run?
- In what order does the API render a request, and why should content be ordered by stability?
- Why does a timestamp in the system prompt break caching, and how would you notice?
- Why does a `HashMap` of tools break caching across processes but not within one?
- What does "append-only" mean, and what are the two reasons for it on current models?
- What's the difference between context editing and compaction, what does the model see after each, and why did compaction need no new client code?
- What does the healthy-loop signature look like in `usage`?

Next, [chapter 12](12-memory-and-state.md) handles what has to survive beyond a single context window: notes the agent keeps during a run, and memory that persists between runs.
