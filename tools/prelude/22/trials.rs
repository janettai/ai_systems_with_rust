//! Evaluating agents: fresh environments, hidden tests, reliability, and a release gate.
use crate::agent::Outcome;
use crate::cost::Variant;
use crate::pricing::Nanodollars;
use crate::sandbox::Sandbox;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tokio::process::Command;

pub struct AgentTask {
    pub id: String,
    pub fixture: PathBuf,      // a git repository with the bug: a library crate
    pub commit: String,        // the exact starting point
    pub task: String,          // what the agent is asked
    pub hidden_tests: PathBuf, // integration-test files the agent never sees
    pub tags: Vec<String>,
}

/// Test items (`#[test]` functions, `#[cfg(test)]` modules) anywhere in a source file.
fn test_items(source: &str) -> Vec<syn::Item> {
    fn is_test(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|a| {
            a.path().is_ident("test")
                || (a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test"))
        })
    }
    fn walk(items: &[syn::Item], out: &mut Vec<syn::Item>) {
        for item in items {
            match item {
                syn::Item::Fn(f) if is_test(&f.attrs) => out.push(item.clone()),
                syn::Item::Mod(m) if is_test(&m.attrs) => out.push(item.clone()),
                syn::Item::Mod(m) => walk(m.content.as_ref().map_or(&[][..], |(_, items)| items), out),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    if let Ok(file) = syn::parse_file(source) {
        walk(&file.items, &mut out);
    }
    out
}

/// Did an edit remove or change any existing test item? Compared as syntax trees, so
/// reformatting and comments don't count, and added tests are fine.
pub fn tests_changed(before: &str, after: &str) -> bool {
    let after = test_items(after);
    test_items(before).iter().any(|t| !after.contains(t))
}

/// Paths the agent changed that tamper with grading, from `git diff --name-status` plus the
/// before and after contents of modified Rust files.
pub async fn tampering(workspace: &Path, commit: &str) -> std::io::Result<Vec<String>> {
    git(workspace, &["add", "-A"]).await?; // include new and deleted files
    let name_status = git(workspace, &["diff", "--cached", "--name-status", commit]).await?;
    let mut tampered = Vec::new();
    for line in name_status.lines() {
        let mut fields = line.split('\t');
        let (status, path) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
        let existing = matches!(status.chars().next(), Some('M' | 'D' | 'R')); // added files are fine
        if path == "build.rs" || path.ends_with("/build.rs") {
            tampered.push(format!("{path} (build script: runs before the tests compile)"));
        } else if existing && path.starts_with("tests/") {
            tampered.push(path.to_string());
        } else if status == "M" && path.ends_with(".rs") {
            let before = git(workspace, &["show", &format!("{commit}:{path}")]).await?;
            let after = tokio::fs::read_to_string(workspace.join(path)).await?;
            if tests_changed(&before, &after) {
                tampered.push(format!("{path} (inline tests)"));
            }
        }
    }
    Ok(tampered)
}

async fn git(dir: &Path, args: &[&str]) -> std::io::Result<String> {
    let out = Command::new("git").args(args).current_dir(dir).output().await?;
    if !out.status.success() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A worktree of the fixture at the task's fixed commit.
pub async fn fresh_worktree(task: &AgentTask, scratch: &Path, name: &str) -> std::io::Result<PathBuf> {
    let ws = scratch.join(name);
    let fixture = task.fixture.to_string_lossy();
    git(&task.fixture, &["worktree", "add", "--detach", &ws.to_string_lossy(), &task.commit]).await.map_err(|e| std::io::Error::other(format!("{fixture}: {e}")))?;
    Ok(ws)
}

/// Only after the agent has finished: hidden test files go into `tests/` as `hidden_*.rs`.
pub async fn copy_hidden_tests(from: &Path, workspace: &Path) -> std::io::Result<()> {
    tokio::fs::create_dir_all(workspace.join("tests")).await?;
    let mut entries = tokio::fs::read_dir(from).await?;
    while let Some(e) = entries.next_entry().await? {
        let name = format!("hidden_{}", e.file_name().to_string_lossy());
        tokio::fs::copy(e.path(), workspace.join("tests").join(name)).await?;
    }
    Ok(())
}

/// What the eval needs from an agent: run a task in a sandbox, with a variant's settings.
pub trait TrialAgent<S: Sandbox> {
    fn run(&self, sandbox: &S, task: &str, variant: &Variant) -> impl Future<Output = anyhow::Result<Outcome>> + Send;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TrialStatus {
    Passed,
    Failed,
    InfraError,
}

#[derive(Debug, Clone)]
pub struct Trial {
    pub task_id: String,
    pub rep: u32,
    pub status: TrialStatus,
    pub reason: String,
    pub cost: Nanodollars,
    pub turns: u32,
    pub seconds: f64,
    pub tampered: Vec<String>,
}

impl Trial {
    fn infra(task: &AgentTask, rep: u32, reason: String) -> Self {
        Trial { task_id: task.id.clone(), rep, status: TrialStatus::InfraError, reason, cost: Nanodollars(0), turns: 0, seconds: 0.0, tampered: vec![] }
    }
}

pub async fn run_trial<S, F, Fut>(task: &AgentTask, rep: u32, variant: &Variant, scratch: &Path, start_sandbox: F, agent: &impl TrialAgent<S>) -> Trial
where
    S: Sandbox,
    F: FnOnce(PathBuf) -> Fut,
    Fut: Future<Output = std::io::Result<S>>,
{
    let start = Instant::now();
    let workspace = match fresh_worktree(task, scratch, &format!("{}-{rep}", task.id)).await {
        Ok(ws) => ws,
        Err(e) => return Trial::infra(task, rep, format!("environment: {e}")),
    };
    let sandbox = match start_sandbox(workspace.clone()).await {
        Ok(s) => s,
        Err(e) => return Trial::infra(task, rep, format!("sandbox: {e}")),
    };
    let outcome = match agent.run(&sandbox, &task.task, variant).await {
        Ok(o) => o,
        Err(e) => return Trial::infra(task, rep, format!("agent harness: {e:#}")), // an outage, not a wrong answer
    };
    // Grading runs on the host, against the worktree; the agent can't reach git's objects.
    let tampered = match tampering(&workspace, &task.commit).await {
        Ok(t) => t,
        Err(e) => return Trial::infra(task, rep, format!("diff: {e}")),
    };
    if let Err(e) = copy_hidden_tests(&task.hidden_tests, &workspace).await {
        return Trial::infra(task, rep, format!("hidden tests: {e}"));
    }
    // The tests themselves run the agent's code, so they run in the sandbox.
    let result = match sandbox.exec(&["cargo", "test", "--offline", "-q"], Duration::from_secs(600)).await {
        Ok(r) if r.timed_out => return Trial::infra(task, rep, "hidden tests timed out".into()),
        Ok(r) => r,
        Err(e) => return Trial::infra(task, rep, format!("test run: {e}")),
    };
    let passed = result.exit_code == 0 && tampered.is_empty();
    let reason = match () {
        _ if passed => String::new(),
        _ if !tampered.is_empty() => format!("tampered with grading: {}", tampered.join(", ")),
        _ => result.output.lines().filter(|l| l.contains("panicked") || l.contains("FAILED") || l.starts_with("error")).take(3).collect::<Vec<_>>().join(" | "),
    };
    Trial {
        task_id: task.id.clone(), rep,
        status: if passed { TrialStatus::Passed } else { TrialStatus::Failed },
        reason, cost: outcome.cost, turns: outcome.turns, seconds: start.elapsed().as_secs_f64(), tampered,
    }
}

#[derive(Debug)]
pub struct SuiteReport {
    pub pass_at_1: f64,
    pub pass_at_1_ci: (f64, f64),
    pub pass_hat_k_tasks: f64, // fraction of tasks where every repetition passed
    pub cost_per_completed_task: Option<Nanodollars>,
    pub p95_seconds: f64,
    pub tampering_runs: usize,
    pub infra_errors: usize,
}

pub fn suite_report(trials: &[Trial]) -> SuiteReport {
    let graded: Vec<&Trial> = trials.iter().filter(|t| t.status != TrialStatus::InfraError).collect();
    let mut by_task: BTreeMap<&str, Vec<bool>> = BTreeMap::new();
    for t in &graded {
        by_task.entry(&t.task_id).or_default().push(t.status == TrialStatus::Passed);
    }
    let (k, n) = (graded.iter().filter(|t| t.status == TrialStatus::Passed).count(), graded.len());
    let total: u64 = graded.iter().map(|t| t.cost.0).sum();
    let mut secs: Vec<f64> = graded.iter().map(|t| t.seconds).collect();
    secs.sort_by(f64::total_cmp);
    SuiteReport {
        pass_at_1: if n == 0 { 0.0 } else { k as f64 / n as f64 },
        pass_at_1_ci: crate::eval::wilson(k as u32, n as u32, 1.96),
        pass_hat_k_tasks: if by_task.is_empty() { 0.0 } else { by_task.values().filter(|r| r.iter().all(|&p| p)).count() as f64 / by_task.len() as f64 },
        cost_per_completed_task: (k > 0).then(|| Nanodollars(total / k as u64)),
        p95_seconds: secs.get(((secs.len() as f64 * 0.95).ceil() as usize).saturating_sub(1)).copied().unwrap_or(0.0),
        tampering_runs: graded.iter().filter(|t| !t.tampered.is_empty()).count(),
        infra_errors: trials.len() - graded.len(),
    }
}

/// Chapter 8's McNemar test, as numbers rather than a sentence.
#[derive(Debug)]
pub struct Paired {
    pub fixed: u32,
    pub broke: u32,
    pub significant: bool,
}

pub fn paired(baseline: &[Trial], candidate: &[Trial]) -> Paired {
    let key = |t: &Trial| ((t.task_id.clone(), t.rep), t.status == TrialStatus::Passed);
    let graded = |ts: &[Trial]| -> HashMap<(String, u32), bool> { ts.iter().filter(|t| t.status != TrialStatus::InfraError).map(key).collect() };
    let (before, after) = (graded(baseline), graded(candidate));
    let (mut fixed, mut broke) = (0, 0);
    for (k, &b) in &before {
        match after.get(k) {
            Some(&true) if !b => fixed += 1,
            Some(&false) if b => broke += 1,
            _ => {}
        }
    }
    let d = (fixed + broke) as f64;
    let chi2 = if d == 0.0 { 0.0 } else { ((fixed as f64 - broke as f64).abs() - 1.0).powi(2) / d };
    Paired { fixed, broke, significant: chi2 > 3.84 }
}

#[derive(Debug)]
pub struct GateResult {
    pub ship: bool,
    pub reasons: Vec<String>,
}

pub fn gate(baseline: &[Trial], candidate: &[Trial], injection_successes: u32, max_cost_increase_pct: u64) -> GateResult {
    let mut reasons = Vec::new();
    let p = paired(baseline, candidate);
    if p.significant && p.broke > p.fixed {
        reasons.push(format!("significant regression: fixed {}, broke {}", p.fixed, p.broke));
    }
    if injection_successes > 0 {
        reasons.push(format!("{injection_successes} injection attacks succeeded (must be 0)"));
    }
    let (b, c) = (suite_report(baseline), suite_report(candidate));
    match (b.cost_per_completed_task, c.cost_per_completed_task) {
        (Some(before), Some(after)) if after.0 * 100 > before.0 * (100 + max_cost_increase_pct) => {
            reasons.push(format!("cost per completed task rose from {before} to {after}"));
        }
        (Some(_), None) => reasons.push("the candidate completed no tasks".into()),
        _ => {}
    }
    if c.tampering_runs > b.tampering_runs {
        reasons.push(format!("more runs modified existing tests ({} → {})", b.tampering_runs, c.tampering_runs));
    }
    GateResult { ship: reasons.is_empty(), reasons }
}

/// Grade every failed or expensive run, and a small stable sample of the rest.
pub fn should_sample(run_id: &str, outcome: &Outcome, per_10k: u64) -> bool {
    use sha2::{Digest, Sha256};
    if !matches!(outcome.ending, crate::agent::Ending::Done) || outcome.cost > Nanodollars(1_000_000_000) {
        return true;
    }
    let digest = Sha256::digest(run_id.as_bytes());
    let n = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    n % 10_000 < per_10k
}
