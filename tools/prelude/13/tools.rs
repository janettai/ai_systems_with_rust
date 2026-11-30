//! Tools: typed for the people writing them, erased for the loop running them.
use crate::claude::{ToolDefinition, ToolSpec};
use futures::future::BoxFuture;
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::time::Duration;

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
    fn definition(&self) -> ToolSpec;
    fn name(&self) -> &'static str;
    fn read_only(&self) -> bool;
    fn call<'a>(&'a self, input: &'a serde_json::Value) -> BoxFuture<'a, Result<String, ToolError>>;
}

impl<T: TypedTool> Tool for T {
    fn definition(&self) -> ToolSpec {
        ToolSpec::Custom(ToolDefinition {
            name: T::NAME.into(),
            description: T::DESCRIPTION.into(),
            input_schema: crate::schema::output_schema::<T::Args>(),
            strict: true,
        })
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
