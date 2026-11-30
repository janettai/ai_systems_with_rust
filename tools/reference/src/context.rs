//! Context engineering: a frozen prefix, server-side trimming, and visible cache behaviour.
use crate::claude::{
    CacheControl, ContentBlock, ContextEdit, ContextManagement, Keep, Message, OutputConfig, Request, Role, System,
    SystemBlock, Threshold, ToolSpec, Usage,
};
use crate::pricing::Nanodollars;
use crate::tools::Tool;
use std::sync::OnceLock;

/// Tools and system prompt: built once per process, in a fixed order, never changed.
pub struct Prefix {
    pub tools: Vec<ToolSpec>,
    pub system: System,
}

pub fn agent_prefix(tools: &[Box<dyn Tool>], system_prompt: &str) -> &'static Prefix {
    static PREFIX: OnceLock<Prefix> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let mut definitions: Vec<ToolSpec> = tools.iter().map(|t| t.definition()).collect();
        definitions.sort_by(|a, b| a.name().cmp(b.name())); // deterministic, whatever order the caller used
        let system = System::Blocks(vec![SystemBlock {
            text: system_prompt.to_string(),
            cache_control: Some(CacheControl::default()), // explicit breakpoint: end of the static prefix
        }]);
        Prefix { tools: definitions, system }
    })
}

#[derive(Debug, Clone)]
pub struct ContextPolicy {
    pub clear_trigger: u64, // input tokens at which old tool results start being cleared
    pub keep_recent_results: u32,
    pub clear_at_least: u64,
    pub compact: bool, // summarize near the context limit
}

impl Default for ContextPolicy {
    fn default() -> Self {
        ContextPolicy { clear_trigger: 80_000, keep_recent_results: 5, clear_at_least: 20_000, compact: true }
    }
}

pub fn build_agent_request(prefix: &Prefix, messages: Vec<Message>, policy: &ContextPolicy) -> Request {
    let mut edits = vec![ContextEdit::ClearToolUses {
        trigger: Threshold { value: policy.clear_trigger },
        keep: Keep { value: policy.keep_recent_results },
        clear_at_least: Threshold { value: policy.clear_at_least },
    }];
    let mut betas = vec!["context-management-2025-06-27".to_string()];
    if policy.compact {
        edits.push(ContextEdit::Compact);
        betas.push("compact-2026-01-12".into());
    }
    Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 32_000,
        system: Some(prefix.system.clone()),
        messages,
        output_config: Some(OutputConfig::default()),
        tools: prefix.tools.clone(),
        cache_control: Some(CacheControl::default()), // automatic breakpoint on the growing tail
        context_management: Some(ContextManagement { edits }),
        betas,
        ..Request::default()
    }
}

/// Tool results, plus a short harness note appended after them (never edited later).
pub fn tool_results_message(mut results: Vec<ContentBlock>, spent: Nanodollars, budget: Nanodollars) -> Message {
    results.push(ContentBlock::text(format!("[harness] Budget used: {spent} of {budget}.")));
    Message { role: Role::User, content: results }
}

pub fn context_line(turn: u32, u: &Usage) -> String {
    let (read, write) = (u.cache_read_input_tokens, u.cache_creation_input_tokens);
    let total = read + write + u.input_tokens;
    let hit = if total == 0 { 0.0 } else { 100.0 * read as f64 / total as f64 };
    format!("[turn {turn}: {total} input tokens, {hit:.0}% from cache, {} output]", u.output_tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::{cost, price};

    #[test]
    fn caching_arithmetic() {
        let p = price("claude-opus-5-5").unwrap();
        let input = |k: u64| 6_200 + (k - 1) * 3_100; // prefix + task, then 600 output + 2,500 results per turn
        let (mut uncached, mut cached) = (Usage::default(), Usage::default());
        for k in 1..=30 {
            uncached.input_tokens += input(k);
            uncached.output_tokens += 600;
            cached.output_tokens += 600;
            if k == 1 { cached.cache_creation_input_tokens += input(1) } else {
                cached.cache_read_input_tokens += input(k - 1);
                cached.cache_creation_input_tokens += input(k) - input(k - 1);
            }
        }
        println!("last turn {}, total input {}", input(30), uncached.input_tokens);
        println!("uncached {} ; cached {} (read {}, written {})", cost(p, &uncached), cost(p, &cached), cached.cache_read_input_tokens, cached.cache_creation_input_tokens);
    }

    #[test]
    fn request_shape_and_prefix() {
        let tools: Vec<Box<dyn Tool>> = vec![
            Box::new(crate::tools::ReadFile { repo: ".".into() }),
            Box::new(crate::tools::ListFiles { repo: ".".into() }),
        ];
        let prefix = agent_prefix(&tools, "You are tern.");
        let one = build_agent_request(prefix, vec![Message::user("Make the parser tests pass.")], &ContextPolicy::default());
        let mut msgs = one.messages.clone();
        msgs.push(Message { role: Role::Assistant, content: vec![ContentBlock::text("ok")] });
        msgs.push(Message::user("next"));
        let two = build_agent_request(prefix, msgs, &ContextPolicy::default());
        let (a, b) = (serde_json::to_value(&one).unwrap(), serde_json::to_value(&two).unwrap());
        let n = a["messages"].as_array().unwrap().len();
        let same = a["tools"] == b["tools"] && a["system"] == b["system"]
            && a["messages"].as_array().unwrap()[..] == b["messages"].as_array().unwrap()[..n];
        println!("tools, system and earlier messages identical in the next request: {same}");
        let v = serde_json::to_value(&one).unwrap();
        println!("system: {}", v["system"]);
        println!("cache_control: {}", v["cache_control"]);
        println!("context_management: {}", v["context_management"]);
        println!("tools order: {:?}", v["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect::<Vec<_>>());
        println!("betas (header, not body): {:?}; in body: {}", one.betas, v.get("betas").is_some());
        println!("{}", context_line(3, &Usage { input_tokens: 10, output_tokens: 410, cache_read_input_tokens: 9_450, cache_creation_input_tokens: 3_110, ..Default::default() }));
    }
}
