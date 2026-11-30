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
