//! Shipping: one validated configuration, and tern as an MCP server.
use crate::claude::Effort;
use crate::pricing::Nanodollars;
use futures::future::BoxFuture;
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::{Json, ServerHandler, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Arc;

/// Everything that changes between environments. Unknown keys are errors, not ignored.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TernConfig {
    pub model: String,
    pub subagent_model: String,
    pub effort: Effort,
    pub max_turns: u32,
    pub max_cost_cents: u64,
    pub sandbox_image: String, // prebuilt with vendored dependencies (chapter 15)
    pub sandbox_network: bool,
    pub approval_timeout_s: u64,
    pub transcript_retention_days: u32,
    pub allowed_outbound_hosts: Vec<String>,
}

impl Default for TernConfig {
    fn default() -> Self {
        TernConfig {
            model: "claude-opus-5-5".into(),
            subagent_model: "claude-sonnet-5-5".into(),
            effort: Effort::Medium,
            max_turns: 80,
            max_cost_cents: 300,
            sandbox_image: "tern-sandbox:rust".into(),
            sandbox_network: false,
            approval_timeout_s: 300,
            transcript_retention_days: 14,
            allowed_outbound_hosts: vec!["github.com".into(), "crates.io".into()],
        }
    }
}

impl TernConfig {
    /// What types can't say: ranges, and models the pricing table knows.
    pub fn problems(&self) -> Vec<String> {
        let mut p = Vec::new();
        if !(1..=500).contains(&self.max_turns) {
            p.push(format!("max_turns must be 1–500, not {}", self.max_turns));
        }
        if self.max_cost_cents == 0 {
            p.push("max_cost_cents must be positive".into());
        }
        if self.approval_timeout_s < 10 {
            p.push(format!("approval_timeout_s must be at least 10, not {}", self.approval_timeout_s));
        }
        if !(1..=90).contains(&self.transcript_retention_days) {
            p.push(format!("transcript_retention_days must be 1–90, not {}", self.transcript_retention_days));
        }
        for m in [&self.model, &self.subagent_model] {
            if crate::pricing::price(m).is_none() {
                p.push(format!("no price for model {m:?}: costs couldn't be capped"));
            }
        }
        p
    }

    pub fn max_cost(&self) -> Nanodollars {
        Nanodollars(self.max_cost_cents * 10_000_000)
    }
}

pub fn load_config(path: &Path) -> anyhow::Result<TernConfig> {
    let text = std::fs::read_to_string(path)?;
    let config: TernConfig = serde_json::from_str(&text).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    let problems = config.problems();
    anyhow::ensure!(problems.is_empty(), "{}: {}", path.display(), problems.join("; "));
    Ok(config)
}

/// What a finished `tern fix` run hands back. The fields are the tool's output schema.
#[derive(Debug, Serialize, JsonSchema)]
pub struct FixResult {
    pub run_id: String,
    /// done, budget, turn_limit, time_limit, refused or truncated
    pub outcome: String,
    /// From the harness's verification (chapter 13), not from the model's explanation.
    pub tests_passed: bool,
    /// Unified diff of the proposed change; empty if none.
    pub diff: String,
    pub explanation: String,
    pub cost_usd: f64,
}

/// The core the MCP server calls: chapters 7–17 in production, a stand-in in tests.
pub trait Core: Send + Sync {
    fn ask(&self, question: String) -> BoxFuture<'_, anyhow::Result<String>>;
    fn fix(&self, task: String, budget: Nanodollars) -> BoxFuture<'_, anyhow::Result<FixResult>>;
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AskArgs {
    /// A question about the code in the current repository.
    pub question: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FixArgs {
    /// What's wrong, and how to tell when it's fixed (a failing test, if there is one).
    pub task: String,
    /// The most this run may cost, in US dollars. Capped by tern's own configuration.
    #[serde(default = "default_fix_budget")]
    pub max_cost_usd: f64,
}

fn default_fix_budget() -> f64 {
    2.0
}

#[derive(Clone)]
pub struct TernMcp {
    config: Arc<TernConfig>,
    core: Arc<dyn Core>,
    tool_router: ToolRouter<Self>,
}

#[tool_router(router = tool_router)]
impl TernMcp {
    pub fn new(config: TernConfig, core: Arc<dyn Core>) -> Self {
        TernMcp { config: Arc::new(config), core, tool_router: Self::tool_router() }
    }

    /// Answer a question about the code in the current repository, citing files and lines.
    #[tool(annotations(read_only_hint = true, open_world_hint = false))]
    async fn tern_ask(&self, Parameters(args): Parameters<AskArgs>) -> Result<String, String> {
        self.core.ask(args.question).await.map_err(|e| format!("{e:#}"))
    }

    /// Investigate and fix a problem in a separate working copy, verify it with the test suite,
    /// and return the proposed diff. Does not modify the repository: apply the diff to accept it.
    #[tool(annotations(read_only_hint = true, idempotent_hint = false, open_world_hint = false))]
    async fn tern_fix(&self, Parameters(args): Parameters<FixArgs>) -> Result<Json<FixResult>, String> {
        if !(args.max_cost_usd.is_finite() && args.max_cost_usd > 0.0) {
            return Err(format!("max_cost_usd must be a positive number, not {}", args.max_cost_usd));
        }
        let asked = Nanodollars((args.max_cost_usd * 1e9).min(u64::MAX as f64) as u64);
        let budget = asked.min(self.config.max_cost()); // the caller can lower it, never raise it
        self.core.fix(args.task, budget).await.map(Json).map_err(|e| format!("{e:#}"))
    }
}

#[tool_handler(
    router = self.tool_router,
    name = "tern",
    instructions = "tern answers questions about a Rust repository and proposes fixes. Fixes are returned as diffs for review; tern never changes the repository itself."
)]
impl ServerHandler for TernMcp {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::Usage;
    use crate::pricing::{cost, price};
    use rmcp::ServiceExt;
    use rmcp::model::CallToolRequestParams;

    struct StandIn;
    impl Core for StandIn {
        fn ask(&self, q: String) -> BoxFuture<'_, anyhow::Result<String>> {
            Box::pin(async move { Ok(format!("(stand-in answer to {q:?})")) })
        }
        fn fix(&self, task: String, budget: Nanodollars) -> BoxFuture<'_, anyhow::Result<FixResult>> {
            Box::pin(async move {
                Ok(FixResult { run_id: "7f3a".into(), outcome: "done".into(), tests_passed: true, diff: String::new(),
                    explanation: format!("stand-in for {task:?}, budget {budget}"), cost_usd: 0.0 })
            })
        }
    }

    #[test]
    fn configuration() {
        let dir = std::env::temp_dir().join(format!("tern-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in [
            ("ok", r#"{"effort": "high", "max_cost_cents": 200}"#),
            ("typo", r#"{"max_cost_cent": 200}"#),
            ("effort", r#"{"effort": "extreme"}"#),
            ("ranges", r#"{"max_turns": 0, "approval_timeout_s": 3, "model": "claude-opus-9"}"#),
        ] {
            let p = dir.join(format!("{name}.json"));
            std::fs::write(&p, body).unwrap();
            match load_config(&p) {
                Ok(c) => println!("{name}: ok, effort {:?}, cap {}", c.effort, c.max_cost()),
                Err(e) => println!("{name}: {}", e.to_string().replace(&dir.display().to_string(), "…")),
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn mcp_round_trip() -> anyhow::Result<()> {
        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        let server = TernMcp::new(TernConfig::default(), Arc::new(StandIn));
        tokio::spawn(async move { server.serve(server_io).await?.waiting().await?; anyhow::Ok(()) });
        let client = ().serve(client_io).await?;
        for t in client.list_all_tools().await? {
            let read_only = t.annotations.as_ref().and_then(|a| a.read_only_hint);
            println!("{} | read-only: {read_only:?} | input: {}", t.name, serde_json::Value::Object((*t.input_schema).clone()));
            if let Some(out) = &t.output_schema {
                println!("   output schema keys: {:?}", out.get("properties").and_then(|p| p.as_object()).map(|p| p.keys().cloned().collect::<Vec<_>>()));
            }
        }
        for args in [serde_json::json!({"task": "fix the failing test", "max_cost_usd": 50}), serde_json::json!({"task": "x", "max_cost_usd": -1}), serde_json::json!({"task": "x", "budget": 9})] {
            let r = client.call_tool(CallToolRequestParams::new("tern_fix").with_arguments(args.as_object().unwrap().clone())).await;
            match r {
                Ok(r) => println!("{} -> is_error {:?}; structured {}; text {:?}", args, r.is_error, r.structured_content.map(|v| v["explanation"].clone()).unwrap_or_default(),
                    r.content.first().and_then(|c| c.as_text()).map(|t| t.text.chars().take(90).collect::<String>())),
                Err(e) => println!("{args} -> protocol error: {e}"),
            }
        }
        client.cancel().await?;
        Ok(())
    }

    #[test]
    fn capacity_and_cost() {
        let ask = cost(price("claude-opus-5-5").unwrap(), &Usage { input_tokens: 3_000, cache_read_input_tokens: 5_000, output_tokens: 600, ..Default::default() });
        let fix_day = Nanodollars(300 * 464_000_000);
        let ask_day = Nanodollars(1_000 * ask.0);
        println!("ask {ask}; fix/day {fix_day} month {}; ask/day {ask_day} month {}; total month {}",
            Nanodollars(fix_day.0 * 21), Nanodollars(ask_day.0 * 21), Nanodollars((fix_day.0 + ask_day.0) * 21));
        let per_minute = 300.0 * 0.25 / 60.0;
        let concurrent = per_minute * 4.0;
        println!("peak arrivals {per_minute}/min, concurrent {concurrent}, with 3x headroom {}", concurrent * 3.0);
    }
}
