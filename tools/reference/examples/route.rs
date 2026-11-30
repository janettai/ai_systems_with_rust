use schemars::JsonSchema;
use serde::Deserialize;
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
fn main() {
    println!("{}", serde_json::to_string_pretty(&schemars::schema_for!(Route)).unwrap());
    let r: Route = serde_json::from_str(r#"{"route":"review"}"#).unwrap(); println!("{r:?}");
    let r: Result<Route,_> = serde_json::from_str(r#"{"route":"review","clarifying_question":"x"}"#); println!("{r:?}");
    let r: Route = serde_json::from_str(r#"{"route":"question","target":null}"#).unwrap(); println!("{r:?}");
}
