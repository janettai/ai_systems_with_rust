# 9. The Agent Loop

## 1. Why This Exists

Chapter 6 kept control flow in code, and for good reasons. But some tasks can't be written as a fixed sequence of steps. "Make this failing test pass" might need one edit or ten. The model has to read the test, read the code it calls, form a guess, change something, run the test, read the new failure, and decide what to do next. Each step depends on what the previous one found. You could try to anticipate every path in code, but the code would end up as a loop that asks the model what to do next and then does it.

That loop, written on purpose, is an **agent**. The model is given **tools** (functions it can ask your code to run) and a goal. On each turn it either asks for one or more tool calls or decides it's finished. Your code runs the tools, sends back the results, and asks again.

The loop itself is short. What makes an agent trustworthy is everything around it: limits on turns, time and money; validation of every tool call; honest error reporting; a record of every step. This chapter builds the loop by hand, which in Rust isn't a teaching device but the only option: there's no SDK tool runner to fall back on. `tern` becomes an agent that can read a repository and run its tests, and the whole loop is tested against a scripted fake API, so every protocol rule in this chapter is checked without a model.

## 2. Mental Model

### The loop

![The agent loop: the model asks for tools, the harness runs them, results go back](../diagrams/ch09-loop.svg)

1. Send the conversation, plus the **tool definitions**, to the model.
2. If the response's `stop_reason` is `tool_use`, it contains one or more `tool_use` blocks: requests to call a named tool with some arguments.
3. Your code (the **harness**) runs each requested tool and sends the results back as `tool_result` blocks in the next user message.
4. Repeat until `stop_reason` is `end_turn` (the model has finished), or until the harness stops it.

Three facts shape everything else:

- **The model never runs anything.** It produces a request ("call `run_tests` with `filter: parser`"). Your code decides whether to run it, runs it, and decides what to send back. Every guarantee an agent has lives in that harness code.
- **The conversation is the agent's state.** There's no hidden memory: the history of tool requests and results is everything the model knows about what it has done. Chapter 1's statelessness applies at every turn.
- **Each turn re-sends the whole history.** An agent that reads ten files has all ten files in its context on every later turn. Chapter 2's quadratic growth applies with a vengeance: long agent runs are expensive mostly because of re-read context, which is why chapter 11 exists.

### Who owns what

| The model decides | The harness decides |
|---|---|
| which tool to call next, and with what arguments | which tools exist at all |
| when it has enough information | how many turns, seconds and dollars it may spend |
| what to say in its final answer | whether a requested call is valid, and whether it runs |
| how to react to an error | what an error looks like when it's sent back |

An agent is only as safe and predictable as the right-hand column.

### Tool use is a protocol

The messages follow strict rules, enforced by the API:

```text
user:       "Make the parser tests pass."
assistant:  [thinking] [tool_use id=toolu_1 run_tests {...}]
user:       [tool_result tool_use_id=toolu_1 "test empty_header ... FAILED"]
assistant:  [thinking] [tool_use id=toolu_2 read_file {...}] [tool_use id=toolu_3 read_file {...}]
user:       [tool_result toolu_2 "..."] [tool_result toolu_3 "..."]
assistant:  [thinking] [text "The parser returns None for an empty ..."]   stop_reason: end_turn
```

![Every tool_use gets exactly one tool_result, matched by id](../diagrams/ch09-protocol.svg)

Every `tool_use` must be answered by exactly one `tool_result` with the same id, in the very next user message. When the model asks for several tools in one turn (**parallel tool calls**), all their results go back together in one message. A missing or extra result is an error.

## 3. The Interface

### Defining tools

A tool definition has a name, a description and a JSON Schema for its input, plus `"strict": true` to apply chapter 4's constrained decoding to the arguments, so they always match the schema:

```json
{
  "name": "read_file",
  "description": "Read a text file from the repository, with line numbers.",
  "input_schema": {
    "type": "object",
    "properties": {"path": {"type": "string", "description": "Path relative to the repository root"}},
    "required": ["path"],
    "additionalProperties": false
  },
  "strict": true
}
```

The description is a prompt: it tells the model what the tool does and when to use it (chapter 10 is about writing them well). `Request` gains a `tools` list, skipped when empty so non-agent calls are unchanged:

<!-- check: in claude.rs -->
```rust
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolDefinition>,
}

/// What the model is told about a tool. The schema comes from the tool's argument type.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub strict: bool,
}
```

### Tool requests and results

A response with `stop_reason: "tool_use"` contains `tool_use` blocks, each with an `id`, a `name` and an `input` (JSON matching the schema). Results go back in a user message as `tool_result` blocks, with `is_error: true` marking a failure. Both become variants of `Block`:

<!-- check: in claude.rs -->
```rust
    ToolUse { id: String, name: String, input: serde_json::Value },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
```

`input` stays a `serde_json::Value` here: the client doesn't know which tool's argument type applies, so typing it is the tool's job (section 5). `is_error` is a plain `bool`, serialized only when it's `true` (`skip_serializing_if = "std::ops::Not::not"` calls `!is_error`), so a successful result's JSON is exactly what the API documents. `tool_result` content can also be a list of text and image blocks; `tern`'s tools return text, so a `String` is enough.

A failed tool call isn't a reason to stop the loop. Send the error back, worded so the model can act on it, and let it adjust.

### Stop reasons in a loop

| `stop_reason` | Meaning in an agent loop |
|---|---|
| `tool_use` | Run the requested tools and continue. |
| `end_turn` | The model is done; its final text is the answer. |
| `max_tokens` | The response was cut off. A `tool_use` block in it may have truncated input: don't run it. |
| `pause_turn` | A long server-side tool turn paused. Send the response back unchanged to let it continue. |
| `refusal` | The model declined. Stop, and report it. |

### What you can't force

On current models, `tool_choice` can only be `auto` (the model decides whether to call a tool) or `none`. Forcing a specific tool returns an error. If you need a particular tool used, say so in the prompt; if you just need structured data back, use structured outputs (chapter 4) instead of a tool.

Between tool calls, current models write short progress notes. These come back inside `thinking` blocks, empty by default. You can ask the API to return them as readable summaries, which is useful for showing a user what an agent is doing (chapter 18).

## 4. Small Example

### Tools: typed to write, erased to run

The loop needs a list of tools of different types: a file reader, a test runner, later an editor. Each tool's arguments are a different struct, and each tool's `run` is an `async fn`. Chapter 8 noted the catch: a trait with an `async fn` works with generics but not behind `dyn`, because every implementation returns a different future type, and a `Vec<Box<dyn Tool>>` needs one type.

The standard way out is two traits. Tool authors implement a **typed** trait, with an associated argument type and an ordinary `async fn`. A blanket impl turns every typed tool into an **erased**, object-safe one, whose `call` takes raw JSON and returns a boxed future:

<!-- check: in tools.rs -->
```rust
/// A failure to report back to the model, not to crash on.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error("{0}")]
    Failed(String),
}

/// How tool authors write a tool: typed arguments, an async body.
pub trait TypedTool: Send + Sync + 'static {
    type Args: DeserializeOwned + JsonSchema + Send;
    const NAME: &'static str;
    const DESCRIPTION: &'static str;
    const READ_ONLY: bool = true;
    fn run(&self, args: Self::Args) -> impl Future<Output = Result<String, ToolError>> + Send;
}

/// How the loop sees every tool: object-safe, so tools of different types fit in one list.
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    fn name(&self) -> &'static str;
    fn read_only(&self) -> bool;
    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, ToolError>>;
}

impl<T: TypedTool> Tool for T {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: T::NAME.into(),
            description: T::DESCRIPTION.into(),
            input_schema: crate::schema::output_schema::<T::Args>(),
            strict: true,
        }
    }

    fn name(&self) -> &'static str {
        T::NAME
    }

    fn read_only(&self) -> bool {
        T::READ_ONLY
    }

    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let args = T::Args::deserialize(input).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            self.run(args).await
        })
    }
}
```

What the blanket impl does, once, for every tool that will ever exist:

- **The definition comes from the argument type.** `T::Args` derives `JsonSchema`, and chapter 4's `output_schema` tightens it, so the schema the model sees can't drift from the struct the tool receives.
- **Arguments are validated by deserializing them.** `T::Args::deserialize(input)` turns `{"path": "src/lib.rs"}` into a `PathArgs`, or fails with serde's message, which becomes `ToolError::InvalidArgs`. Strict schemas make invalid arguments rare; validating anyway costs nothing and protects against everything strict mode doesn't cover.
- **The future is boxed** (`BoxFuture<'a, …>` is `Pin<Box<dyn Future<Output = …> + Send + 'a>>`), which is what makes `call` object-safe. One heap allocation per tool call is nothing next to a model call.

`impl Future<Output = …> + Send` in the typed trait's signature is how `run` promises its future can move between threads, so the loop can run in a spawned task. Implementations still write `async fn run(…)`; the compiler checks the `Send` bound for them.

## 5. Build and Run

`tern` becomes an agent:

```console
$ tern fix parser
```

### Three tools

Everything a tool does with a model-supplied path goes through one function, which resolves `..` and symlinks before checking that the result is inside the repository:

<!-- check: in tools.rs -->
```rust
/// Resolve a model-supplied path inside the repository, or refuse.
pub fn safe_path(repo: &Path, relative: &str) -> Result<PathBuf, ToolError> {
    let root = repo.canonicalize().map_err(|e| ToolError::Failed(format!("repository unreadable: {e}")))?;
    let path = root
        .join(relative)
        .canonicalize()
        .map_err(|_| ToolError::Failed(format!("No such file or directory: {relative}. Use list_files to see what exists.")))?;
    if !path.starts_with(&root) {
        return Err(ToolError::Failed(format!("{relative} is outside the repository")));
    }
    Ok(path)
}
```

Reading and listing are short. Each tool is a struct holding what it needs (here, the repository root) and an argument type whose doc comments become the schema's descriptions:

<!-- check: in tools.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PathArgs {
    /// Path relative to the repository root
    pub path: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DirArgs {
    /// Directory relative to the repository root; "." for the root
    pub directory: String,
}

pub struct ReadFile {
    pub repo: PathBuf,
}

impl TypedTool for ReadFile {
    type Args = PathArgs;
    const NAME: &'static str = "read_file";
    const DESCRIPTION: &'static str = "Read a text file from the repository, with line numbers.";

    async fn run(&self, args: PathArgs) -> Result<String, ToolError> {
        let path = safe_path(&self.repo, &args.path)?;
        if !path.is_file() {
            return Err(ToolError::Failed(format!("{} is a directory. Use list_files.", args.path)));
        }
        let bytes = tokio::fs::read(&path).await.map_err(|e| ToolError::Failed(e.to_string()))?;
        let text = String::from_utf8_lossy(&bytes);
        Ok(text.lines().enumerate().map(|(i, l)| format!("{:5} {l}\n", i + 1)).collect())
    }
}

pub struct ListFiles {
    pub repo: PathBuf,
}

impl TypedTool for ListFiles {
    type Args = DirArgs;
    const NAME: &'static str = "list_files";
    const DESCRIPTION: &'static str = "List the files and subdirectories in a repository directory.";

    async fn run(&self, args: DirArgs) -> Result<String, ToolError> {
        let dir = safe_path(&self.repo, &args.directory)?;
        let root = self.repo.canonicalize().map_err(|e| ToolError::Failed(e.to_string()))?;
        let mut entries = Vec::new();
        let mut read = tokio::fs::read_dir(&dir).await.map_err(|_| ToolError::Failed(format!("Not a directory: {}", args.directory)))?;
        while let Some(e) = read.next_entry().await.map_err(|e| ToolError::Failed(e.to_string()))? {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || name == "target" {
                continue;
            }
            let rel = e.path().strip_prefix(&root).unwrap_or(&e.path()).display().to_string();
            let is_dir = e.file_type().await.map(|t| t.is_dir()).unwrap_or(false);
            entries.push(if is_dir { format!("{rel}/") } else { rel });
        }
        entries.sort();
        entries.truncate(500);
        Ok(if entries.is_empty() { "(empty)".into() } else { entries.join("\n") })
    }
}
```

`ReadFile` reads bytes and decodes them lossily, so a file with one invalid byte is still readable (with a replacement character) rather than an error the model can do nothing about; chapter 2's rule about decoding complete units still holds, since the whole file is read before decoding. `ListFiles` skips hidden entries and `target/`, and caps its output: a listing of 50,000 build artifacts would be expensive context and useless to the model.

Running tests is where the operating system gets involved:

<!-- check: in tools.rs -->
```rust
pub struct RunTests {
    pub repo: PathBuf,
    pub timeout: Duration,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TestArgs {
    /// A test name filter passed to `cargo test`; empty to run every test
    pub filter: String,
}

impl TypedTool for RunTests {
    type Args = TestArgs;
    const NAME: &'static str = "run_tests";
    const DESCRIPTION: &'static str = "Run `cargo test` with an optional name filter and return the output. \
        Use it to see the current failure and to check a fix.";

    async fn run(&self, args: TestArgs) -> Result<String, ToolError> {
        let mut cmd = tokio::process::Command::new("cargo");
        cmd.arg("test").arg("--quiet").current_dir(&self.repo).kill_on_drop(true);
        if !args.filter.is_empty() {
            cmd.arg(&args.filter);
        }
        let out = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| ToolError::Failed(format!("Tests timed out after {:?}.", self.timeout)))?
            .map_err(|e| ToolError::Failed(format!("could not run cargo: {e}")))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        let tail: String = text.chars().rev().take(6000).collect::<Vec<_>>().into_iter().rev().collect();
        Ok(format!("exit code {}\n{tail}", out.status.code().unwrap_or(-1))) // the end has the summary
    }
}
```

Three details, each a lesson from an earlier chapter applied to processes:

- **`tokio::process::Command`**, so waiting for `cargo test` doesn't block the runtime's thread (chapter 3).
- **A timeout around `output()`**, so a hanging test can't hang the agent (chapter 5).
- **`kill_on_drop(true)`**, because a timeout only drops the future. Without it, the child process keeps running after the timeout fires. Section 9 shows it happening.

The tail of the output is kept, not the head, because `cargo test` prints its failure summary last, and the cut is by characters, not bytes, so it can't split a multi-byte character.

### Dispatching a call

One function turns a `tool_use` block into a `tool_result`, and never fails: an unknown tool, invalid arguments, a failure inside the tool, even a panic inside the tool, all become error results the model can read:

<!-- check: in agent.rs -->
```rust
/// Turn one tool_use block into its tool_result. Never fails: every problem becomes an error result.
pub async fn dispatch(tools: &[Box<dyn Tool>], id: &str, name: &str, input: &serde_json::Value) -> ContentBlock {
    let result = |content: String, is_error: bool| {
        ContentBlock::Known(Block::ToolResult { tool_use_id: id.to_string(), content, is_error })
    };
    let Some(tool) = tools.iter().find(|t| t.name() == name) else {
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        return result(format!("Unknown tool {name:?}. Available: {}.", names.join(", ")), true);
    };
    match AssertUnwindSafe(tool.call(input)).catch_unwind().await {
        Ok(Ok(output)) => result(output, false),
        Ok(Err(ToolError::InvalidArgs(e))) => result(format!("Invalid arguments for {name}: {e}"), true),
        Ok(Err(ToolError::Failed(e))) => result(e, true),
        Err(_panic) => result(format!("Internal error in {name}. This is not your mistake."), true),
    }
}
```

`catch_unwind` (from `futures::FutureExt`) turns a panic while polling the tool's future into an `Err`, the async equivalent of Python's `except Exception`. A panic is a bug in *our* code, so the message says so, and the agent carries on with the other tools rather than the whole process dying. (`AssertUnwindSafe` tells the compiler we accept that state the panicking tool touched might be inconsistent; for tools that only read, that's true by construction. A process built with `panic = "abort"` can't catch anything, which is a deliberate choice some services make.)

### The loop, with limits

<!-- check: in agent.rs -->
```rust
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_turns: u32,
    pub max_time: Duration,
    pub max_cost: Nanodollars,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_turns: 30, max_time: Duration::from_secs(600), max_cost: Nanodollars(2_000_000_000) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    Done,
    TurnLimit,
    TimeLimit,
    Budget,
    Refused,
    Truncated,
    Unexpected(Option<StopReason>), // a stop reason this loop doesn't handle
}

#[derive(Debug)]
pub struct Outcome {
    pub ending: Ending,
    pub answer: String,
    pub turns: u32,
    pub cost: Nanodollars,
    pub messages: Vec<Message>, // the whole trajectory
}

pub const AGENT_SYSTEM: &str = "\
You are tern, a coding assistant working in a Rust repository through tools. \
Investigate before changing anything: run the failing test to see the failure, then \
read the code involved. You can't edit files yet, so finish by explaining the cause of \
the failure with file and line references, and the change you'd make.";

pub async fn run_agent(client: &Client, tools: &[Box<dyn Tool>], task: &str, limits: &Limits) -> Result<Outcome, CallError> {
    let definitions = tools.iter().map(|t| t.definition()).collect();
    let mut request = Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 32_000,
        system: Some(AGENT_SYSTEM.into()),
        messages: vec![Message::user(task)],
        output_config: Some(OutputConfig::default()),
        tools: definitions,
        ..Request::default()
    };
    let start = Instant::now();
    let mut spent = Nanodollars::default();
    for turn in 1..=limits.max_turns {
        let response = call(client, &request, &RetryPolicy::default()).await?;
        spent += price(&response.model).map(|p| cost(p, &response.usage)).unwrap_or_default();
        let answer = response.text();
        let calls: Vec<(String, String, serde_json::Value)> = response
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Known(Block::ToolUse { id, name, input }) => Some((id.clone(), name.clone(), input.clone())),
                _ => None,
            })
            .collect();
        request.messages.push(Message { role: Role::Assistant, content: response.content });

        let end = |ending, answer: String, request: Request| {
            Ok(Outcome { ending, answer, turns: turn, cost: spent, messages: request.messages })
        };
        match response.stop_reason {
            Some(StopReason::ToolUse) if calls.is_empty() => {
                // tool_use with no tool call we can read: a block type we don't understand
                return end(Ending::Unexpected(Some(StopReason::ToolUse)), answer, request);
            }
            Some(StopReason::ToolUse) => {}
            Some(StopReason::EndTurn) => return end(Ending::Done, answer, request),
            Some(StopReason::Refusal) => return end(Ending::Refused, String::new(), request),
            Some(StopReason::MaxTokens) => return end(Ending::Truncated, answer, request), // never run cut-off calls
            Some(StopReason::PauseTurn) => continue, // re-send as is; the server resumes its turn
            other @ (Some(StopReason::StopSequence | StopReason::Other) | None) => {
                return end(Ending::Unexpected(other), answer, request);
            }
        }

        let all_read_only = calls.iter().all(|(_, name, _)| tools.iter().any(|t| t.name() == name && t.read_only()));
        let results = if all_read_only {
            let pending = calls.iter().map(|(id, name, input)| dispatch(tools, id, name, input));
            futures::future::join_all(pending).await // concurrently; results stay in request order
        } else {
            let mut results = Vec::new();
            for (id, name, input) in &calls {
                results.push(dispatch(tools, id, name, input).await); // one at a time, in order
            }
            results
        };
        request.messages.push(Message { role: Role::User, content: results });

        if spent >= limits.max_cost {
            return Ok(Outcome { ending: Ending::Budget, answer: String::new(), turns: turn, cost: spent, messages: request.messages });
        }
        if start.elapsed() >= limits.max_time {
            return Ok(Outcome { ending: Ending::TimeLimit, answer: String::new(), turns: turn, cost: spent, messages: request.messages });
        }
    }
    Ok(Outcome { ending: Ending::TurnLimit, answer: String::new(), turns: limits.max_turns, cost: spent, messages: request.messages })
}
```

A few details carry a lot of weight:

- **Every way the loop can end is a named `Ending`.** The caller always knows whether the agent finished or was stopped, and why. "The agent said something" and "the agent finished the task" are different, and the type keeps them apart. The `Outcome` carries the whole message history, which is the trajectory.
- **The `match` on `stop_reason` names every case**, including `None` and `Other`, so a stop reason this loop doesn't understand ends the run as `Unexpected` instead of being treated as "keep going".
- **`tool_use` with no readable tool call is an error, not a no-op.** If a future tool-use block carried a field `Block::ToolUse` doesn't model, it would land in `ContentBlock::Other` (chapter 1), the loop would find no calls, and without this check it would send back a user message with no results and fail on the next request. The guard turns a confusing API error into a clear ending.
- **Limits are checked after every turn**, before the next call is made. The budget can overshoot by at most one turn's cost; chapter 13 tightens that with chapter 2's worst-case estimate.
- **Parallel calls run concurrently only when every one of them is read-only**, with `join_all`, which keeps results in request order; otherwise they run one at a time, in order. Every tool so far is read-only. Chapter 10 adds the first that isn't, and the harness is already right for it.
- **A truncated response's tool calls are never run.** Its `tool_use` input may be cut off mid-argument.

### Testing the loop without a model

Chapter 5's fake server, extended to record each request body and answer with scripted JSON, runs the whole loop for free. One scripted turn asks for six tools at once: two that work, a path outside the repository, a tool that doesn't exist, an argument named `file` instead of `path`, and a tool that panics. The second turn answers. The reference crate's test prints the outcome and the `tool_result` blocks the harness sent back:

```text
ending Done, turns 2, cost $0.0120, answer "parse returns None on empty input (src/lib.rs:2)."
"toolu_1" is_error=false "src/lib.rs"
"toolu_2" is_error=false "    1 pub fn parse(s: &str) -> Option<u32> {\n    2     s.parse().ok()\n    3 }\n"
"toolu_3" is_error=true "No such file or directory: ../../etc/hosts. Use list_files to see what exists."
"toolu_4" is_error=true "Unknown tool \"edit_file\". Available: list_files, read_file, panics."
"toolu_5" is_error=true "Invalid arguments for read_file: unknown field `file`, expected `path`"
"toolu_6" is_error=true "Internal error in panics. This is not your mistake."
```

Six requests, six results, in order, matched by id, in one message, and the loop carried on to the answer. (The escape attempt is reported as "no such file" because `..` from the temporary repository doesn't reach a real file; chapter 4's validator test showed the "outside the repository" message for one that does.) A second test scripts a model that calls a tool forever, with `max_turns: 3`, and gets `ending TurnLimit after 3 turns, 7 messages`: the task, three assistant turns and three result messages. Every rule in section 7 can be pinned down this way, deterministically, in milliseconds.

### No tool runner

The Python edition of this chapter ends by showing the SDK's tool runner, which writes this loop for you. There's no official equivalent in Rust, and community agent frameworks each make their own choices about limits, errors and parallelism. That's less of a loss than it sounds: the loop is about a hundred lines, you now know what every framework is doing underneath, and `tern` needs control at every step anyway: approval gates, ordering of tools with side effects, context management and per-run budgets all hook into this loop in the chapters ahead.

**Try it.** Introduce a bug into a small crate with tests (change a `<` to `<=` somewhere a test covers), then run `tern fix` on it. What to look for: the order of tool calls (does it run the tests first, as the prompt asks?), how many turns it takes, what it costs, and whether its explanation names the right line. Run it five times: how much do the paths and turn counts vary?

## 6. What the Model Saw

On turn one, the model saw the system prompt, three tool definitions and the task. On turn five, it saw all of that plus four assistant turns (with their thinking and tool requests) and four user turns of tool results: test output, file listings, the contents of every file it had read. On every turn the tool definitions were sent again, before everything else.

An illustrative run, summarized (one sample; yours will differ):

```text
turn 1  tool_use  run_tests {"filter": "parser"}                 → exit code 101, empty_header FAILED
turn 2  tool_use  read_file {"path": "tests/parser.rs"}          → 48 lines
        tool_use  list_files {"directory": "src"}                 → 6 entries        (parallel)
turn 3  tool_use  read_file {"path": "src/parser.rs"}            → 212 lines
turn 4  end_turn  "empty_header fails because parse_header (src/parser.rs:57) ..."
```

The model has no memory between those turns beyond what's in the messages. If the harness had dropped turn 2's results to save tokens, turn 3 would have been decided without the test's contents. Everything the agent "knows" is something your harness chose to keep in the conversation.

The token cost follows. The 212-line `parser.rs` read on turn 3 is re-sent on turn 4 and on every later turn. In a 30-turn run that reads twenty files, most of the input tokens on the last turn are files read long ago. Chapter 11 is about deciding which of them still need to be there.

## 7. What the Code Guarantees

**Guaranteed by the harness:**

- **The run ends.** At most `max_turns` model calls, and it stops after the turn on which the time or cost limit is reached.
- **Every way of ending is reported as a distinct `Ending`**: done, refused, truncated, unexpected, or stopped by a turn, time or budget limit.
- **Every `tool_use` gets exactly one `tool_result`**, with the matching id, in the next message, in request order.
- **Only defined tools run, only with arguments that deserialize into their type.** Unknown tools, invalid arguments, tool failures and tool panics become error results, never crashes.
- **Each tool's schema matches its argument type**, because it's derived from it.
- **No tool can touch a path outside the repository.** `safe_path` resolves symlinks and `..` before checking.
- **Commands have time limits, and a timed-out command is killed**, not left running.
- **Tools with side effects never run concurrently.**
- **Truncated tool calls are never executed.**

**Not guaranteed: the model only usually does it.**

- **That it solves the task.** "Done" means the model stopped calling tools, not that its answer is right. Chapter 8's evals measure that.
- **That it uses tools sensibly**: running the tests first, reading the right files, not re-reading the same file five times.
- **That it stops at the right time**, neither giving up early nor wandering until a limit stops it.
- **That its final explanation matches what the tools showed.** It could misread test output, or describe code it never read.

## 8. Observe

**Record the trajectory.** For every run, save every turn: the tool calls with their arguments, the results (or at least their sizes and error flags), the tokens and cost of each call, and the final outcome. `Outcome::messages` is the raw material; a summary per step is easier to aggregate:

```rust
#[derive(Debug, serde::Serialize)]
struct Step {
    turn: u32,
    tool: String,
    args: serde_json::Value,
    is_error: bool,
    result_chars: usize,
    seconds: f64,
}
```

A trajectory is to an agent what a backtrace is to a panic: the only way to understand what happened after the fact.

**Count the shape of runs.** Over many runs: the distribution of turns per task, the most common tool sequences, the error rate per tool, and how runs end. What to look for: runs that hit the turn limit (stuck, or the task is too big), tools with high error rates (the description or the schema is misleading, chapter 10), and repeated identical calls (the agent isn't learning from results).

**Watch cost per run, not per call.** An agent's cost is the sum over its turns, and it grows faster than linearly with turn count, because each turn re-sends more history. The cost of the median run and of the 95th-percentile run tell you what a feature will cost.

## 9. Break It

### Time out a command without killing it

Remove `kill_on_drop(true)` from `RunTests`, and run a test suite that hangs (a test that loops forever) with a one-second timeout. The tool returns "Tests timed out", the agent moves on, and the test process is still running. The reference crate checks this directly, with `sleep 30` and a one-second timeout, probing the child's process ID afterwards:

```text
kill_on_drop(false): timed out = true, child 39022 still running afterwards = true
kill_on_drop(true): timed out = true, child 39065 still running afterwards = false
```

`tokio::time::timeout` drops the future it wraps. Dropping a `tokio::process::Child` doesn't kill the process unless you asked for that, because a program that spawns a background process usually wants it to keep running. In an agent, an orphan per timeout is a slow leak of CPU and memory that nobody notices until the machine is full of stuck test binaries. (`kill_on_drop` kills the process tokio spawned, here `cargo`. A test binary that `cargo` started can survive its parent; chapter 15 runs commands in a process group or a container, so the whole tree goes.)

### A loop with no limit

Raise `max_turns` to 1,000 and give the agent an impossible task: "make the `missing_feature` test pass", for a test that doesn't exist, so `run_tests` always reports "0 passed". What to look for: how long it keeps trying before it gives up on its own, if it does. Then put the limits back and see the run end as `TurnLimit` or `Budget`, with a clear outcome instead of an open-ended bill.

### Drop a result

Change `dispatch` to return `Option<ContentBlock>`, and `None` for a failing tool, so the loop skips its result instead of sending an error result. What to look for: the next API call fails with a 400, because a `tool_use` has no matching `tool_result`. The protocol isn't a suggestion. Every request needs an answer, even if the answer is "that failed". (The reference crate's fake server can check this offline: make it reject a request whose last message doesn't answer every `tool_use` id in the one before.)

### Split parallel results

When the model asks for two tools in one turn, send each result in its own user message instead of together. What to look for: an API error, or, depending on how you split them, a conversation the model reads as two separate turns. Parallel tool calls exist to save turns; answering them one by one throws that away, and models given that history learn to stop asking for parallel calls.

### Propagate tool errors with `?`

Make `dispatch` return `Result<ContentBlock, ToolError>` and the loop use `?` on it, so the first failing tool ends the run. Then ask the agent about a file that doesn't exist. What to look for: the whole run dies on the first "No such file". With error results, the model reads "No such file or directory: src/parsr.rs. Use list_files to see what exists.", calls `list_files`, finds `src/parser.rs`, and carries on. In Rust, `?` is so convenient that it's easy to apply it where an error is information for someone else rather than a reason to stop.

## 10. Improve It

**Make the loop observable live.** Stream each turn (chapter 2) and print tool calls as they happen, so a user watching `tern` sees "running tests…", "reading src/parser.rs…" instead of a long silence. Streaming a tool call needs the `input_json_delta` events chapter 2's accumulator refused; exercise 4 adds them. Chapter 18 turns this into a user interface.

**Give the model a way to stop and ask.** A tool such as `ask_user(question)` lets the agent stop when it's genuinely stuck or the task is ambiguous, instead of guessing. In a CLI it reads from stdin; in a server it ends the turn with a question.

**Keep the harness ignorant of tools.** The loop knows `dyn Tool`, `dispatch`, limits and outcomes; nothing about files or tests. Keep it that way, and the same loop serves every agent in Part III.

**Test the harness without a model.** The fake server from section 5 can script any sequence of responses: a refusal, a `pause_turn`, a `max_tokens` with a half-written tool call, a stop reason the loop has never seen. Every rule in section 7 deserves a test.

## 11. Exercises

1. Extend the scripted fake model and test `run_agent` on a run that receives a `refusal`, one that receives `pause_turn` followed by `end_turn`, one that ends with `max_tokens` while asking for a tool (the tool must not run), and one with an unknown stop reason.
2. Add a `search_text` tool that runs a fixed-string search over the repository's `.rs` files and returns matching lines with paths and line numbers. Cap the number of matches. Does the agent use it instead of reading whole files?
3. Record each run's trajectory as JSONL (`Step` per tool call) and write a summary command: turns, tool counts, error rate, ending and cost. Run `tern fix` ten times on the same bug and summarize.
4. Add `input_json_delta` to chapter 2's `Delta` enum and teach the `Accumulator` to build `ToolUse` blocks from streamed partial JSON (the deltas concatenate into the `input` string, which is parsed when the block stops). Then make `run_agent` stream, printing each tool call as soon as its block completes.
5. Write a `TypedTool` whose `run` holds a `std::sync::MutexGuard` across an `.await`. What does the compiler say, and which bound in the trait made it say so?
6. Turn `tern fix` into an eval (chapter 8): ten small crates, each with one injected bug and a failing test, graded by whether the explanation names the right file and line. What's the pass rate, with its interval?

## 12. Checkpoint

You should now be able to answer these:

- What's the difference between the agent loop and a workflow, in terms of who decides the next step?
- Why does the model never run a tool, and what does that mean for where guarantees live?
- What are the rules for `tool_use` and `tool_result` blocks, including parallel calls?
- What should the harness do for each `stop_reason`, including one it doesn't know?
- Why are tools written against one trait and run through another? What does the blanket impl give every tool?
- Why are tool failures returned as error results instead of propagated with `?`, and how does a panicking tool become one?
- What does `kill_on_drop` change when a command times out?
- Which of `tern`'s guarantees come from the harness, and which behaviours are only usual?

Next, [chapter 10](10-designing-tools.md) looks at the tools themselves: how to design an interface for a model to use, when to give it a shell and when to give it something narrower, and how to make tools that change things safely.
