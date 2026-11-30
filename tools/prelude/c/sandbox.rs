//! A sandbox for the commands the agent runs: limits enforced by the system, not the model.
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct ExecResult {
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
}

/// What `tern` needs from a sandbox. A container here; a VM or a fake elsewhere.
pub trait Sandbox: Send + Sync {
    fn workspace(&self) -> &Path;
    fn exec(&self, argv: &[&str], timeout: Duration) -> impl Future<Output = std::io::Result<ExecResult>> + Send;
}

pub const SANDBOX_FLAGS: &[&str] = &[
    "--init",                       // a real PID 1 that reaps orphaned processes
    "--network", "none",            // no interfaces but loopback
    "--read-only",                  // the image's filesystem can't be written
    "--tmpfs", "/tmp:rw,exec,size=512m", // scratch space that vanishes with the container
    "--user", "1000:1000",          // not root
    "--cap-drop", "ALL",            // no capabilities
    "--security-opt", "no-new-privileges",
    "--pids-limit", "256",          // no fork bombs
    "--memory", "2g",
    "--cpus", "2",
];

pub struct DockerSandbox {
    workspace: PathBuf,
    name: String,
    closed: bool,
}

impl DockerSandbox {
    pub async fn start(workspace: &Path, image: &str) -> std::io::Result<Self> {
        let suffix: u64 = rand::random();
        let name = format!("tern-{suffix:016x}");
        let mount = format!("{}:/work", workspace.display());
        let out = Command::new("docker")
            .args(["run", "-d", "--name", &name])
            .args(SANDBOX_FLAGS)
            .args(["-v", &mount, "-w", "/work", "--env", "HOME=/tmp", "--env", "CARGO_HOME=/tmp/cargo"])
            .args([image, "sleep", "infinity"])
            .output()
            .await?;
        if !out.status.success() {
            return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
        }
        Ok(DockerSandbox { workspace: workspace.to_path_buf(), name, closed: false })
    }

    /// Remove the container. Call it; `Drop` is only the fallback.
    pub async fn close(mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.name]).output().await;
        self.closed = true;
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for DockerSandbox {
    fn drop(&mut self) {
        if !self.closed {
            // No async drop in Rust: start the removal and don't wait for it.
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", &self.name])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}

impl Sandbox for DockerSandbox {
    fn workspace(&self) -> &Path {
        &self.workspace
    }

    async fn exec(&self, argv: &[&str], timeout: Duration) -> std::io::Result<ExecResult> {
        let secs = timeout.as_secs().max(1).to_string();
        // The limit is enforced inside the container, so the process is killed there.
        let run = Command::new("docker")
            .args(["exec", &self.name, "timeout", "-s", "KILL", &secs])
            .args(argv)
            .kill_on_drop(true)
            .output();
        let out = match tokio::time::timeout(timeout + Duration::from_secs(15), run).await {
            Ok(out) => out?,
            Err(_) => return Ok(ExecResult { exit_code: -1, output: String::new(), timed_out: true }),
        };
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        let total = text.chars().count();
        let tail: String = text.chars().skip(total.saturating_sub(8_000)).collect();
        let code = out.status.code().unwrap_or(-1);
        Ok(ExecResult { exit_code: code, output: tail, timed_out: code == 124 || code == 137 })
    }
}

/// A working copy for one run: a git worktree at chapter 13's checkpoint, so the user's
/// tree is never touched until they apply the result.
pub async fn make_workspace(repo: &Path, scratch: &Path, run_id: &str) -> std::io::Result<PathBuf> {
    let base = crate::long::checkpoint(repo, scratch, run_id).await?;
    let ws = scratch.join(format!("work-{run_id}"));
    let out = Command::new("git")
        .args(["worktree", "add", "--detach"])
        .arg(&ws)
        .arg(&base)
        .current_dir(repo)
        .output()
        .await?;
    if !out.status.success() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    Ok(ws)
}

#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellArgs {
    /// A shell command, run in the repository's working copy inside an isolated container with no network access
    pub command: String,
}

pub struct RunShell<S> {
    pub sandbox: std::sync::Arc<S>,
}

impl<S: Sandbox + 'static> crate::tools::TypedTool for RunShell<S> {
    type Args = ShellArgs;
    const NAME: &'static str = "run_shell";
    const DESCRIPTION: &'static str = "Run a shell command in the repository's working copy, inside a container with \
        no network access and a read-only system. Dependencies are vendored: use cargo with --offline. \
        Commands are killed after 300 seconds.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: ShellArgs) -> Result<String, crate::tools::ToolError> {
        let r = self
            .sandbox
            .exec(&["sh", "-c", &a.command], Duration::from_secs(300))
            .await
            .map_err(|e| crate::tools::ToolError::Failed(format!("sandbox error: {e}")))?;
        if r.timed_out {
            return Err(crate::tools::ToolError::Failed("The command timed out after 300 seconds and was killed.".into()));
        }
        Ok(format!("exit code {}\n{}", r.exit_code, r.output))
    }
}
