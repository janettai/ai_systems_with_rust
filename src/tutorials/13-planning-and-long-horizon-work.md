# 13. Planning and Long-Horizon Work

## 1. Why This Exists

Short agent runs mostly succeed or fail on whether the model can do the task. Long runs fail in different ways. The agent loses track of what it was doing after twenty turns. It fixes the symptom and declares victory without running the tests. It spends its whole budget on the first sub-problem. It wanders off into an unrelated refactor. It gets stuck repeating the same failing command. Or it runs out of budget halfway through a multi-file change and leaves the repository broken.

None of these is solved by a smarter model alone, and none is solved by telling the model to "plan carefully". They're solved by structure in the harness: a visible plan the agent maintains, a definition of "done" that code checks, budgets the model can see, checkpoints you can roll back to, detection of loops, and a way for the agent to stop cleanly. This chapter adds all of them to `tern`, so that a long run either finishes with verified work or stops with a clear account of where it got to. The whole loop is tested end to end, against a scripted model and a real crate with a real failing test, and that test found a problem in the verification itself.

## 2. Mental Model

### "The model stopped" is not "the task is done"

In chapter 9, a run ended when `stop_reason` was `end_turn`. That's when the model *decided* it was finished, which is a claim, not a fact. For a coding task, "done" has a checkable definition: the failing test passes, no other tests broke, the change is limited to what the task needed. **The harness should check that definition itself**, and treat "the model stopped" without passing the check as unfinished.

![Done means verified: the harness checks before accepting](../diagrams/ch13-verify.svg)

This is the single most effective change for long-horizon reliability: move "is it done?" from the model's judgment to code. The model still decides when to *try* to finish; the harness decides whether it *has*.

### Plans are state, not ceremony

Current models plan without being told to; adding "think step by step" or "plan before acting" to a prompt mostly causes over-planning (chapter 3). What helps is making the plan **visible and durable**: a short list the agent maintains through a tool, which the harness stores outside the context window and can show to a user. A visible plan does three things:

- **It survives context clearing and compaction** (chapters 11 and 12): the plan is re-readable even when the reasoning that produced it is gone.
- **It lets a person see progress** and intervene early when the plan is wrong.
- **It gives the harness something to check**: an item marked "done" that isn't, or a plan that hasn't changed in fifteen turns.

### Budgets the model can see

Chapter 9's limits stop a run. But a model that doesn't know about its budget can't pace itself: it explores thoroughly, then gets cut off mid-edit. Two complementary mechanisms:

- **Hard limits in the harness** (turns, dollars), checked before every call, using chapter 2's worst-case estimate so the budget can't be overshot.
- **A soft budget the model knows about**, so it can prioritize and wrap up gracefully. The API offers **task budgets** for this: you tell the model how many tokens it has for the task, and it sees a countdown as it works.

### Checkpoints make stopping safe

A run that stops halfway through changing four files leaves the repository in a state nobody intended. If the harness records a checkpoint before the agent starts changing things, then any outcome can be inspected as one diff and undone with one command. Long runs need cheap undo more than they need anything else.

### Stuck is detectable

An agent that runs the same command with the same arguments three times in a row, getting the same failure each time, isn't making progress. Neither is one that hasn't changed a file or its plan in ten turns. The harness can detect these patterns and intervene: tell the model what it's doing, ask it to change approach, or stop.

## 3. The Interface

### Task budgets

A task budget gives the model a token allowance for the whole agentic task, distinct from `max_tokens` (a per-response ceiling the model isn't aware of). It's a beta feature (header `task-budgets-2026-03-13`), set in `output_config`, with a minimum of 20,000 tokens:

```json
"output_config": {"effort": "high", "task_budget": {"type": "tokens", "total": 200000}}
```

`OutputConfig` gains the field, skipped when unset:

<!-- check: in claude.rs -->
```rust
    /// A token allowance for the whole agentic task, shown to the model as a countdown (beta).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_budget: Option<TaskBudget>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename = "tokens")]
pub struct TaskBudget {
    pub total: u64, // at least 20,000
}
```

The server tracks what the model generates and the tool results it reads during the task, and shows the model a countdown. The model uses it to pace itself: fewer exploratory calls when the budget is tight, wrapping up as it runs low. It's advisory (the model is aware of it, but nothing cuts it off at zero), which is why the harness keeps its own hard limits. In a normal loop that re-sends the full history, let the server track what's been spent; there's an optional `remaining` field for harnesses that rewrite history themselves and need to tell the server.

### Effort for long tasks

Effort (chapter 1) matters more on long tasks than short ones. Higher effort means more thinking per turn and usually fewer wasted turns; lower effort means faster, cheaper turns that may need more of them. Long agentic coding work is usually run at `high` or `xhigh`, with the full task specification given up front. Measure rather than assume (chapter 19).

### Progress updates

Between tool calls, current models write brief notes on what they're doing. They arrive inside `thinking` blocks, empty by default; asking for readable thinking summaries returns them, which is useful for showing progress to a person watching a long run.

## 4. Small Example

The smallest version of "done means verified": the model must call a `finish` tool to end, and the harness intercepts it.

<!-- check: in long.rs -->
```rust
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
```

`Finish` is a tool for one reason: so the model has a name, a description and a schema to call. Its `run` is never reached, because the loop (section 5) handles `finish` itself: it runs the tests, and if they fail, the failures go back to the model as an error result and the loop continues. The model can't talk its way past the test.

## 5. Build and Run

`tern fix` now runs long tasks properly:

```console
$ tern fix eighteen_is_adult --budget 3.00
```

### A plan tool

<!-- check: in long.rs -->
```rust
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
```

The plan is validated (a bounded length, one item in progress), written to the run directory where it survives any context management, and printed for whoever is watching. The model gets a one-line confirmation, not a copy of what it just wrote. `PlanStatus` is an enum, so the schema lists exactly four statuses and the model can't invent a fifth ("mostly_done").

### Checkpoints with git, without touching the index

Before the agent's first edit, record the repository's state on a ref that doesn't touch the user's branches:

<!-- check: in long.rs -->
```rust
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
```

`write-tree` and `commit-tree` record a snapshot of everything, including uncommitted and untracked work, as a commit on `refs/tern/<run_id>`, without switching branches or touching the user's history. At the end of any run, finished or not, `changes_since` shows exactly what the agent did as one diff, and `restore` undoes it: it deletes only the files the agent created, then restores every other file from the snapshot.

The interesting line is `cmd.env("GIT_INDEX_FILE", index)`. `git add -A` stages files, and staging is something the user may be in the middle of: they've carefully staged half a change and are about to commit it. Running `git add -A` on their index would destroy that. Git reads the index location from `GIT_INDEX_FILE`, so every snapshot and diff here uses a private, throwaway index in a scratch directory, and the user's staging area is never read or written. Two smaller defences: `-c diff.mnemonicPrefix=false` and explicit `--src-prefix`/`--dst-prefix`, because a user's git configuration can change how diffs look (the Python edition of this book found that one the hard way), and `restore` deletes only the files the agent *added*, never running `git clean`, which would also delete untracked files the user had before the run.

The reference crate tests this against a real repository. The user has a staged change, a further unstaged change to the same file, and an untracked file of their own. `tern` checkpoints, then the "agent" edits one file and creates another, and the harness diffs and restores:

```text
diff files: ["diff --git a/src/lib.rs b/src/lib.rs", "diff --git a/src/new.rs b/src/new.rs"]
lib.rs restored: "pub fn f() -> u32 { 1 }"
new.rs exists: false
user's untracked scratch.md kept: true
user's notes.txt: "committed\nstaged by the user\nunstaged too\n"
staging area unchanged: true (notes.txt | 1 +
ref: 0a5bcfb4e22e6a841f878308d8e9bc353668d2ca commit	refs/tern/run1
branch history: 75c2fd7 init
```

Everything the agent did is undone; everything the user had (staged, unstaged and untracked) is exactly as it was; the checkpoint is a ref, and the branch's history still has one commit.

### A stricter definition of done

`verify` checks three things, not one:

<!-- check: in long.rs -->
```rust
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
```

The target passes, nothing else broke, and the change is non-empty and reasonably small. Each problem is described specifically enough for the model to act on. The thresholds are policy: a team might allow larger changes, or require `cargo clippy -- -D warnings` too.

### Detecting a stuck run

<!-- check: in long.rs -->
```rust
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
```

The recent calls are compared as `(name, serde_json::Value)` pairs, not as serialized strings. That matters in Rust specifically: with serde_json's `preserve_order` feature (chapter 4), a map's string form keeps the model's key order, so `{"command":"cargo test","x":1}` and `{"x":1,"command":"cargo test"}` serialize differently, while `Value`'s equality compares maps as maps. The reference crate's test prints `as strings equal: false` and `as values equal: true` for exactly that pair, and flags the third identical call even though the model wrote its keys in a different order the second time. (The Python edition serialized with sorted keys to get the same effect.) It also flags ten turns of reading without changing anything at turn 10.

When `observe` returns a message, the harness appends it as a `[harness]` text block after the turn's tool results (chapter 11's append-only pattern). It's a nudge, not a stop: the hard limits still apply if nudges don't work.

### The loop, assembled

<!-- check: in long.rs -->
```rust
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

```

<!-- check: in long.rs -->
```rust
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
```

Every way out of this loop returns something useful. A finished run returns the verified diff. A run that hits a limit, refuses, or fails verification three times returns a progress report: the plan from `plan.md`, the files changed, and how to restore the checkpoint. Nobody is left guessing what happened to their repository.

Three details worth noticing. The budget check runs **before** each call, against the worst case (`count_tokens` plus `max_tokens` of output, priced), so the limit can't be overshot by a turn. A `finish` call is answered in its place among the turn's results, so chapter 9's "results in request order" still holds when the model calls `finish` alongside other tools; the first version of this loop partitioned the calls and answered `finish` last, which broke that guarantee whenever `finish` wasn't the last call. And `UpdatePlan` should be given the scratch directory as its `run_dir`, so the report finds `plan.md` where the plan tool wrote it.

### Testing it end to end

The reference crate runs the whole loop against a scripted model and a real one-file crate whose test fails:

```rust,ignore
pub fn is_adult(age: u32) -> bool {
    age > 18
}

#[test]
fn eighteen_is_adult() {
    assert!(is_adult(18));
}
```

The script reads the file and calls `finish` at once ("Looks fine to me."), then edits `>` to `>=`, then calls `finish` again. `verify` runs the real `cargo test` each time. The first `finish` gets back:

```text
Not finished:
- The target test still fails:

running 1 test
eighteen_is_adult --- FAILED
…
```

and the second is accepted, with this diff (the `+` and `-` lines):

```text
+# It is not intended for manual editing.
+version = 4
+
+[[package]]
+name = "demo"
+version = "0.1.0"
--- a/src/lib.rs
+++ b/src/lib.rs
-    age > 18
+    age >= 18
```

The fix is right. The `Cargo.lock` above it isn't the agent's work: section 9 explains where it came from.

**Try it.** Give `tern fix` a bug whose fix needs changes in two files, and run it with a generous budget and with a tight one. What to look for: how the plan evolves (it's printed every time it changes), whether the model calls `finish` before running the tests itself and gets rejected, and how the tight-budget run ends. Is its progress report enough for you to pick up where it stopped?

## 6. What the Model Saw

The model saw the same prefix as before, plus two new tools (`update_plan`, `finish`) and, with a task budget, a countdown of tokens remaining that the server inserted as it worked.

When it called `finish` too early, it saw an error result: "Not finished: the target test still fails", followed by the test output. That's information it can act on, and it arrived exactly at the moment it was trying to stop.

When it repeated itself, it saw a `[harness]` note after the tool results. The note is clearly marked as coming from the harness, not from a tool, and it's appended, never inserted earlier, so it doesn't disturb the cache or the model's earlier reasoning.

What it didn't see: the checkpoint. The snapshot exists entirely outside the model's world, and it doesn't need to know about it. Safety mechanisms that don't depend on the model's cooperation are the ones that hold.

## 7. What the Code Guarantees

**Guaranteed by the harness:**

- **A run reported as done has passed verification**: the target test passes, the full suite passes, and the change is non-empty and under the size limit.
- **The cost limit is never exceeded.** Each call's worst case is checked before the call is made.
- **Every run, however it ends, can be inspected as one diff and undone**, from the checkpoint taken before the first change.
- **The user's staging area, branches and untracked files are never touched** by checkpointing, diffing or restoring.
- **Every run that doesn't finish ends with a progress report** (plan, files changed, how to restore).
- **The plan is always on disk and visible**, whatever happens to the context.
- **Repetition and stagnation are detected** and reported to the model, whatever order it writes its arguments in.

**Not guaranteed: depends on the model and the tests.**

- **That passing tests mean a correct fix.** The tests define done. A fix that games a weak test (special-casing its input) passes verification. Chapter 21's evals and a human review catch what tests don't.
- **That the plan is good**, or that the model follows it.
- **That nudges work.** A stuck model may stay stuck until a limit stops it.
- **That the model paces itself well against the task budget.** It's aware of the budget; using it wisely is judgment.

## 8. Observe

**Record why runs end.** For every run: the ending, the number of `finish` attempts and why each was rejected, how many stuck nudges fired, and cost. Over many runs, the distribution says where long-horizon work fails. Many rejections for "another test now fails" means the agent doesn't run the full suite before finishing. Many budget stops means tasks are bigger than budgets, or the agent explores inefficiently.

**Watch plans change over a run.** Save every version of the plan with its turn number. What to look for: plans that never change after turn 2 (the agent isn't learning), plans that grow without bound (scope creep), and items marked done long before the test passes (premature optimism).

**Read the progress reports.** For runs that didn't finish, would a developer be able to continue from the report? If not, improve what the report includes.

## 9. Break It

### Let verification change what it measures

The end-to-end test's diff contains a new `Cargo.lock` the agent never wrote. The demo crate didn't have one; the harness's own `cargo test`, inside `verify`, created it, after the checkpoint and before `changes_since`. So the harness's verification step showed up as part of "what the agent changed", and counted towards the 400-line limit. In a real repository the same thing happens with anything a build or test run writes outside `target/`: lock files, generated code, snapshot files, coverage output, a `.pytest_cache` in a mixed-language repository.

Nothing failed in this test, but the effects are real: a progress report that blames the agent for files it didn't touch, a size check that rejects a three-line fix because tests regenerated a large fixture, and a `restore` that would delete the lock file afterwards. The fixes are boring and worth doing: commit the lock file before the run (then a change to it *is* news), ignore build outputs in `.gitignore`, or have `verify` take its own snapshot before running anything and subtract what the tests produced. The general lesson: **the measurement can disturb the thing measured**, and a harness that verifies by running code should check what that code leaves behind.

### Declare success without checking

Remove the `finish` requirement: let `end_turn` end the run as in chapter 9. Give the agent a bug that has an obvious-looking but wrong fix (a test that fails for two reasons, where fixing the visible one isn't enough). What to look for: runs that end "done" with the test still failing, the final message confidently describing a fix. Restore `finish` and watch the same runs get rejected and continue. The scripted test above is the minimal version: its model called `finish` before changing anything.

### Snapshot with the user's index

Remove the `GIT_INDEX_FILE` line from `git`, so `checkpoint` runs `git add -A` on the real index. Stage half a change in a repository, then start a run. What to look for: when the run starts, everything in the working tree is suddenly staged, including files the user had deliberately left out of their next commit. Adding a `git reset` afterwards puts the index back to `HEAD`, which loses the user's partial staging just as surely. The private index is the only version that leaves the user's state alone; the test's "staging area unchanged: true" line is the check.

### Ask for a plan in the prompt

Add "Before doing anything, write a detailed step-by-step plan, and think step by step at every stage" to the system prompt. What to look for: longer first turns, plans with more steps than the task needs, and more output tokens overall, without a better success rate. Current models plan on their own; telling them to do it more mostly buys verbosity.

### Run out of budget mid-change

Set the budget very low on a two-file fix. What to look for: the run stops after editing one file, leaving the code inconsistent. Then check the progress report and restore from the checkpoint. Without the checkpoint, someone would have to work out by hand which changes the agent made.

### Game the test

Write a test that checks only one input value, then ask `tern` to make it pass. What to look for: a fix that special-cases that exact value (`if age == 18 { return true; }`). Verification passes, because the test is all verification knows about. The definition of done is only as good as the checks behind it.

## 10. Improve It

**Strengthen the definition of done per task type.** For a bug fix: the target test passes and nothing else breaks. For a feature: new tests exist and pass. For a refactor: behaviour is unchanged (the full suite passes), and the diff touches only the intended files. Encode each as a `verify` function.

**Review the diff with a second model.** Before accepting `finish`, have a separate, cheaper call review the diff against the task with a narrow rubric: does the change special-case test inputs? Does it touch unrelated code? (Chapter 14 makes this a reviewer sub-agent.) It's not a guarantee, but it catches some of what tests don't.

**Escalate in stages.** First stuck signal: a nudge. Second: ask the model to rewrite its plan. Third: stop with a progress report, or ask a person. Each stage costs more of a person's attention, so use them in order.

**Size budgets from data.** Use the distribution of cost per successful run (chapter 8's harness) to set budgets: the 90th percentile of successful runs is a reasonable starting limit, and runs that pass it are worth reading.

**Keep the full task up front.** Long-horizon models do best with the whole task, its constraints and its definition of done stated at the start, rather than discovering requirements partway through.

## 11. Exercises

1. Add an `ask_user` tool that, in the CLI, prints the question and reads an answer from stdin with `tokio::io::stdin`, then continues the run. What should it do when `tern` runs non-interactively (no terminal on stdin)?
2. Fix section 9's first problem: make `verify` snapshot the tree (with a private index) before running tests, and report the agent's changes as the diff from the checkpoint to that pre-test snapshot. Re-run the end-to-end test: does `Cargo.lock` disappear from the diff?
3. Write more tests for `Progress::observe` using sequences of fake calls: alternating calls, three identical calls where one was an error, a successful edit that resets the stagnation counter. No model needed.
4. Run `tern fix` on five bugs with task budgets of 50,000, 100,000 and 200,000 tokens. Record success and cost. Does the model visibly change behaviour as the budget shrinks?
5. Implement the reviewer from section 10 as a single structured-output call returning `{special_cases_tests: bool, unrelated_changes: bool, notes: String}`. Run it on the "game the test" experiment. Does it catch it?
6. Make `LongRun::report` include the last three tool errors and the most recent `[harness]` note. Then hand three reports from unfinished runs to someone else and see whether they can continue from them.

## 12. Checkpoint

You should now be able to answer these:

- Why isn't `end_turn` the same as "done", and what does `tern` check instead?
- What does a visible plan give you that a model's internal planning doesn't?
- What's the difference between a task budget and the harness's cost limit, and why have both?
- How does `tern` checkpoint a repository without touching the user's branches or staging area, and what does `GIT_INDEX_FILE` have to do with it?
- Why does stuck detection compare `serde_json::Value`s rather than strings?
- How did running the tests change the diff they were meant to check, and what can a harness do about it?
- What can a passing verification still miss?

Next, [chapter 14](14-multi-agent-systems.md) splits work across several agents: sub-agents with their own contexts for searching and reviewing, and when splitting helps and when it costs more than it saves.
