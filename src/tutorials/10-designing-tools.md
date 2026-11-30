# 10. Designing Tools

## 1. Why This Exists

Chapter 9's agent could look but not touch: read files, list directories, run tests. To fix anything, it needs tools that change things, and that's where tool design starts to matter. A tool is an interface between two parties: your code, which runs it, and a model, which decides when and how to call it based only on a name, a description, a schema and whatever the tool sends back. A badly designed tool gets misused in ways no amount of prompting fixes. A well-designed one makes the right call easy and the wrong call hard, or impossible.

People who design APIs for other programmers already know most of the principles: clear names, narrow responsibilities, helpful errors, safe defaults. Two things are different when the caller is a model. It reads the documentation every single time and follows it literally. And it can't ask you what you meant; it only sees what the tool returns.

This chapter designs `tern`'s working tool set: search, read, edit, create and run. It covers when to give an agent a general shell and when to give it something narrower, how to size tool output for a context window, and how to make a file edit safe against the most common way agents destroy work. The tools share state for the first time, and writing them turned up a bug of the kind tools are most prone to: one that acts before it checks.

## 2. Mental Model

### The model knows a tool only by its definition and its results

![What the model sees of a tool, and what only the harness sees](../diagrams/ch10-surface.svg)

From the model's side, a tool is four things: a **name**, a **description**, an **input schema**, and the **results** it gets back. It never sees your implementation. So everything the model needs to use a tool well must be in those four places:

- **The name** says what kind of thing it is. `search_code` beats `search`, which beats `tool_2`.
- **The description** says what it does, when to use it, when *not* to, and anything surprising about it ("returns at most 50 matches", "paths are relative to the repository root"). It's a prompt, and chapter 3's rules apply.
- **The schema** says what arguments mean, through property names, types, enums and field descriptions. In `tern`, it's derived from the argument struct, so the field descriptions are its doc comments.
- **The results** teach as much as the description. A result that says "No such file: src/paser.rs. Use list_files to see what exists" corrects the model's next call. A result that says "Error" teaches nothing.

### Design for how a skilled person would work

A good test for a tool set: would a skilled developer, given only these tools, be able to work comfortably? Developers search with `grep`, read *parts* of files, make small targeted edits, and run tests. An agent given only "read the whole file" and "overwrite the whole file" works clumsily: it reads 2,000 lines to change one, then rewrites all 2,000 and risks corrupting the rest. Match the tools to the work.

### Bash, or dedicated tools?

You could give an agent one tool, `bash`, and let it do everything: `grep`, `cat`, `sed`, `cargo test`, `git`. Models are good at shells, and one tool is simple. But to the harness, every bash call looks the same: an opaque command string. A **dedicated tool** gives the harness a typed, action-specific hook. That matters for four things:

| Need | With a dedicated tool | With `bash` |
|---|---|---|
| **Gating** irreversible actions | `delete_branch(name)` is easy to require approval for | `bash -c "git push origin --delete …"` is just a string |
| **Staleness checks** | `edit_file` can refuse if the file changed since it was read | `sed -i` can't know |
| **Rendering** for a user | an edit can be shown as a diff | a command is shown as a command |
| **Scheduling** | read-only tools can run in parallel safely | `grep` and `git push` look alike, so everything must be serialized |

The rule of thumb: **start with breadth, and promote an action to a dedicated tool when you need to gate, check, render, audit or parallelize it.** `tern` uses dedicated tools for searching, reading and editing (it needs staleness checks and diffs), and a restricted command tool for running things.

### Size outputs for a context window

Every tool result stays in the conversation for the rest of the run (chapter 9). A tool that returns 50,000 lines of log output has spent a large part of the context window on one call, and the cost is paid again on every later turn. Tools should return what's useful, bounded: the first N matches with a count of the rest, a window of lines around a location, the tail of a test run where the failure summary is. And tell the model when output was cut, so it knows to narrow the request.

### Make wrong use hard

Borrow a manufacturing idea: design so mistakes can't happen, rather than relying on care. For agents:

- **Edits by exact replacement, not by line number.** Line numbers shift after every edit; an exact `old` string either matches once or the edit fails.
- **Refuse ambiguous edits.** If `old` appears twice, fail and say so, rather than guessing which.
- **Refuse stale edits.** If the file changed since the agent last read it, fail and ask it to read again.
- **Separate creating from overwriting.** A `write_file` that only creates new files can't destroy an existing one.
- **One root for all paths**, resolved and checked on every call, **before** anything is done with them.

## 3. The Interface

### Your own tools

As in chapter 9: a name, a description and an `input_schema` derived from the argument type, with `"strict": true` for guaranteed-valid arguments. Write the description for a reader who has never seen your codebase. Here's what `tern` sends for its search tool:

```json
{
  "name": "search_code",
  "description": "Search the repository's text files for a regular expression and return matching lines as path:line: text. Returns at most 50 matches; if there are more, it says how many and you should narrow the pattern or the path. Use this to find where something is defined or used before reading files.",
  "input_schema": {
    "type": "object",
    "properties": {
      "pattern": {"type": "string", "description": "Regular expression (Rust regex syntax: no lookaround or backreferences), e.g. \"fn parse_header\\\\b\""},
      "path": {"type": "string", "description": "Directory or file to search, relative to the repository root; \".\" for everything"}
    },
    "required": ["pattern", "path"],
    "additionalProperties": false
  },
  "strict": true
}
```

Note the regex dialect in the `pattern` description. A model's default idea of "regular expression" is close to PCRE or Python's `re`, which support lookaround (`(?<=fn )parse`). The `regex` crate deliberately doesn't (it guarantees linear-time matching, which lookaround and backreferences would break), so a model that isn't told will sometimes write a pattern that fails. The description says so up front; the error message (section 9) says so again if it's ignored.

### Provider-defined tools

The API also offers tools whose schemas are built into the model: a **bash** tool and a **text editor** tool. You declare them by type and name only, and the model already knows how to use them well:

```json
"tools": [
  {"type": "bash_20250124", "name": "bash"},
  {"type": "text_editor_20250728", "name": "str_replace_based_edit_tool"}
]
```

They're still **executed by your code**: the model sends a `tool_use` with, for bash, `{"command": "..."}` (or `{"restart": true}`), and for the editor, a `command` of `view`, `create`, `str_replace` or `insert` with a `path` and the relevant text. Your harness implements each one, with the same confinement and checks as your own tools. Nothing about "provider-defined" means "safe": the provider defines the interface; the sandbox is yours (chapter 15). (Our `ToolDefinition` struct only describes custom tools; sending these needs `Request::tools` to hold an enum of the two shapes, which is exercise 3.)

The text editor's design is a useful reference: viewing with an optional line range, creating, replacing an exact string that must occur exactly once, and inserting after a line. It's the shape this chapter's own tools follow.

## 4. Small Example

Two versions of the same tool. The first is what people write first:

```rust
async fn grep_v1(pattern: &str) -> String {
    let out = tokio::process::Command::new("grep").args(["-rn", pattern, "."]).output().await;
    match out {
        Ok(o) if !o.stdout.is_empty() => String::from_utf8_lossy(&o.stdout).into_owned(),
        _ => "Error".into(),
    }
}
```

Every problem from section 2 is here. Output is unbounded: a common pattern in a large repository returns megabytes. "Error" is returned both for "no matches" and for an invalid pattern, and the model can't tell them apart. It searches `.git`, `target/` and binary files. And the pattern goes to `grep`, whose regex dialect is neither the model's default nor anything the description promised.

The second version is `tern`'s `search_code`, in section 5: bounded output with the truncation stated, distinct messages for an invalid pattern and for no matches, noise directories and binary files skipped, long lines clipped, and the dialect the description promises. Each is a small decision; together they're the difference between a tool the agent uses well and one it fights.

## 5. Build and Run

`tern` gets the tools to fix things:

```console
$ tern fix parser      # now it can edit, and verify its edit by running the tests
```

The agent's system prompt changes to match: it can edit now, and should run the tests after editing to check its fix.

### Shared state: what the agent has read

For the first time, tools share state. The harness keeps, per session, a content hash of every file the agent has read, as of the moment it read it. That's what makes safe edits possible, and both `read_file` and `edit_file` need it:

<!-- check: in workspace.rs -->
```rust
/// What the agent has seen: a content hash per file, at the moment it last read or wrote it.
#[derive(Clone, Default)]
pub struct Versions(Arc<Mutex<HashMap<PathBuf, [u8; 32]>>>);

impl Versions {
    fn record(&self, path: &Path, bytes: &[u8]) {
        let digest = Sha256::digest(bytes).into();
        self.0.lock().expect("versions lock").insert(path.to_path_buf(), digest);
    }

    fn known(&self, path: &Path) -> Option<[u8; 32]> {
        self.0.lock().expect("versions lock").get(path).copied()
    }
}

fn failed(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

/// Write via a temporary file and rename, so a crash mid-write can't leave half a file.
async fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let tmp = path.with_extension("tern-tmp");
    tokio::fs::write(&tmp, bytes).await.map_err(|e| failed(format!("write failed: {e}")))?;
    tokio::fs::rename(&tmp, path).await.map_err(|e| failed(format!("write failed: {e}")))
}
```

`Versions` is an `Arc<Mutex<…>>` behind a newtype: cloning it gives each tool a handle to the same map, and the methods keep the locking in one place. It's a `std::sync::Mutex`, not tokio's, which is right here because the lock is held for a single `HashMap` operation and never across an `.await`; chapter 9's exercise 5 showed what the compiler says if you try. A `tokio::sync::Mutex` is for the rarer case where you must hold a lock while waiting on something.

`write_atomic` writes to a temporary file next to the target and renames it into place. On the same filesystem, `rename` replaces the file in one step, so a crash or a full disk mid-write leaves either the old file or the new one, never half of the new one.

### Reading with ranges, and remembering what was read

<!-- check: in workspace.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadArgs {
    /// File path relative to the repository root
    pub path: String,
    /// First line to show (1-based); 1 for the start
    pub start: u32,
    /// Last line to show; null for the end of the file
    pub end: Option<u32>,
}

pub struct ReadFile {
    pub repo: PathBuf,
    pub versions: Versions,
    pub max_lines: usize,
}

impl TypedTool for ReadFile {
    type Args = ReadArgs;
    const NAME: &'static str = "read_file";
    const DESCRIPTION: &'static str = "Read part or all of a text file, with line numbers. \
        Shows at most 400 lines per call; if the file is longer, the result says where to continue.";

    async fn run(&self, a: ReadArgs) -> Result<String, ToolError> {
        let path = safe_path(&self.repo, &a.path)?;
        let bytes = tokio::fs::read(&path).await.map_err(|_| failed(format!("Not a readable file: {}", a.path)))?;
        self.versions.record(&path, &bytes); // the version the agent now knows
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().collect();
        let start = (a.start.max(1) as usize).min(lines.len().max(1));
        let last = a.end.map_or(lines.len(), |e| e as usize).min(lines.len()).min(start + self.max_lines - 1);
        let mut out: String = (start..=last).map(|i| format!("{i:5} {}\n", lines[i - 1])).collect();
        if last < lines.len() && a.end.is_none() {
            out += &format!("... file continues to line {}; read again with start={}.\n", lines.len(), last + 1);
        }
        Ok(out)
    }
}
```

The version is recorded from the same bytes that are shown, so "the version the agent knows" is exactly what it was given. `start` and `end` are plain integers in the schema (`end` nullable), and the tool clamps them rather than erroring on a range past the end: "show me lines 400 to 600" of a 450-line file is a reasonable request.

### Editing by exact replacement, with a staleness check

<!-- check: in workspace.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditArgs {
    /// File path relative to the repository root
    pub path: String,
    /// Exact text to replace, copied from the file, including indentation. Must occur exactly once.
    pub old: String,
    /// Replacement text
    pub new: String,
}

pub struct EditFile {
    pub repo: PathBuf,
    pub versions: Versions,
}

impl TypedTool for EditFile {
    type Args = EditArgs;
    const NAME: &'static str = "edit_file";
    const DESCRIPTION: &'static str = "Replace one exact occurrence of text in a file you have read. \
        `old` must be copied exactly from the file and occur exactly once; include surrounding lines \
        to make it unique. Fails if the file changed since you last read it.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: EditArgs) -> Result<String, ToolError> {
        let path = safe_path(&self.repo, &a.path)
            .map_err(|_| failed(format!("No such file: {}. Use write_file to create a new file.", a.path)))?;
        let known = self.versions.known(&path).ok_or_else(|| failed(format!("Read {} before editing it.", a.path)))?;
        let bytes = tokio::fs::read(&path).await.map_err(|e| failed(e.to_string()))?;
        let current: [u8; 32] = Sha256::digest(&bytes).into();
        if current != known {
            return Err(failed(format!("{} has changed since you last read it. Read it again, then edit.", a.path)));
        }
        let text = String::from_utf8(bytes).map_err(|_| failed(format!("{} is not UTF-8 text.", a.path)))?;
        let count = text.matches(&a.old).count();
        if count == 0 {
            return Err(failed("The old text was not found. Copy it exactly from the file, including whitespace."));
        }
        if count > 1 {
            return Err(failed(format!("The old text occurs {count} times. Include more surrounding lines so it is unique.")));
        }
        let at = text.find(&a.old).expect("counted once");
        let updated = text.replacen(&a.old, &a.new, 1);
        write_atomic(&path, updated.as_bytes()).await?;
        self.versions.record(&path, updated.as_bytes()); // the agent knows the new version: it wrote it
        let line = text[..at].matches('\n').count() + 1;
        Ok(format!("Edited {} at line {line}.", a.path))
    }
}
```

![An edit planned on an old version is refused; the agent re-reads first](../diagrams/ch10-staleness.svg)

Look at what each check prevents:

- **Must have read the file:** the agent can't edit code it hasn't seen, based on a guess about what's there.
- **Must not have changed since:** if the user (or a build that regenerates files, or another agent) changed the file after the agent read it, the edit is refused instead of overwriting their work with a change based on an old version.
- **Must match exactly once:** no edits to the wrong occurrence of a common line.
- **Errors say what to do next:** read again, copy exactly, include more context, use `write_file`.

The hash is computed from the bytes the edit is applied to, read once, rather than checking the file and then reading it again; the window between the check and the write is as small as one function can make it. After a successful edit, the stored version is updated, because the agent knows exactly what the file now contains: it just wrote it. The reference crate's test walks the rules in order, on a small file with `return None;` in two functions:

```text
edit_file {"old":"return None;",…}                → error: Read src/parser.rs before editing it.
read_file {"start":1,"end":null}                  → ok
edit_file {"old":"return None;",…}                → error: The old text occurs 2 times. Include more surrounding lines so it is unique.
edit_file {"old":"return Nothing;",…}             → error: The old text was not found. Copy it exactly from the file, including whitespace.
  (the test appends a line to the file, as a user saving a change would)
edit_file {"old":"        return None;\n    }\n    raw",…}  → error: src/parser.rs has changed since you last read it. Read it again, then edit.
read_file {"start":1,"end":3}                     → ok
edit_file {"old":"        return None;\n    }\n    raw",…}  → ok: Edited src/parser.rs at line 3.
edit_file {"old":"fn other()",…}                  → ok: Edited src/parser.rs at line 8.
```

(Arguments abbreviated.) The last edit succeeds without another read, because the tool's own edit updated the version it knows. And the user's appended line is still in the file at the end; the test asserts it.

### Creating files

<!-- check: in workspace.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WriteArgs {
    /// New file path relative to the repository root
    pub path: String,
    pub content: String,
}

pub struct WriteFile {
    pub repo: PathBuf,
    pub versions: Versions,
}

impl TypedTool for WriteFile {
    type Args = WriteArgs;
    const NAME: &'static str = "write_file";
    const DESCRIPTION: &'static str = "Create a new file. Fails if the file already exists; use edit_file to change it.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: WriteArgs) -> Result<String, ToolError> {
        let relative = Path::new(&a.path);
        // Check before acting: refuse `..` and absolute paths before creating any directory.
        if !relative.components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            return Err(failed("Use a plain relative path, without .. or a leading /."));
        }
        let root = self.repo.canonicalize().map_err(|e| failed(e.to_string()))?;
        let path = root.join(relative);
        let parent = path.parent().ok_or_else(|| failed("The path must name a file."))?;
        tokio::fs::create_dir_all(parent).await.map_err(|e| failed(e.to_string()))?;
        let real_parent = parent.canonicalize().map_err(|e| failed(e.to_string()))?;
        if !real_parent.starts_with(&root) {
            return Err(failed(format!("{} is outside the repository", a.path))); // a symlinked directory
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true) // fails if it exists: no window between checking and creating
            .open(&path)
            .await
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => failed(format!("{} already exists. Use edit_file to change it.", a.path)),
                _ => failed(e.to_string()),
            })?;
        tokio::io::AsyncWriteExt::write_all(&mut file, a.content.as_bytes()).await.map_err(|e| failed(e.to_string()))?;
        self.versions.record(&path, a.content.as_bytes());
        Ok(format!("Created {} ({} lines).", a.path, a.content.lines().count()))
    }
}
```

Two details make "create, never overwrite" a guarantee rather than a hope. `create_new(true)` asks the operating system to fail if the file exists, in the same call that creates it, so there's no gap between "check it doesn't exist" and "create it" for another process to fill. And the path is checked *before* anything is created, which is the subject of section 9's first experiment: the first version of this tool got that order wrong.

### Searching

<!-- check: in workspace.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SearchArgs {
    /// Regular expression (Rust regex syntax: no lookaround or backreferences), e.g. "fn parse_header\\b"
    pub pattern: String,
    /// Directory or file to search, relative to the repository root; "." for everything
    pub path: String,
}

pub struct SearchCode {
    pub repo: PathBuf,
    pub max_matches: usize,
}

const SKIP: &[&str] = &[".git", "target", "node_modules", ".venv"];

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if p.is_dir() {
            if !SKIP.contains(&name.as_str()) {
                walk(&p, out);
            }
        } else {
            out.push(p);
        }
    }
}

impl TypedTool for SearchCode {
    type Args = SearchArgs;
    const NAME: &'static str = "search_code";
    const DESCRIPTION: &'static str = "Search the repository's text files for a regular expression and return \
        matching lines as path:line: text. Returns at most 50 matches; if there are more, it says how many and \
        you should narrow the pattern or the path. Use this to find where something is defined or used before \
        reading files.";

    async fn run(&self, a: SearchArgs) -> Result<String, ToolError> {
        let rx = regex::Regex::new(&a.pattern).map_err(|e| failed(format!("Invalid regular expression: {e}")))?;
        let base = safe_path(&self.repo, &a.path)?;
        let root = self.repo.canonicalize().map_err(|e| failed(e.to_string()))?;
        let max = self.max_matches;
        // Walking and reading files is blocking work: run it off the async threads.
        let (matches, total) = tokio::task::spawn_blocking(move || {
            let mut files = Vec::new();
            if base.is_file() { files.push(base) } else { walk(&base, &mut files) }
            let (mut matches, mut total) = (Vec::new(), 0usize);
            for f in files {
                let Ok(text) = std::fs::read_to_string(&f) else { continue }; // binary or unreadable
                let rel = f.strip_prefix(&root).unwrap_or(&f).display().to_string();
                for (n, line) in text.lines().enumerate() {
                    if rx.is_match(line) {
                        total += 1;
                        if matches.len() < max {
                            let clipped: String = line.trim().chars().take(200).collect();
                            matches.push(format!("{rel}:{}: {clipped}", n + 1));
                        }
                    }
                }
            }
            (matches, total)
        })
        .await
        .map_err(|e| failed(format!("search failed: {e}")))?;
        if matches.is_empty() {
            return Ok(format!("No matches for {:?} in {}.", a.pattern, a.path));
        }
        let more = if total > max {
            format!("\n... {} more matches not shown; narrow the pattern or path.", total - max)
        } else {
            String::new()
        };
        Ok(matches.join("\n") + &more)
    }
}
```

Walking a directory tree and reading thousands of files is blocking work. Done directly inside an `async fn`, it would occupy one of the runtime's worker threads for the whole search, starving every other task scheduled there. `tokio::task::spawn_blocking` moves it to a thread pool meant for blocking calls, and the `move` closure takes ownership of what it needs (the compiled regex, the paths), because, like `tokio::spawn`, the closure must be `'static`. The walk is sorted, so results come back in a stable order and the same search gives the same answer twice.

### Running commands, narrowly

The agent needs to build, test and lint. It doesn't need an arbitrary shell. An allowlist of `cargo` subcommands, run without a shell, with a timeout and bounded output:

<!-- check: in workspace.rs -->
```rust
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CommandArgs {
    /// A cargo command line: cargo test, check, clippy, build or fmt, with their usual arguments
    pub command: String,
}

pub struct RunCommand {
    pub repo: PathBuf,
    pub timeout: Duration,
}

const ALLOWED: &[&str] = &["test", "check", "clippy", "build", "fmt"];

impl TypedTool for RunCommand {
    type Args = CommandArgs;
    const NAME: &'static str = "run_command";
    const DESCRIPTION: &'static str = "Run a cargo command in the repository: cargo test, check, clippy, build \
        or fmt. Returns the exit code and the end of the output. No shell: pipes, redirects and && don't work.";
    const READ_ONLY: bool = false; // builds write to target/, and tests run arbitrary code

    async fn run(&self, a: CommandArgs) -> Result<String, ToolError> {
        let argv = shlex::split(&a.command).ok_or_else(|| failed("Could not parse the command (unbalanced quotes?)."))?;
        match argv.as_slice() {
            [program, sub, ..] if program == "cargo" && ALLOWED.contains(&sub.as_str()) => {}
            _ => return Err(failed(format!("Only these can be run: cargo {}.", ALLOWED.join(", cargo ")))),
        }
        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..]).current_dir(&self.repo).kill_on_drop(true);
        let out = tokio::time::timeout(self.timeout, cmd.output())
            .await
            .map_err(|_| failed(format!("Command timed out after {:?}.", self.timeout)))?
            .map_err(|e| failed(format!("could not run {}: {e}", argv[0])))?;
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        let total = text.chars().count();
        let tail: String = text.chars().skip(total.saturating_sub(6000)).collect();
        let note = if total > 6000 { format!("[output clipped to the last 6000 of {total} characters]\n") } else { String::new() };
        Ok(format!("exit code {}\n{note}{tail}", out.status.code().unwrap_or(-1)))
    }
}
```

`shlex::split` turns the command line into arguments the way a POSIX shell would, quotes and all, and the arguments go straight to the program: `;`, `&&`, backticks and `$(...)` are just characters in an argument. "`cargo test; rm -rf /`" splits into `["cargo", "test;", "rm", "-rf", "/"]`, and `test;` isn't an allowed subcommand. That's a real guarantee. It's not a sandbox: `cargo build` runs the repository's `build.rs` and procedural macros, and `cargo test` runs its tests, all of which can do anything your user account can. `RunCommand` is marked as not read-only for that reason, and for a duller one: builds write to `target/`, and two `cargo` processes contend for the same lock. Chapter 15 contains what this can't.

### Ordering: read-only in parallel, changes in sequence

Chapter 9's loop ran a turn's calls concurrently only if all of them were read-only. With editing tools, mixed turns become common, and the scheduling moves into its own function:

<!-- check: in agent.rs -->
```rust
/// Read-only calls run concurrently first; the rest run one at a time, in the order requested.
/// Results come back in request order either way.
pub async fn run_turn(tools: &[Box<dyn Tool>], calls: &[(String, String, serde_json::Value)]) -> Vec<ContentBlock> {
    let read_only = |name: &str| tools.iter().any(|t| t.name() == name && t.read_only());
    let mut results: Vec<Option<ContentBlock>> = vec![None; calls.len()];
    let parallel = calls.iter().enumerate().filter(|(_, (_, name, _))| read_only(name));
    let done = futures::future::join_all(parallel.map(|(i, (id, name, input))| async move {
        (i, dispatch(tools, id, name, input).await)
    }))
    .await;
    for (i, result) in done {
        results[i] = Some(result);
    }
    for (i, (id, name, input)) in calls.iter().enumerate() {
        if !read_only(name) {
            results[i] = Some(dispatch(tools, id, name, input).await);
        }
    }
    results.into_iter().map(|r| r.expect("every call has a result")).collect()
}
```

The read-only calls run first, concurrently. Then the mutating ones run one by one in the order the model listed them. If the model asked to edit a file and read it in the same turn, the read sees the old version, which is consistent with what the model knew when it asked. The reference crate checks exactly that: a turn of `[edit_file renaming fn other, read_file line 8]` returns `t1: Edited src/parser.rs at line 8.` and `t2: 8 fn other() -> Option<u32> {`. Results go back in request order either way, matched to their ids.

**Try it.** Rerun the injected-bug experiment from chapter 9, now with editing. What to look for: does the agent run the tests after editing, to check its fix? How often does an edit fail, and with which error? Does it recover from "occurs 2 times" by including more context? Then, while the agent is running, edit the same file yourself in your editor: does the staleness check refuse its next edit and make it re-read?

## 6. What the Model Saw

On every turn, the model saw six tool definitions before anything else: names, descriptions and schemas. That's a few thousand tokens per request, re-sent on every turn (the prompt cache in chapter 11 makes that cheap). More tools would mean more tokens and more choices to weigh on every turn, which is a reason to keep the set small and each tool's purpose distinct.

It also saw every result and every error. The error messages matter as much as the descriptions, because they arrive exactly when the model is deciding what to do next. An illustrative exchange:

```text
tool_use     edit_file {"path": "src/parser.rs", "old": "        return None;", "new": "        return Some(Header::default());"}
tool_result  [error] The old text occurs 3 times. Include more surrounding lines so it is unique.
tool_use     edit_file {"path": "src/parser.rs", "old": "    if raw.is_empty() {\n        return None;", "new": "    if raw.is_empty() {\n        return Some(Header::default());"}
tool_result  Edited src/parser.rs at line 57.
```

One failed call, and a precise error, turned an ambiguous edit into a correct one. Without the uniqueness check, the first call would have silently changed whichever `return None;` came first in the file.

## 7. What the Code Guarantees

**Guaranteed by the tools:**

- **No edit is based on a version of a file the agent hasn't read**, or on a version that has since changed.
- **Every edit changes exactly one occurrence** of text that occurred exactly once, and is written atomically.
- **`write_file` never overwrites an existing file**, enforced by the operating system in the same call that creates it.
- **Every path is inside the repository**, after resolving symlinks and `..`, and is checked before any directory is created.
- **Every tool's output is bounded**, and truncation is always stated.
- **Commands are restricted to an allowlist, run without a shell, time-limited, and killed when they time out.**
- **Blocking work runs off the async threads.**
- **Mutating calls run one at a time, in the order requested**; results always return in request order.

**Not guaranteed: the model only usually does it.**

- **That an edit is correct.** It applies cleanly; whether it fixes the bug is the test's job and, ultimately, the eval's.
- **That the agent runs the tests after editing.** The prompt asks; chapter 13 makes verification part of finishing.
- **That allowed commands are harmless.** `cargo build` and `cargo test` run arbitrary code from the repository. The allowlist limits which programs, not what they do (chapter 15).
- **That the agent chooses the right tool**, such as searching before reading whole files.

## 8. Observe

**Track errors per tool, by message.** For each tool, the share of calls that return an error, broken down by error type. What to look for: a high rate of "old text was not found" (the model isn't copying exactly; maybe it's working from memory of an earlier read), "occurs N times" (descriptions should push for more context), "changed since you last read it" (something else is modifying files during runs), or "Invalid regular expression" (the dialect note isn't landing).

**Measure output size per tool.** Record the length of every result. The tools whose outputs dominate the context are where truncation limits and better defaults pay off most.

**Look at call sequences.** Common, healthy sequences look like search → read → edit → run tests. Unhealthy ones: reading the same file repeatedly, editing without reading, never running the tests. Each suggests a change to a description, an error message or the system prompt.

## 9. Break It

### Act before checking

The first version of `WriteFile` created the parent directory, then checked that the resulting path was inside the repository:

```rust,ignore
let parent = root.join(relative.parent().unwrap_or(Path::new("")));
tokio::fs::create_dir_all(&parent).await?;          // acts on the model's path...
let dir = safe_path(&root, /* parent, relative to root */)?;  // ...then checks it
```

The check worked: a path like `../../tern-escape/x.rs` was refused, and no file was written. But by then `create_dir_all` had already created `tern-escape/` two levels above the repository. Nothing failed; a directory appeared somewhere it shouldn't, and the error message said the request had been refused. A reproduction in the reference crate, with the repository at `tern-oldwrite/a/repo`, prints:

```text
refused: true; escape dir exists afterwards: true (…/T/tern-oldwrite/tern-escape)
```

It's the kind of bug that tests of "is the request refused?" pass, because it is.

The fix is ordering, and a rule worth applying to every tool: **check the model's input before doing anything with it, including anything that looks harmless.** The current version rejects any path with a `..`, a root or a prefix component before touching the filesystem, creates directories only under the repository root, and then canonicalizes the parent to catch the remaining escape route, a symlinked directory. In the test, `../../tern-escape/x.rs` now gets `Use a plain relative path, without .. or a leading /.` and nothing is created.

### Edit without a staleness check

Remove the version check from `EditFile`. Start a run, and once the agent has read `parser.rs`, fix the bug yourself, your own way, in your editor, and save. What to look for: the agent's next edit was planned against the version it read. If its `old` text still occurs, the edit lands on top of your change, leaving the function with both fixes or a broken mix of them. If it doesn't, the agent gets "not found" with no idea why, and tries again from memory. With the check, it's told the file changed and re-reads it first. Tools that write a whole file back from an earlier read, a common design, are worse still: they silently erase everything changed in between. This is the most common way coding agents destroy a user's work, and one hash comparison prevents it.

### Ask for lookbehind

Don't mention the dialect in `search_code`'s description, and ask the agent to "find where `parse` is called as a method". A model reaching for PCRE habits may write `(?<=\.)parse\(`. The `regex` crate refuses it:

```text
regex parse error:
    (?<=fn )parse
    ^^^^
error: look-around, including look-ahead and look-behind, is not supported
```

(That's the reference crate's test pattern.) The error is good, so the agent usually recovers on its next call, at the cost of a turn. Put the dialect in the description and most of those turns never happen. Every mismatch between what a model assumes and what a tool accepts costs a turn until a description or an error closes it.

### Return everything

Change `SearchCode`'s `max_matches` to `usize::MAX`, then ask the agent to "find every use of `self`". What to look for: one tool result of tens of thousands of lines, a jump in input tokens on every subsequent turn, and an agent that reasons more poorly afterwards because its context is full of noise.

### Write a vague description

Change `EditFile`'s description to "Edit a file." and remove the doc comments on `EditArgs`. What to look for: more failed edits. The model may try line numbers, or paraphrase the old text, or put the whole new file in `new`. The schema still validates; the misuse is semantic, and only the description prevented it.

### Block instead of allow

Replace the allowlist with a blocklist (`rm`, `curl`, `wget` refused; everything else allowed) and run commands through `sh -c`. Then ask the agent to "clean up the build directory". What to look for: `find . -name build -exec rm -rf {} +`, or `cargo clean` followed by something creative, or a one-line `python3 -c "import shutil; shutil.rmtree('build')"`. A blocklist lists the dangerous things you thought of. An allowlist lists the things you need.

## 10. Improve It

**Iterate on tools with evals.** Tool descriptions and error messages are prompts, and they're tuned the same way: change one, run the agent eval (chapters 8 and 21), compare. A one-sentence change to `edit_file`'s description can move edit success rates noticeably.

**Return diffs, not just confirmations.** Have `edit_file` return a small unified diff of the change. The model sees exactly what it did; a human watching sees it too (chapter 17 uses this for approvals).

**Make side effects idempotent.** For tools that act outside the repository (opening a pull request, posting a comment), require an idempotency key derived from the task and action, and record completed actions, so a retried step (chapter 5) doesn't do it twice.

**Offer a dry run.** For risky tools, a `dry_run: bool` argument that reports what would change without changing it gives the model (and a reviewer) a way to look before leaping.

**Consolidate before you add.** Each new tool costs tokens on every turn and adds a choice to every decision. Before adding one, check whether an existing tool with a new argument would do. When the set gets large anyway, chapter 11 covers loading tool definitions on demand.

## 11. Exercises

1. Add a `pattern` argument (a glob, with the `globset` crate or a simple `*` matcher) to `list_files`, with bounded output. What should it return for a directory with 10,000 files?
2. Make `edit_file` return a unified diff of its change (the `similar` crate's `TextDiff` does this), limited to a few lines of context. Does the agent behave differently when it sees diffs?
3. Change `Request::tools` to a `Vec<ToolSpec>`, where `ToolSpec` is an untagged enum of a custom `ToolDefinition` and a provider tool (`{"type": …, "name": …}`). Then implement the provider-defined text editor tool (`str_replace_based_edit_tool`) as a dispatcher over `ReadFile`, `EditFile`, `WriteFile` and an `insert` command, with the same staleness checks. Compare agent behaviour with your custom tools versus the provider-defined one.
4. Write the unit tests from section 5 for your `edit_file` with no model: not read yet, two matches, zero matches, stale, success, and success again after its own edit. Then a test that a user's concurrent change survives a refused edit.
5. `edit_file` still has a window between reading the file and renaming the new version into place. Close it as far as you can: check the hash again immediately before the rename, and think about what a lock file would and wouldn't add. Is a perfect guarantee possible without the editor's cooperation?
6. Design a `git` tool for `tern` that allows `status`, `diff` and `log` but not `push`, `reset` or `checkout`. Should it be one tool with a `subcommand` enum (a Rust enum, so the schema lists exactly the allowed values), or three tools? Argue both sides.

## 12. Checkpoint

You should now be able to answer these:

- What are the four things the model knows about a tool, and why does each matter?
- When should an action be a dedicated tool instead of a bash command?
- Why should tool output be bounded, and what should a tool say when it truncates?
- What does `edit_file`'s staleness check prevent, how does it work, and why is the hash computed from the bytes being edited?
- What does `create_new(true)` guarantee that checking `exists()` first doesn't?
- Why does `search_code` use `spawn_blocking`, and why does its description mention the regex dialect?
- Why does `run_command` use an allowlist and no shell, and what does that still not protect against?
- What was wrong with the first `write_file`, and what's the general rule?

Next, [chapter 11](11-context-engineering.md) deals with what all these tool calls do to the context window over a long run: what to keep, what to drop, and how to keep the parts that never change cheap.
