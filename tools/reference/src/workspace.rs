//! Tools that change things, and the session state that makes changing them safe.
use crate::tools::{ToolError, TypedTool, safe_path};
use schemars::JsonSchema;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Tool;

    fn repo(name: &str) -> PathBuf {
        let r = std::env::temp_dir().join(name);
        let _ = std::fs::remove_dir_all(&r);
        std::fs::create_dir_all(r.join("src")).unwrap();
        std::fs::write(r.join("src/parser.rs"), "fn parse(raw: &str) -> Option<u32> {\n    if raw.is_empty() {\n        return None;\n    }\n    raw.parse().ok()\n}\n\nfn other() -> Option<u32> {\n    return None;\n}\n").unwrap();
        r
    }

    async fn show(tool: &dyn Tool, input: serde_json::Value) {
        let r = tool.call(&input).await;
        let s = match r { Ok(s) => format!("ok: {s}"), Err(e) => format!("error: {e}") };
        println!("{} {} -> {}", tool.name(), input, s.lines().next().unwrap_or(""));
    }

    #[tokio::test]
    async fn edit_rules() {
        let r = repo("tern-ws-edit");
        let v = Versions::default();
        let read = ReadFile { repo: r.clone(), versions: v.clone(), max_lines: 400 };
        let edit = EditFile { repo: r.clone(), versions: v.clone() };
        let e = |old: &str, new: &str| serde_json::json!({"path": "src/parser.rs", "old": old, "new": new});
        show(&edit, e("return None;", "return Some(0);")).await; // not read yet
        show(&read, serde_json::json!({"path": "src/parser.rs", "start": 1, "end": null})).await;
        show(&edit, e("return None;", "return Some(0);")).await; // occurs twice
        show(&edit, e("return Nothing;", "x")).await; // not found
        let user = std::fs::read_to_string(r.join("src/parser.rs")).unwrap() + "// user edit\n";
        std::fs::write(r.join("src/parser.rs"), user).unwrap(); // the user saves a change
        show(&edit, e("        return None;\n    }\n    raw", "        return Some(0);\n    }\n    raw")).await; // stale
        show(&read, serde_json::json!({"path": "src/parser.rs", "start": 1, "end": 3})).await;
        show(&edit, e("        return None;\n    }\n    raw", "        return Some(0);\n    }\n    raw")).await; // unique: ok
        show(&edit, e("fn other()", "fn other2()")).await; // ok: our own edit updated the version
        assert!(std::fs::read_to_string(r.join("src/parser.rs")).unwrap().contains("// user edit"));
    }

    #[tokio::test]
    async fn write_and_run_and_search() {
        let r = repo("tern-ws-write");
        let v = Versions::default();
        let write = WriteFile { repo: r.clone(), versions: v.clone() };
        show(&write, serde_json::json!({"path": "src/parser.rs", "content": "x"})).await;
        show(&write, serde_json::json!({"path": "../../tern-escape/x.rs", "content": "x"})).await;
        show(&write, serde_json::json!({"path": "src/new/mod.rs", "content": "pub fn f() {}\n"})).await;
        let run = RunCommand { repo: r.clone(), timeout: Duration::from_secs(30) };
        show(&run, serde_json::json!({"command": "cargo test; rm -rf /"})).await;
        show(&run, serde_json::json!({"command": "rm -rf build"})).await;
        show(&run, serde_json::json!({"command": "cargo test \"unbalanced"})).await;
        let search = SearchCode { repo: r.clone(), max_matches: 1 };
        show(&search, serde_json::json!({"pattern": "return None", "path": "."})).await;
        show(&search, serde_json::json!({"pattern": "(?<=fn )parse", "path": "."})).await;
        show(&search, serde_json::json!({"pattern": "unicorn", "path": "src"})).await;
    }

    #[tokio::test]
    async fn turn_order() {
        let r = repo("tern-ws-order");
        let v = Versions::default();
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(ReadFile { repo: r.clone(), versions: v.clone(), max_lines: 400 }),
            Box::new(EditFile { repo: r.clone(), versions: v.clone() }),
        ];
        // read first so the edit is allowed
        let _ = tools[0].call(&serde_json::json!({"path":"src/parser.rs","start":1,"end":null})).await;
        let calls = vec![
            ("t1".to_string(), "edit_file".to_string(), serde_json::json!({"path":"src/parser.rs","old":"fn other()","new":"fn renamed()"})),
            ("t2".to_string(), "read_file".to_string(), serde_json::json!({"path":"src/parser.rs","start":8,"end":8})),
        ];
        for b in crate::agent::run_turn(&tools, &calls).await {
            if let crate::claude::ContentBlock::Known(crate::claude::Block::ToolResult { tool_use_id, content, .. }) = b {
                println!("{tool_use_id}: {}", content.trim());
            }
        }
    }
}
