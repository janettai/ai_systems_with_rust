//! Memory: a per-repository backend for the provider-defined memory tool, and run notes.
use crate::claude::ToolSpec;
use crate::tools::{Tool, ToolError, TypedTool};
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use std::path::{Component, Path, PathBuf};
use std::sync::LazyLock;

const VIRTUAL_ROOT: &str = "/memories";
const MAX_FILE_CHARS: usize = 8_000;
const MAX_FILES: usize = 50;

static SECRET: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)(api[_-]?key|secret|password|passwd|token)\s*[:=]\s*\S{8,}|sk-[A-Za-z0-9_-]{16,}|ghp_[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}",
    )
    .expect("the pattern is valid")
});

/// Credential-shaped text: the patterns memory refuses, reused for outbound checks (chapter 16).
pub fn looks_like_secret(text: &str) -> bool {
    SECRET.is_match(text)
}

/// Replace credential-shaped text before it's written anywhere (chapter 20's transcripts).
pub fn redact(text: &str) -> std::borrow::Cow<'_, str> {
    SECRET.replace_all(text, "[REDACTED]")
}

/// What the model sends to the memory tool, one variant per command.
#[derive(Debug, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum MemoryCommand {
    View { path: String, view_range: Option<[u32; 2]> },
    Create { path: String, file_text: String },
    StrReplace { path: String, old_str: String, new_str: String },
    Insert { path: String, insert_line: u32, insert_text: String },
    Delete { path: String },
    Rename { old_path: String, new_path: String },
}

fn failed(message: impl Into<String>) -> ToolError {
    ToolError::Failed(message.into())
}

/// Today's date as YYYY-MM-DD, from the system clock (civil-from-days, proleptic Gregorian).
pub fn today() -> String {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    civil(secs / 86_400)
}

pub fn civil(days_since_epoch: u64) -> String {
    let z = days_since_epoch as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub struct RepoMemory {
    root: PathBuf, // canonical: compare canonical paths with canonical paths
}

impl RepoMemory {
    pub fn open(root: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(root)?;
        Ok(RepoMemory { root: root.canonicalize()? })
    }

    /// Map /memories/... to a path under the root; refuse anything else.
    pub fn real_path(&self, virtual_path: &str) -> Result<PathBuf, ToolError> {
        let relative = virtual_path
            .strip_prefix(VIRTUAL_ROOT)
            .filter(|rest| rest.is_empty() || rest.starts_with('/'))
            .ok_or_else(|| failed(format!("Memory paths must start with {VIRTUAL_ROOT}")))?
            .trim_start_matches('/');
        if !Path::new(relative).components().all(|c| matches!(c, Component::Normal(_))) {
            return Err(failed(format!("{virtual_path} is outside the memory directory")));
        }
        let path = self.root.join(relative);
        // An existing path, or its parent, might be a symlink pointing elsewhere.
        let probe = if path.exists() { path.clone() } else { path.parent().map(Path::to_path_buf).unwrap_or_default() };
        if probe.exists() && !probe.canonicalize().map_err(|e| failed(e.to_string()))?.starts_with(&self.root) {
            return Err(failed(format!("{virtual_path} is outside the memory directory")));
        }
        Ok(path)
    }

    fn check_text(text: &str) -> Result<(), ToolError> {
        if SECRET.is_match(text) {
            return Err(failed("That looks like a credential. Secrets must never be stored in memory."));
        }
        if text.chars().count() > MAX_FILE_CHARS {
            return Err(failed(format!("Memory files are limited to {MAX_FILE_CHARS} characters. Summarize, or split by topic.")));
        }
        Ok(())
    }

    fn files(&self) -> Vec<PathBuf> {
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() { walk(&p, out) } else { out.push(p) }
            }
        }
        let mut out = Vec::new();
        walk(&self.root, &mut out);
        out.sort();
        out
    }

    fn virtual_name(&self, p: &Path) -> String {
        format!("{VIRTUAL_ROOT}/{}", p.strip_prefix(&self.root).unwrap_or(p).display())
    }

    pub fn execute(&self, command: MemoryCommand) -> Result<String, ToolError> {
        let io = |e: std::io::Error| failed(e.to_string());
        match command {
            MemoryCommand::View { path, view_range } => {
                let p = self.real_path(&path)?;
                if p.is_dir() {
                    let names: Vec<String> = self.files().iter().filter(|f| f.starts_with(&p)).map(|f| self.virtual_name(f)).collect();
                    return Ok(if names.is_empty() { "(no memories yet)".into() } else { names.join("\n") });
                }
                let text = std::fs::read_to_string(&p).map_err(|_| failed(format!("No such memory file: {path}")))?;
                let lines: Vec<&str> = text.lines().collect();
                let [start, end] = view_range.unwrap_or([1, lines.len() as u32]);
                let (start, end) = (start.max(1) as usize, (end as usize).min(lines.len()));
                Ok((start..=end).map(|i| format!("{i:4} {}\n", lines[i - 1])).collect())
            }
            MemoryCommand::Create { path, file_text } => {
                Self::check_text(&file_text)?;
                let p = self.real_path(&path)?;
                if !p.exists() && self.files().len() >= MAX_FILES {
                    return Err(failed(format!("Memory is limited to {MAX_FILES} files. Merge or delete old ones first.")));
                }
                std::fs::create_dir_all(p.parent().expect("under the root")).map_err(io)?;
                let stamp = format!("<!-- written by tern on {} -->\n", today());
                let body = file_text.strip_prefix(stamp.as_str()).unwrap_or(&file_text);
                std::fs::write(&p, format!("{stamp}{body}")).map_err(io)?;
                Ok(format!("Saved {path}."))
            }
            MemoryCommand::StrReplace { path, old_str, new_str } => {
                Self::check_text(&new_str)?;
                let p = self.real_path(&path)?;
                let text = std::fs::read_to_string(&p).map_err(|_| failed(format!("No such memory file: {path}")))?;
                if text.matches(&old_str).count() != 1 {
                    return Err(failed("old_str must occur exactly once in the file."));
                }
                let updated = text.replacen(&old_str, &new_str, 1);
                Self::check_text(&updated)?;
                std::fs::write(&p, updated).map_err(io)?;
                Ok(format!("Updated {path}."))
            }
            MemoryCommand::Insert { path, insert_line, insert_text } => {
                Self::check_text(&insert_text)?;
                let p = self.real_path(&path)?;
                let text = std::fs::read_to_string(&p).map_err(|_| failed(format!("No such memory file: {path}")))?;
                let mut lines: Vec<&str> = text.lines().collect();
                lines.insert((insert_line as usize).min(lines.len()), &insert_text);
                let updated = lines.join("\n") + "\n";
                Self::check_text(&updated)?;
                std::fs::write(&p, updated).map_err(io)?;
                Ok(format!("Inserted into {path}."))
            }
            MemoryCommand::Delete { path } => {
                let p = self.real_path(&path)?;
                if p == self.root {
                    return Err(failed("Refusing to delete the whole memory directory."));
                }
                if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) }
                    .map_err(|_| failed(format!("No such memory: {path}")))?;
                Ok(format!("Deleted {path}."))
            }
            MemoryCommand::Rename { old_path, new_path } => {
                let (src, dst) = (self.real_path(&old_path)?, self.real_path(&new_path)?);
                std::fs::create_dir_all(dst.parent().expect("under the root")).map_err(io)?;
                std::fs::rename(&src, &dst).map_err(|_| failed(format!("Could not rename {old_path}")))?;
                Ok(format!("Renamed {old_path} to {new_path}."))
            }
        }
    }
}

impl Tool for RepoMemory {
    fn definition(&self) -> ToolSpec {
        ToolSpec::Builtin { kind: "memory_20250818".into(), name: "memory".into() }
    }

    fn name(&self) -> &'static str {
        "memory"
    }

    fn read_only(&self) -> bool {
        false
    }

    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async move {
            let command = MemoryCommand::deserialize(input).map_err(|e| ToolError::InvalidArgs(e.to_string()))?;
            self.execute(command) // small, local file operations: fine to do inline
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoteArgs {
    /// Replace the notes with this text: the plan, progress, and anything learned so far
    pub text: String,
}

pub struct WriteNotes {
    pub run_dir: PathBuf,
}

impl TypedTool for WriteNotes {
    type Args = NoteArgs;
    const NAME: &'static str = "write_notes";
    const DESCRIPTION: &'static str = "Replace this run's notes. Keep the plan, what's done, what failed and \
        why, and what's next. Re-read them with read_notes after the conversation has been trimmed.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: NoteArgs) -> Result<String, ToolError> {
        if a.text.chars().count() > 6_000 {
            return Err(failed("Keep notes under 6,000 characters: summarize what's done, keep what's next."));
        }
        tokio::fs::create_dir_all(&self.run_dir).await.map_err(|e| failed(e.to_string()))?;
        tokio::fs::write(self.run_dir.join("notes.md"), a.text).await.map_err(|e| failed(e.to_string()))?;
        Ok("Notes saved.".into())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

pub struct ReadNotes {
    pub run_dir: PathBuf,
}

impl TypedTool for ReadNotes {
    type Args = NoArgs;
    const NAME: &'static str = "read_notes";
    const DESCRIPTION: &'static str = "Read this run's notes.";

    async fn run(&self, _: NoArgs) -> Result<String, ToolError> {
        match tokio::fs::read_to_string(self.run_dir.join("notes.md")).await {
            Ok(text) => Ok(text),
            Err(_) => Ok("(no notes yet)".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        for d in [0u64, 11_016, 19_723, 20_787] { println!("day {d} -> {}", civil(d)); }
        println!("today {}", today());
    }

    async fn run(m: &RepoMemory, input: serde_json::Value) -> String {
        match m.call(&input).await { Ok(s) => format!("ok: {}", s.lines().next().unwrap_or("")), Err(e) => format!("error: {e}") }
    }

    #[tokio::test]
    async fn backend() {
        let dir = std::env::temp_dir().join("tern-memory-test");
        let _ = std::fs::remove_dir_all(&dir);
        let m = RepoMemory::open(&dir.join("memories")).unwrap();
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memories"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"create","path":"/memories/testing.md","file_text":"Tests need DATABASE_URL=sqlite::memory: and the db fixture."})).await);
        println!("{}", run(&m, serde_json::json!({"command":"create","path":"/memories/env.md","file_text":"api_key = sk-live-0123456789abcdefXYZ"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"create","path":"/memories/db.md","file_text":"connect with postgres://admin:hunter2hunter2@db/prod"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memories/../../etc/hosts"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/etc/hosts"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memoriesX/a"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"delete","path":"/memories"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"frobnicate","path":"/memories"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memories/testing.md","view_range":null})).await);
        std::os::unix::fs::symlink("/etc", dir.join("memories/link")).unwrap();
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memories/link/hosts"})).await);
        println!("{}", run(&m, serde_json::json!({"command":"view","path":"/memories"})).await);
        // the root comparison bug: an uncanonicalized root under macOS's /var symlink
        let raw = dir.join("memories");
        let real = raw.canonicalize().unwrap();
        println!("root as given: {}\ncanonical:     {}\ncanonical starts_with given: {}", raw.display(), real.display(), real.starts_with(&raw));
    }
}
