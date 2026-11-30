//! Sub-agents: separate loops with their own context, returning only a checked report.
use crate::agent::run_turn;
use crate::claude::{Block, Client, ContentBlock, Effort, Message, OutputConfig, Request, Role, StopReason, ToolDefinition, ToolSpec};
use crate::pricing::{Nanodollars, cost, price};
use crate::reliability::{RetryPolicy, call};
use crate::tools::{Tool, ToolError, TypedTool, safe_path};
use schemars::JsonSchema;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::PathBuf;
use std::sync::Arc;

/// Everything that makes one agent different from another. The loop is shared.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub name: &'static str,
    pub model: &'static str,
    pub system: &'static str,
    pub effort: Effort,
    pub max_turns: u32,
    pub max_cost: Nanodollars,
}

#[derive(Debug, thiserror::Error)]
pub enum SubagentError {
    #[error("{0} stopped: {1}")]
    Stopped(&'static str, String),
    #[error(transparent)]
    Call(#[from] crate::reliability::CallError),
}

/// Run an agent until it calls `report` with a value of type R that passes `check`.
pub async fn run_reporting_agent<R>(
    client: &Client,
    config: &AgentConfig,
    tools: &[Box<dyn Tool>],
    task: String,
    check: impl Fn(&R) -> Vec<String>,
) -> Result<(R, Nanodollars), SubagentError>
where
    R: DeserializeOwned + JsonSchema,
{
    let mut definitions: Vec<ToolSpec> = tools.iter().map(|t| t.definition()).collect();
    definitions.push(ToolSpec::Custom(ToolDefinition {
        name: "report".into(),
        description: "End your work by reporting your result. It is checked before it's accepted.".into(),
        input_schema: crate::schema::output_schema::<R>(),
        strict: true,
    }));
    definitions.sort_by(|a, b| a.name().cmp(b.name()));
    let mut request = Request {
        model: config.model.into(),
        max_tokens: 16_000,
        system: Some(config.system.into()),
        messages: vec![Message::user(task)],
        output_config: Some(OutputConfig { effort: config.effort, ..Default::default() }),
        tools: definitions,
        ..Request::default()
    };
    let mut spent = Nanodollars::default();
    for _turn in 1..=config.max_turns {
        let response = call(client, &request, &RetryPolicy::default()).await?;
        spent += price(&response.model).map(|p| cost(p, &response.usage)).unwrap_or_default();
        let calls: Vec<(String, String, serde_json::Value)> = response.content.iter().filter_map(|b| match b {
            ContentBlock::Known(Block::ToolUse { id, name, input }) => Some((id.clone(), name.clone(), input.clone())),
            _ => None,
        }).collect();
        let stop = response.stop_reason;
        request.messages.push(Message { role: Role::Assistant, content: response.content });
        if stop != Some(StopReason::ToolUse) || calls.is_empty() {
            return Err(SubagentError::Stopped(config.name, format!("ended without a report ({stop:?})")));
        }
        let others: Vec<_> = calls.iter().filter(|(_, name, _)| name != "report").cloned().collect();
        let mut done = run_turn(tools, &others).await.into_iter();
        let mut results = Vec::new();
        for (id, name, input) in &calls {
            if name != "report" {
                results.push(done.next().expect("one result per call"));
                continue;
            }
            let problems = match R::deserialize(input) {
                Ok(report) => {
                    let problems = check(&report);
                    if problems.is_empty() {
                        return Ok((report, spent));
                    }
                    problems
                }
                Err(e) => vec![format!("The report doesn't match its schema: {e}")],
            };
            let content = format!("Report not accepted:\n- {}", problems.join("\n- "));
            results.push(ContentBlock::Known(Block::ToolResult { tool_use_id: id.clone(), content, is_error: true }));
        }
        request.messages.push(Message { role: Role::User, content: results });
        if spent >= config.max_cost {
            return Err(SubagentError::Stopped(config.name, format!("budget spent ({spent})")));
        }
    }
    Err(SubagentError::Stopped(config.name, "turn limit".into()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub file: String,
    pub line: u32,
    /// What this location shows, in one sentence
    pub claim: String,
}

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvestigationReport {
    /// Up to 8 code locations that support the answer
    pub findings: Vec<Finding>,
    /// Direct answer to the question, in at most five sentences
    pub answer: String,
    pub confidence: Confidence,
}

pub const INVESTIGATOR: AgentConfig = AgentConfig {
    name: "investigator",
    model: "claude-sonnet-5-5",
    system: "You investigate questions about a Rust codebase for another agent, which will act on \
             your report without seeing what you read. Search and read as needed, then call report. \
             Every finding must cite a file and line you actually read, because each one is checked. \
             If you can't find the answer, say so in the answer and set confidence to low, rather \
             than guessing.",
    effort: Effort::Low,
    max_turns: 15,
    max_cost: Nanodollars(400_000_000), // $0.40
};

pub fn check_findings(repo: &std::path::Path, report: &InvestigationReport) -> Vec<String> {
    let mut problems = Vec::new();
    if report.findings.len() > 8 {
        problems.push(format!("Report at most 8 findings, not {}.", report.findings.len()));
    }
    for f in report.findings.iter().take(8) {
        match safe_path(repo, &f.file) {
            Err(e) => problems.push(e.to_string()),
            Ok(path) => {
                let lines = std::fs::read_to_string(&path).map(|t| t.lines().count()).unwrap_or(0);
                if !(1..=lines as u32).contains(&f.line) {
                    problems.push(format!("{} has no line {} (it has {lines} lines)", f.file, f.line));
                }
            }
        }
    }
    problems
}

pub fn format_report(r: &InvestigationReport, spent: Nanodollars) -> String {
    let mut lines = vec![r.answer.clone(), String::new(), format!("Confidence: {:?}. Evidence:", r.confidence)];
    lines.extend(r.findings.iter().take(8).map(|f| format!("- {}:{}: {}", f.file, f.line, f.claim)));
    lines.push(format!("(investigation cost {spent})"));
    lines.join("\n")
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct InvestigateArgs {
    /// A specific question about the codebase
    pub question: String,
    /// Anything you already know that the investigator needs: constraints, what you've ruled out, relevant names
    pub context: String,
}

/// The main agent's delegation tool. Its sub-agent can only read.
pub struct Investigate {
    client: Arc<Client>,
    repo: PathBuf,
    read_tools: Vec<Box<dyn Tool>>,
    slots: Arc<tokio::sync::Semaphore>, // at most this many investigations at once
}

impl Investigate {
    /// Refuses any tool that isn't read-only: sub-agents never write.
    pub fn new(client: Arc<Client>, repo: PathBuf, read_tools: Vec<Box<dyn Tool>>, concurrency: usize) -> Result<Self, String> {
        if let Some(t) = read_tools.iter().find(|t| !t.read_only()) {
            return Err(format!("{} is not read-only; investigators can't have it", t.name()));
        }
        Ok(Investigate { client, repo, read_tools, slots: Arc::new(tokio::sync::Semaphore::new(concurrency)) })
    }
}

impl TypedTool for Investigate {
    type Args = InvestigateArgs;
    const NAME: &'static str = "investigate";
    const DESCRIPTION: &'static str = "Delegate a reading-heavy question to an investigator agent with its own \
        context, and get back a short report with checked file:line evidence. Use it for questions that need many \
        files read (where is X handled, how does Y work end to end), not for reading one known file. The \
        investigator sees only your question and context, not this conversation. Several investigate calls in one \
        turn run in parallel.";

    async fn run(&self, a: InvestigateArgs) -> Result<String, ToolError> {
        let _slot = self.slots.acquire().await.map_err(|_| ToolError::Failed("investigations are shut down".into()))?;
        let task = format!("Question: {}\n\nWhat the requesting agent already knows:\n{}", a.question, a.context);
        let check = |r: &InvestigationReport| check_findings(&self.repo, r);
        match run_reporting_agent(&self.client, &INVESTIGATOR, &self.read_tools, task, check).await {
            Ok((report, spent)) => Ok(format_report(&report, spent)),
            Err(e) => Err(ToolError::Failed(format!("Investigation failed: {e}"))),
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Review {
    /// Specific problems, each citing a file and line from the diff; empty if none
    pub concerns: Vec<String>,
    /// True if the change special-cases test inputs instead of fixing the logic
    pub special_cases_tests: bool,
    /// True if the diff changes code unrelated to the task
    pub unrelated_changes: bool,
}

pub const REVIEW_SYSTEM: &str = "\
You review a code change made by another agent, before it's handed to a developer. You \
see the task and the diff only. Check the criteria in the schema; report only specific \
problems you can point to in the diff. A clean change with no concerns is a good outcome.";

pub async fn review(client: &Client, task: &str, diff: &str) -> Result<Review, crate::claude::Error> {
    let request = crate::workflows::ask(REVIEW_SYSTEM, format!("<task>\n{task}\n</task>\n<diff>\n{diff}\n</diff>"), 8_000, Effort::Medium);
    Ok(client.parse::<Review>(&request).await?.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ListFiles, ReadFile};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn fake(script: Vec<String>, delay_ms: u64) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let script = Arc::new(std::sync::Mutex::new(script.into_iter()));
        tokio::spawn(async move {
            loop {
                let (mut sock, _) = listener.accept().await.unwrap();
                let script = script.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new(); let mut chunk = [0u8; 65536];
                    loop {
                        let n = sock.read(&mut chunk).await.unwrap(); buf.extend_from_slice(&chunk[..n]);
                        let t = String::from_utf8_lossy(&buf).to_string();
                        if let Some(h) = t.find("\r\n\r\n") {
                            let len: usize = t[..h].lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                            if buf.len() >= h + 4 + len { break; }
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
                    let body = script.lock().unwrap().next().expect("script exhausted");
                    let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                    sock.write_all(resp.as_bytes()).await.unwrap();
                });
            }
        });
        format!("http://{addr}")
    }

    fn report(line: u32) -> String {
        serde_json::json!({"id":"m","model":"claude-sonnet-5-5","stop_reason":"tool_use","usage":{"input_tokens":2000,"output_tokens":150},
            "content":[{"type":"tool_use","id":format!("r{line}"),"name":"report","input":{
                "findings":[{"file":"src/lib.rs","line":line,"claim":"parse returns None for empty input"}],
                "answer":"Empty input is handled in parse, which returns None.","confidence":"high"}}]}).to_string()
    }

    fn repo() -> PathBuf {
        let r = std::env::temp_dir().join("tern-sub-test");
        std::fs::create_dir_all(r.join("src")).unwrap();
        std::fs::write(r.join("src/lib.rs"), "pub fn parse(s: &str) -> Option<u32> {\n    if s.is_empty() { return None; }\n    s.parse().ok()\n}\n").unwrap();
        r
    }

    #[tokio::test]
    async fn bad_citation_is_sent_back() {
        let r = repo();
        let url = fake(vec![report(999), report(2)], 0).await;
        let client = Arc::new(Client::new("k", url));
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(ReadFile { repo: r.clone() }), Box::new(ListFiles { repo: r.clone() })];
        let inv = Investigate::new(client, r.clone(), tools, 3).unwrap();
        let out = inv.run(InvestigateArgs { question: "Where is empty input handled?".into(), context: "none".into() }).await.unwrap();
        println!("{out}");
        let edit: Vec<Box<dyn Tool>> = vec![Box::new(crate::workspace::EditFile { repo: r.clone(), versions: Default::default() })];
        println!("with edit_file: {:?}", Investigate::new(Arc::new(Client::new("k", "http://127.0.0.1:9")), r, edit, 3).err());
    }

    #[tokio::test]
    async fn three_at_a_time() {
        let r = repo();
        let url = fake((0..6).map(|_| report(2)).collect(), 300).await;
        let client = Arc::new(Client::new("k", url));
        let inv = Investigate::new(client, r.clone(), vec![Box::new(ReadFile { repo: r.clone() })], 3).unwrap();
        let t = std::time::Instant::now();
        let runs = (0..6).map(|i| inv.run(InvestigateArgs { question: format!("q{i}"), context: String::new() }));
        let results = futures::future::join_all(runs).await;
        println!("6 investigations, 300 ms each, 3 slots: {:.2}s, all ok: {}", t.elapsed().as_secs_f64(), results.iter().all(|r| r.is_ok()));
    }
}
