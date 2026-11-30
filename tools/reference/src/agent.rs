//! The agent loop: the model asks for tools, the harness decides and runs them.
use crate::claude::{Block, Client, ContentBlock, Message, OutputConfig, Request, Role, StopReason};
use crate::pricing::{Nanodollars, cost, price};
use crate::reliability::{CallError, RetryPolicy, call};
use crate::tools::{Tool, ToolError};
use futures::FutureExt;
use std::panic::AssertUnwindSafe;
use std::time::Duration;
use tokio::time::Instant;

/// Turn one tool_use block into its tool_result. Never fails: every problem becomes an error result.
pub async fn dispatch(tools: &[Box<dyn Tool>], id: &str, name: &str, input: &serde_json::Value) -> ContentBlock {
    let result = |content: String, is_error: bool| {
        ContentBlock::Known(Block::ToolResult { tool_use_id: id.to_string(), content, is_error })
    };
    let Some(tool) = tools.iter().find(|t| t.name() == name) else {
        let names: Vec<&str> = tools.iter().map(|t| t.name()).collect();
        return result(format!("Unknown tool {name:?}. Available: {}.", names.join(", ")), true);
    };
    match AssertUnwindSafe(tool.call(input)).catch_unwind().await {
        Ok(Ok(output)) => result(output, false),
        Ok(Err(ToolError::InvalidArgs(e))) => result(format!("Invalid arguments for {name}: {e}"), true),
        Ok(Err(ToolError::Failed(e))) => result(e, true),
        Err(_panic) => result(format!("Internal error in {name}. This is not your mistake."), true),
    }
}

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

#[derive(Debug, Clone)]
pub struct Limits {
    pub max_turns: u32,
    pub max_time: Duration,
    pub max_cost: Nanodollars,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { max_turns: 30, max_time: Duration::from_secs(600), max_cost: Nanodollars(2_000_000_000) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ending {
    Done,
    TurnLimit,
    TimeLimit,
    Budget,
    Refused,
    Truncated,
    Unexpected(Option<StopReason>), // a stop reason this loop doesn't handle
}

#[derive(Debug)]
pub struct Outcome {
    pub ending: Ending,
    pub answer: String,
    pub turns: u32,
    pub cost: Nanodollars,
    pub messages: Vec<Message>, // the whole trajectory
}

pub const AGENT_SYSTEM: &str = "\
You are tern, a coding assistant working in a Rust repository through tools. \
Investigate before changing anything: run the failing test to see the failure, then \
read the code involved. You can't edit files yet, so finish by explaining the cause of \
the failure with file and line references, and the change you'd make.";

pub async fn run_agent(client: &Client, tools: &[Box<dyn Tool>], task: &str, limits: &Limits) -> Result<Outcome, CallError> {
    let definitions = tools.iter().map(|t| t.definition()).collect();
    let mut request = Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 32_000,
        system: Some(AGENT_SYSTEM.into()),
        messages: vec![Message::user(task)],
        output_config: Some(OutputConfig::default()),
        tools: definitions,
        ..Request::default()
    };
    let start = Instant::now();
    let mut spent = Nanodollars::default();
    for turn in 1..=limits.max_turns {
        let response = call(client, &request, &RetryPolicy::default()).await?;
        spent += price(&response.model).map(|p| cost(p, &response.usage)).unwrap_or_default();
        let answer = response.text();
        let calls: Vec<(String, String, serde_json::Value)> = response
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Known(Block::ToolUse { id, name, input }) => Some((id.clone(), name.clone(), input.clone())),
                _ => None,
            })
            .collect();
        request.messages.push(Message { role: Role::Assistant, content: response.content });

        let end = |ending, answer: String, request: Request| {
            Ok(Outcome { ending, answer, turns: turn, cost: spent, messages: request.messages })
        };
        match response.stop_reason {
            Some(StopReason::ToolUse) if calls.is_empty() => {
                // tool_use with no tool call we can read: a block type we don't understand
                return end(Ending::Unexpected(Some(StopReason::ToolUse)), answer, request);
            }
            Some(StopReason::ToolUse) => {}
            Some(StopReason::EndTurn) => return end(Ending::Done, answer, request),
            Some(StopReason::Refusal) => return end(Ending::Refused, String::new(), request),
            Some(StopReason::MaxTokens) => return end(Ending::Truncated, answer, request), // never run cut-off calls
            Some(StopReason::PauseTurn) => continue, // re-send as is; the server resumes its turn
            other @ (Some(StopReason::StopSequence | StopReason::Other) | None) => {
                return end(Ending::Unexpected(other), answer, request);
            }
        }

        let results = run_turn(tools, &calls).await;
        request.messages.push(Message { role: Role::User, content: results });

        if spent >= limits.max_cost {
            return Ok(Outcome { ending: Ending::Budget, answer: String::new(), turns: turn, cost: spent, messages: request.messages });
        }
        if start.elapsed() >= limits.max_time {
            return Ok(Outcome { ending: Ending::TimeLimit, answer: String::new(), turns: turn, cost: spent, messages: request.messages });
        }
    }
    Ok(Outcome { ending: Ending::TurnLimit, answer: String::new(), turns: limits.max_turns, cost: spent, messages: request.messages })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{ListFiles, ReadFile, TypedTool};
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A fake Messages API: answers each request with the next scripted body, and records requests.
    async fn fake(script: Vec<String>) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = seen.clone();
        tokio::spawn(async move {
            for body in script {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 65536];
                loop {
                    let n = sock.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    if let Some(h) = text.find("\r\n\r\n") {
                        let len: usize = text[..h].lines().find_map(|l| l.to_lowercase().strip_prefix("content-length: ").map(|v| v.trim().parse().unwrap())).unwrap_or(0);
                        if buf.len() >= h + 4 + len { s.lock().unwrap().push(serde_json::from_slice(&buf[h + 4..h + 4 + len]).unwrap()); break; }
                    }
                    if n == 0 { break; }
                }
                let resp = format!("HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
        });
        (format!("http://{addr}"), seen)
    }

    fn resp(content: serde_json::Value, stop: &str) -> String {
        serde_json::json!({"id":"msg","model":"claude-opus-5-5","content":content,"stop_reason":stop,
            "usage":{"input_tokens":1000,"output_tokens":100}}).to_string()
    }

    struct Panics;
    impl TypedTool for Panics {
        type Args = crate::tools::PathArgs;
        const NAME: &'static str = "panics";
        const DESCRIPTION: &'static str = "always panics";
        async fn run(&self, _: crate::tools::PathArgs) -> Result<String, ToolError> { panic!("bug in a tool") }
    }

    #[tokio::test]
    async fn loop_against_scripted_model() {
        let repo = std::env::temp_dir().join("tern-agent-test");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn parse(s: &str) -> Option<u32> {\n    s.parse().ok()\n}\n").unwrap();
        let script = vec![
            resp(serde_json::json!([{"type":"thinking","thinking":"","signature":"s1"},
                {"type":"tool_use","id":"toolu_1","name":"list_files","input":{"directory":"src"}},
                {"type":"tool_use","id":"toolu_2","name":"read_file","input":{"path":"src/lib.rs"}},
                {"type":"tool_use","id":"toolu_3","name":"read_file","input":{"path":"../../etc/hosts"}},
                {"type":"tool_use","id":"toolu_4","name":"edit_file","input":{"path":"src/lib.rs"}},
                {"type":"tool_use","id":"toolu_5","name":"read_file","input":{"file":"src/lib.rs"}},
                {"type":"tool_use","id":"toolu_6","name":"panics","input":{"path":"x"}}]), "tool_use"),
            resp(serde_json::json!([{"type":"text","text":"parse returns None on empty input (src/lib.rs:2)."}]), "end_turn"),
        ];
        let (url, seen) = fake(script).await;
        let client = Client::new("k", url);
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(ListFiles { repo: repo.clone() }), Box::new(ReadFile { repo: repo.clone() }), Box::new(Panics)];
        let out = run_agent(&client, &tools, "Why does parse fail?", &Limits::default()).await.unwrap();
        println!("ending {:?}, turns {}, cost {}, answer {:?}", out.ending, out.turns, out.cost, out.answer);
        let requests: Vec<serde_json::Value> = seen.lock().unwrap().clone();
        let second = &requests[1];
        let results = &second["messages"][2]["content"];
        for r in results.as_array().unwrap() {
            let c = r["content"].as_str().unwrap();
            let short: String = c.chars().take(90).collect();
            println!("{} is_error={} {:?}", r["tool_use_id"], r.get("is_error").and_then(|v| v.as_bool()).unwrap_or(false), short);
        }
        println!("tools sent: {}", requests[0]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>().join(", "));
        println!("schema: {}", requests[0]["tools"][1]["input_schema"]);
    }

    #[tokio::test]
    async fn turn_limit() {
        let call = |i: u32| resp(serde_json::json!([{"type":"tool_use","id":format!("toolu_{i}"),"name":"list_files","input":{"directory":"."}}]), "tool_use");
        let (url, _) = fake((1..=3).map(call).collect()).await;
        let repo = std::env::temp_dir().join("tern-agent-test");
        let tools: Vec<Box<dyn Tool>> = vec![Box::new(ListFiles { repo })];
        let out = run_agent(&Client::new("k", url), &tools, "loop forever", &Limits { max_turns: 3, ..Limits::default() }).await.unwrap();
        println!("ending {:?} after {} turns, {} messages", out.ending, out.turns, out.messages.len());
    }
}
