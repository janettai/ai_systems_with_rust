//! Context engineering: a frozen prefix, server-side trimming, and visible cache behaviour.
use crate::claude::{
    CacheControl, ContentBlock, ContextEdit, ContextManagement, Keep, Message, OutputConfig, Request, Role, System,
    SystemBlock, Threshold, ToolDefinition, Usage,
};
use crate::pricing::Nanodollars;
use crate::tools::Tool;
use std::sync::OnceLock;

/// Tools and system prompt: built once per process, in a fixed order, never changed.
pub struct Prefix {
    pub tools: Vec<ToolDefinition>,
    pub system: System,
}

pub fn agent_prefix(tools: &[Box<dyn Tool>], system_prompt: &str) -> &'static Prefix {
    static PREFIX: OnceLock<Prefix> = OnceLock::new();
    PREFIX.get_or_init(|| {
        let mut definitions: Vec<ToolDefinition> = tools.iter().map(|t| t.definition()).collect();
        definitions.sort_by(|a, b| a.name.cmp(&b.name)); // deterministic, whatever order the caller used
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
