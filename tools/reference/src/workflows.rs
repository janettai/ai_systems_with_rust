//! Workflows: code decides the steps.
use crate::claude::{Client, Effort, Error, Message, OutputConfig, Request};
use crate::reliability::{RetryPolicy, call};
use schemars::JsonSchema;
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;

pub fn ask(system: &str, user: String, max_tokens: u32, effort: Effort) -> Request {
    Request {
        model: "claude-opus-5-5".into(),
        max_tokens,
        system: Some(system.into()),
        messages: vec![Message::user(user)],
        output_config: Some(OutputConfig { effort, ..Default::default() }),
        ..Request::default()
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Scope {
    pub reason: String,
    pub single_change: bool,
}

pub async fn commit_message(client: &Client, diff: &str) -> anyhow::Result<String> {
    let check = ask(
        "Decide whether a git diff is one logical change or several unrelated ones.",
        format!("<diff>\n{diff}\n</diff>"),
        2_000,
        Effort::Low,
    );
    let (scope, _) = client.parse::<Scope>(&check).await?;
    if !scope.single_change {
        anyhow::bail!("split this commit first: {}", scope.reason); // the gate
    }
    let write = ask(
        "Write a git commit message: an imperative subject under 60 characters, \
         a blank line, then a short body explaining why.",
        format!("<diff>\n{diff}\n</diff>"),
        2_000,
        Effort::Low,
    );
    Ok(call(client, &write, &RetryPolicy::default()).await?.text())
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub enum Route {
    /// The user wants to understand existing code
    Question { target: Option<String> },
    /// The user reports a failing test or an error and wants to know why
    Triage { target: Option<String> },
    /// The user wants feedback on changes they've made
    Review,
    /// You can't tell which of these they want, or what about
    Unclear { clarifying_question: String },
}

pub const ROUTER_SYSTEM: &str = "\
You route requests for a command-line coding assistant to one of the routes in the \
schema. Choose unclear, with one short clarifying question, when you can't tell which \
route the user wants or what they want it about. Set target to a file or test path only \
if the request names one.";

pub async fn route(client: &Client, request: &str) -> Route {
    let req = ask(ROUTER_SYSTEM, request.to_string(), 1_000, Effort::Low);
    match client.parse::<Route>(&req).await {
        Ok((route, _)) => route,
        Err(_) => Route::Unclear { clarifying_question: "Could you rephrase that?".into() },
    }
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    pub line: Option<u32>,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Blocker,
    Warning,
    Nit,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Findings {
    pub findings: Vec<Finding>,
}

pub const REVIEWERS: [(&str, &str); 3] = [
    ("correctness", "Find bugs: wrong logic, unhandled errors, edge cases, broken invariants."),
    ("security", "Find security problems: injection, unsafe deserialization, secrets in code, \
                  missing authorization checks, unsafe file paths."),
    ("tests", "Find changes in behavior that no test covers, and tests that no longer test \
               what their names say."),
];

async fn review_one(client: &Client, diff: &str, instructions: &str) -> Result<Vec<Finding>, Error> {
    let system = format!(
        "You review a git diff for one concern only: {instructions} Report only real problems, \
         with the file and line from the diff. An empty list is a good answer when there are none."
    );
    let req = ask(&system, format!("<diff>\n{diff}\n</diff>"), 8_000, Effort::Medium);
    Ok(client.parse::<Findings>(&req).await?.0.findings)
}

pub async fn review_changes(client: &Client, diff: &str) -> String {
    if diff.trim().is_empty() {
        return "No uncommitted changes.".into();
    }
    let reviews = REVIEWERS.iter().map(|(_, instructions)| review_one(client, diff, instructions));
    let results = futures::future::join_all(reviews).await;

    let mut findings = Vec::new();
    let mut failed = Vec::new();
    for ((focus, _), result) in REVIEWERS.iter().zip(results) {
        match result {
            Ok(f) => findings.extend(f),
            Err(e) => failed.push(format!("{focus} reviewer failed: {e}")),
        }
    }
    findings.sort_by(|a, b| (a.severity, &a.file, a.line).cmp(&(b.severity, &b.file, b.line)));
    let mut lines: Vec<String> = findings
        .iter()
        .map(|f| {
            let line = f.line.map_or("?".into(), |l| l.to_string());
            format!("[{:?}] {}:{line} {}", f.severity, f.file, f.message)
        })
        .collect();
    lines.extend(failed);
    if lines.is_empty() { "No findings.".into() } else { lines.join("\n") }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Subtask {
    pub file: String,
    pub question: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Plan {
    /// At most 6, most relevant first
    pub subtasks: Vec<Subtask>,
}

pub async fn explain_topic(client: Arc<Client>, topic: &str, repo: &Path, files: &[String]) -> anyhow::Result<String> {
    let planner = ask(
        "Plan an explanation of a topic in a codebase. Choose at most 6 files from the list \
         that are most relevant, and one specific question to ask about each.",
        format!("Topic: {topic}\n<files>\n{}\n</files>", files.join("\n")),
        4_000,
        Effort::Medium,
    );
    let (plan, _) = client.parse::<Plan>(&planner).await?;
    let subtasks: Vec<Subtask> = plan.subtasks.into_iter().filter(|s| files.contains(&s.file)).take(6).collect();

    let mut workers = tokio::task::JoinSet::new();
    for (i, s) in subtasks.into_iter().enumerate() {
        let client = Arc::clone(&client);
        let path = repo.join(&s.file);
        workers.spawn(async move {
            let source = tokio::fs::read_to_string(&path).await?;
            let req = ask(
                "Answer a question about one file.",
                format!("<file path=\"{}\">\n{source}\n</file>\n\n{}", s.file, s.question),
                4_000,
                Effort::Low,
            );
            let answer = call(&client, &req, &RetryPolicy::default()).await?.text();
            anyhow::Ok((i, format!("## {}\n{answer}", s.file)))
        });
    }
    let mut notes = Vec::new();
    while let Some(joined) = workers.join_next().await {
        notes.push(joined??); // a panic in a worker becomes an error here, not a crash
    }
    notes.sort_by_key(|(i, _)| *i);
    let notes: Vec<String> = notes.into_iter().map(|(_, n)| n).collect();

    let combine = ask(
        "Combine notes about individual files into one explanation of the topic, \
         for a developer new to this codebase. Cite files by path.",
        format!("Topic: {topic}\n\n{}", notes.join("\n\n")),
        8_000,
        Effort::Medium,
    );
    Ok(call(&client, &combine, &RetryPolicy::default()).await?.text())
}

/// Times a workflow run and reports it when dropped, however the run ends.
pub struct Workflow {
    pub run_id: String,
    start: std::time::Instant,
}

impl Workflow {
    pub fn start(name: &str) -> Self {
        let suffix: u32 = rand::random();
        Workflow { run_id: format!("{name}-{suffix:08x}"), start: std::time::Instant::now() }
    }
}

impl Drop for Workflow {
    fn drop(&mut self) {
        eprintln!("[{} finished in {:.1}s]", self.run_id, self.start.elapsed().as_secs_f64());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn route_schema() {
        let s = crate::schema::output_schema::<Route>();
        println!("{}", serde_json::to_string(&s).unwrap());
        assert!(s.get("anyOf").is_some() && s.get("oneOf").is_none());
    }
    #[test]
    fn guard_on_early_return() {
        fn work(fail: bool) -> Result<(), &'static str> {
            let _w = Workflow::start("demo");
            if fail { return Err("boom"); }
            Ok(())
        }
        let _ = work(true);
        let _ = work(false);
    }
}
