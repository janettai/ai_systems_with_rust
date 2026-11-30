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
