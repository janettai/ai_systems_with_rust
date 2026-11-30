use schemars::JsonSchema;
use serde::Deserialize;
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// An exact line copied from the test output
    pub quote: String,
    /// What this line tells us, in one sentence
    pub meaning: String,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category { Assertion, Exception, ImportError, Timeout, Flaky, Environment, Unclear }
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Triage {
    /// 1 to 5 lines from the output that matter most
    pub evidence: Vec<Evidence>,
    pub files: Vec<String>,
    pub category: Category,
    pub summary: String,
    pub line: Option<u32>,
    pub needs_human: bool,
}
fn main() {
    println!("{}", serde_json::to_string_pretty(&schemars::schema_for!(Triage)).unwrap());
}
