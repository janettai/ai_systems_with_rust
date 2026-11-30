//! Long-horizon runs: a visible plan, checkpoints, verified finishing, stuck detection.
use crate::tools::{ToolError, TypedTool};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    Pending,
    InProgress,
    Done,
    Blocked,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanItem {
    pub text: String,
    pub status: PlanStatus,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanArgs {
    /// The whole plan, in order. Replace it each time; keep it short.
    pub items: Vec<PlanItem>,
}

pub struct UpdatePlan {
    pub run_dir: PathBuf,
}

impl TypedTool for UpdatePlan {
    type Args = PlanArgs;
    const NAME: &'static str = "update_plan";
    const DESCRIPTION: &'static str = "Replace your plan for this task: 1 to 12 items, at most one in_progress. \
        Update it when you learn something that changes what's next.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: PlanArgs) -> Result<String, ToolError> {
        if !(1..=12).contains(&a.items.len()) {
            return Err(ToolError::Failed("A plan has 1 to 12 items. Merge small steps.".into()));
        }
        if a.items.iter().filter(|i| i.status == PlanStatus::InProgress).count() > 1 {
            return Err(ToolError::Failed("Mark at most one item in_progress: the one you're working on now.".into()));
        }
        let rendered: String = a
            .items
            .iter()
            .map(|i| format!("[{}] {} ({:?})\n", if i.status == PlanStatus::Done { 'x' } else { ' ' }, i.text, i.status))
            .collect();
        tokio::fs::create_dir_all(&self.run_dir).await.map_err(|e| ToolError::Failed(e.to_string()))?;
        tokio::fs::write(self.run_dir.join("plan.md"), &rendered).await.map_err(|e| ToolError::Failed(e.to_string()))?;
        eprintln!("\nplan:\n{rendered}"); // visible to the person watching
        Ok("Plan updated.".into())
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishArgs {
    /// What you changed and why, for the person who asked
    pub summary: String,
}

/// The model's way of saying "done". The harness intercepts it and verifies before accepting.
pub struct Finish;

impl TypedTool for Finish {
    type Args = FinishArgs;
    const NAME: &'static str = "finish";
    const DESCRIPTION: &'static str = "Call this when the task is complete. The harness then runs the tests; \
        if they fail, you'll get the failures back and can keep working.";
    const READ_ONLY: bool = false;

    async fn run(&self, _: FinishArgs) -> Result<String, ToolError> {
        Err(ToolError::Failed("finish is handled by the harness".into())) // never reached
    }
}

/// Run git in `repo`, with a private index if given, and explicit diff prefixes.
async fn git(repo: &Path, index: Option<&Path>, args: &[&str]) -> std::io::Result<String> {
    let mut cmd = Command::new("git");
    cmd.arg("-c").arg("diff.mnemonicPrefix=false").args(args).current_dir(repo);
    if let Some(index) = index {
        cmd.env("GIT_INDEX_FILE", index); // never touch the user's staging area
    }
    let out = cmd.output().await?;
    if !out.status.success() {
        return Err(std::io::Error::other(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Snapshot the working tree (tracked, untracked, not ignored) as a commit on refs/tern/<run_id>,
/// without changing the working tree, the index, or any branch.
pub async fn checkpoint(repo: &Path, scratch: &Path, run_id: &str) -> std::io::Result<String> {
    let index = scratch.join(format!("index-{run_id}"));
    let _ = tokio::fs::remove_file(&index).await;
    git(repo, Some(&index), &["add", "-A"]).await?;
    let tree = git(repo, Some(&index), &["write-tree"]).await?;
    let message = format!("tern checkpoint {run_id}");
    let commit = git(repo, None, &["commit-tree", &tree, "-p", "HEAD", "-m", &message]).await?;
    git(repo, None, &["update-ref", &format!("refs/tern/{run_id}"), &commit]).await?;
    Ok(commit)
}

/// Everything the agent changed since the checkpoint, as one diff.
pub async fn changes_since(repo: &Path, scratch: &Path, commit: &str) -> std::io::Result<String> {
    let index = scratch.join("index-diff");
    let _ = tokio::fs::remove_file(&index).await;
    git(repo, Some(&index), &["add", "-A"]).await?;
    git(repo, Some(&index), &["diff", "--cached", "--no-color", "--src-prefix=a/", "--dst-prefix=b/", commit]).await
}

/// Put the working tree back exactly as it was at the checkpoint.
pub async fn restore(repo: &Path, scratch: &Path, commit: &str) -> std::io::Result<()> {
    let index = scratch.join("index-restore");
    let _ = tokio::fs::remove_file(&index).await;
    git(repo, Some(&index), &["add", "-A"]).await?;
    let added = git(repo, Some(&index), &["diff", "--cached", "--name-only", "--diff-filter=A", commit]).await?;
    for name in added.lines().filter(|l| !l.is_empty()) {
        tokio::fs::remove_file(repo.join(name)).await?; // only files the agent created
    }
    git(repo, None, &["restore", "--source", commit, "--worktree", "--", "."]).await?;
    Ok(())
}

async fn cargo_test(repo: &Path, filter: Option<&str>) -> std::io::Result<(bool, String)> {
    let mut cmd = Command::new("cargo");
    cmd.arg("test").arg("--quiet").current_dir(repo).kill_on_drop(true);
    if let Some(f) = filter {
        cmd.arg(f);
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(900), cmd.output())
        .await
        .map_err(|_| std::io::Error::other("tests timed out"))??;
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    let tail: String = text.chars().rev().take(2_000).collect::<Vec<_>>().into_iter().rev().collect();
    Ok((out.status.success(), tail))
}

/// The definition of done, checked by code. Empty means verified.
pub async fn verify(repo: &Path, scratch: &Path, target: &str, base: &str) -> std::io::Result<Vec<String>> {
    let mut problems = Vec::new();
    let (ok, out) = cargo_test(repo, Some(target)).await?;
    if !ok {
        problems.push(format!("The target test still fails:\n{out}"));
    }
    let (ok, out) = cargo_test(repo, None).await?;
    if !ok {
        problems.push(format!("Another test now fails:\n{out}"));
    }
    let diff = changes_since(repo, scratch, base).await?;
    let changed = diff.lines().filter(|l| (l.starts_with('+') || l.starts_with('-')) && !l.starts_with("+++") && !l.starts_with("---")).count();
    if diff.is_empty() {
        problems.push("No files were changed.".into());
    } else if changed > 400 {
        problems.push(format!("The change is {changed} lines. Keep the fix minimal, or explain why it can't be."));
    }
    Ok(problems)
}

/// Detects repetition and stagnation from the calls the model makes.
#[derive(Default)]
pub struct Progress {
    recent: VecDeque<(String, serde_json::Value)>,
    last_change_turn: u32, // a successful edit, write or plan update
}

impl Progress {
    pub fn observe(&mut self, turn: u32, calls: &[(String, serde_json::Value, bool)]) -> Option<String> {
        for (name, input, is_error) in calls {
            self.recent.push_back((name.clone(), input.clone()));
            if self.recent.len() > 12 {
                self.recent.pop_front();
            }
            let changes = matches!(name.as_str(), "edit_file" | "write_file" | "update_plan");
            if changes && !is_error {
                self.last_change_turn = turn;
            }
        }
        let n = self.recent.len();
        if n >= 3 && self.recent.range(n - 3..).all(|c| *c == self.recent[n - 1]) {
            return Some("You've made the same call three times in a row. Try a different approach.".into());
        }
        if turn.saturating_sub(self.last_change_turn) >= 10 {
            return Some("Ten turns without changing a file or updating the plan. Update the plan with what \
                you've learned, or use ask_user if you need information you can't find.".into());
        }
        None
    }
}

pub struct LongRun<'a> {
    pub client: &'a crate::claude::Client,
    pub tools: &'a [Box<dyn crate::tools::Tool>],
    pub repo: PathBuf,
    pub scratch: PathBuf, // outside the repository: private indexes, run files
    pub run_id: String,
    pub target: String, // the test filter that defines done
}

#[derive(Debug, Clone)]
pub struct LongLimits {
    pub max_turns: u32,
    pub max_cost: crate::pricing::Nanodollars,
    pub max_finish_attempts: u32,
}

#[derive(Debug)]
pub enum LongEnding {
    Done { diff: String },
    Stopped { why: String, report: String },
}

impl LongRun<'_> {
    /// Chapter 2's worst case: the counted input at full price plus max_tokens of output.
    async fn worst_case(&self, request: &crate::claude::Request) -> anyhow::Result<crate::pricing::Nanodollars> {
        let n = self.client.count_tokens(request).await?;
        let p = crate::pricing::price(&request.model).ok_or_else(|| anyhow::anyhow!("no price for {}", request.model))?;
        let usage = crate::claude::Usage { input_tokens: n, output_tokens: u64::from(request.max_tokens), ..Default::default() };
        Ok(crate::pricing::cost(p, &usage))
    }

    async fn report(&self, base: &str, why: &str) -> anyhow::Result<LongEnding> {
        let plan = tokio::fs::read_to_string(self.scratch.join("plan.md")).await.unwrap_or_else(|_| "(no plan)".into());
        let diff = changes_since(&self.repo, &self.scratch, base).await?;
        let files: Vec<&str> = diff.lines().filter_map(|l| l.strip_prefix("diff --git a/")).collect();
        let report = format!(
            "Stopped: {why}\n\nPlan:\n{plan}\nFiles changed: {}\nTo undo: git restore --source {base} --worktree -- . \
             (and delete files the run created)\n",
            if files.is_empty() { "none".to_string() } else { files.join(", ") }
        );
        Ok(LongEnding::Stopped { why: why.into(), report })
    }

    pub async fn run(&self, task: &str, limits: &LongLimits, mut request: crate::claude::Request) -> anyhow::Result<LongEnding> {
        use crate::claude::{Block, ContentBlock, Message, Role, StopReason};
        let base = checkpoint(&self.repo, &self.scratch, &self.run_id).await?;
        request.messages = vec![Message::user(task)];
        let mut spent = crate::pricing::Nanodollars::default();
        let mut finish_attempts = 0;
        let mut progress = Progress::default();
        for turn in 1..=limits.max_turns {
            if spent + self.worst_case(&request).await? > limits.max_cost {
                return self.report(&base, "the next call could exceed the budget").await;
            }
            let response = crate::reliability::call(self.client, &request, &crate::reliability::RetryPolicy::default()).await?;
            spent += crate::pricing::price(&response.model).map(|p| crate::pricing::cost(p, &response.usage)).unwrap_or_default();
            let calls: Vec<(String, String, serde_json::Value)> = response.content.iter().filter_map(|b| match b {
                ContentBlock::Known(Block::ToolUse { id, name, input }) => Some((id.clone(), name.clone(), input.clone())),
                _ => None,
            }).collect();
            let stop = response.stop_reason;
            request.messages.push(Message { role: Role::Assistant, content: response.content });
            match stop {
                Some(StopReason::Refusal) => return self.report(&base, "the model declined").await,
                Some(StopReason::MaxTokens) => return self.report(&base, "a response was cut off").await,
                _ => {}
            }
            if calls.is_empty() {
                request.messages.push(Message::user(
                    "[harness] To end the task, call finish. If you can't complete it, explain what's blocking you and call finish anyway; the harness will report it.",
                ));
                continue;
            }
            let others: Vec<_> = calls.iter().filter(|(_, name, _)| name != "finish").cloned().collect();
            let mut done = crate::agent::run_turn(self.tools, &others).await.into_iter();
            let mut results = Vec::new();
            for (id, name, _) in &calls {
                if name != "finish" {
                    results.push(done.next().expect("one result per call")); // keep request order
                    continue;
                }
                finish_attempts += 1;
                let problems = verify(&self.repo, &self.scratch, &self.target, &base).await?;
                if problems.is_empty() {
                    return Ok(LongEnding::Done { diff: changes_since(&self.repo, &self.scratch, &base).await? });
                }
                if finish_attempts >= limits.max_finish_attempts {
                    return self.report(&base, "verification failed three times").await;
                }
                let content = format!("Not finished:\n- {}", problems.join("\n- "));
                results.push(ContentBlock::Known(Block::ToolResult { tool_use_id: id.clone(), content, is_error: true }));
            }
            let observed: Vec<(String, serde_json::Value, bool)> = calls.iter().zip(&results).map(|((_, name, input), r)| {
                let is_error = matches!(r, ContentBlock::Known(Block::ToolResult { is_error: true, .. }));
                (name.clone(), input.clone(), is_error)
            }).collect();
            if let Some(note) = progress.observe(turn, &observed) {
                results.push(ContentBlock::text(format!("[harness] {note}")));
            }
            request.messages.push(Message { role: Role::User, content: results });
        }
        self.report(&base, "the turn limit").await
    }
}
