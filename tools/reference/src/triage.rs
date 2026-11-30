//! `tern triage`: a structured diagnosis of a failing test run, checked against reality.
use crate::claude::{Client, ContentBlock, Effort, Error, Message, OutputConfig, Request, Role};
use schemars::JsonSchema;
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    /// An exact line copied from the test output
    pub quote: String,
    /// What this line tells us, in one sentence
    pub meaning: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Assertion,
    Exception,
    ImportError,
    Timeout,
    Flaky,
    Environment,
    Unclear,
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
pub struct Triage {
    /// 1 to 5 lines from the output that matter most
    pub evidence: Vec<Evidence>,
    /// Repository paths mentioned in the output that are likely involved
    pub files: Vec<String>,
    pub category: Category,
    /// What failed and the most likely cause, in two sentences at most
    pub summary: String,
    pub confidence: Confidence,
    /// True if the output doesn't contain enough to act on
    pub needs_human: bool,
}

pub const TRIAGE_SYSTEM: &str = "\
You diagnose failing test runs for a developer tool. The test output is in <output> \
tags. Quote evidence exactly as it appears, because the tool checks every quote \
against the output. List only files whose paths appear in the output. If the output \
doesn't show why the test failed (for example, it was cut off), use category \
\"unclear\" and set needs_human, rather than guessing a cause.";

/// A value that has passed its checks. Only this module can make one.
#[derive(Debug, Clone)]
pub struct Checked<T>(T);

impl<T> std::ops::Deref for Checked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

pub fn validate(t: &Triage, output: &str, repo: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    let mut check = |ok: bool, message: String| {
        if !ok {
            errors.push(message);
        }
    };
    let lines: HashSet<&str> = output.lines().map(str::trim).collect();
    for ev in &t.evidence {
        check(lines.contains(ev.quote.trim()), format!("quote not found in output: {:?}", ev.quote));
    }
    check((1..=5).contains(&t.evidence.len()), format!("expected 1-5 evidence lines, got {}", t.evidence.len()));
    match repo.canonicalize() {
        Ok(root) => {
            for f in &t.files {
                match root.join(f).canonicalize() {
                    Ok(path) => check(path.starts_with(&root), format!("path escapes the repository: {f}")),
                    Err(_) => check(false, format!("file does not exist: {f}")),
                }
            }
        }
        Err(e) => check(false, format!("repository not readable: {e}")),
    }
    check(
        !(t.category == Category::Unclear && t.confidence == Confidence::High),
        "unclear category with high confidence".into(),
    );
    check(!(t.needs_human && t.confidence == Confidence::High), "needs_human with high confidence".into());
    errors
}

pub fn check(t: Triage, output: &str, repo: &Path) -> Result<Checked<Triage>, Vec<String>> {
    let errors = validate(&t, output, repo);
    if errors.is_empty() { Ok(Checked(t)) } else { Err(errors) }
}

#[derive(Debug, thiserror::Error)]
pub enum TriageError {
    #[error(transparent)]
    Api(#[from] Error),
    #[error("triage failed validation: {}", .0.join("; "))]
    Invalid(Vec<String>),
}

pub async fn triage(client: &Client, output: &str, repo: &Path, attempts: usize) -> Result<Checked<Triage>, TriageError> {
    let mut messages = vec![Message::user(format!("<output>\n{output}\n</output>"))];
    let mut errors = Vec::new();
    for _ in 0..attempts {
        let request = Request {
            model: "claude-opus-5-5".into(),
            max_tokens: 8_000,
            system: Some(TRIAGE_SYSTEM.into()),
            messages: messages.clone(),
            output_config: Some(OutputConfig { effort: Effort::Medium, ..Default::default() }),
            ..Request::default()
        };
        let (result, response) = client.parse::<Triage>(&request).await?;
        match check(result, output, repo) {
            Ok(checked) => return Ok(checked),
            Err(e) => errors = e,
        }
        messages.push(Message { role: Role::Assistant, content: response.content });
        messages.push(Message::user(format!(
            "Your diagnosis failed these checks:\n- {}\nCorrect it using only what's in the output.",
            errors.join("\n- ")
        )));
    }
    Err(TriageError::Invalid(errors))
}

#[cfg(test)]
mod tests {
    use super::*;
    const OUT: &str = "FAILED tests/parse.rs::empty_header\nthread 'empty_header' panicked at src/parser.rs:42:9:\nassertion `left == right` failed\n  left: None\n right: Some(\"\")\n";

    fn good() -> Triage {
        Triage {
            evidence: vec![Evidence { quote: "assertion `left == right` failed".into(), meaning: "x".into() }],
            files: vec!["src/parser.rs".into()],
            category: Category::Assertion, summary: "s".into(), confidence: Confidence::High, needs_human: false,
        }
    }

    #[test]
    fn validator_cases() {
        let dir = std::env::temp_dir().join("tern-triage-test");
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/parser.rs"), "").unwrap();
        assert!(validate(&good(), OUT, &dir).is_empty());
        let mut t = good(); t.evidence[0].quote = "assertion failed".into();
        println!("{:?}", validate(&t, OUT, &dir));
        let mut t = good(); t.files = vec!["../../etc/passwd".into(), "src/lexer.rs".into()];
        println!("{:?}", validate(&t, OUT, &dir));
        let mut t = good(); t.category = Category::Unclear; t.needs_human = true;
        println!("{:?}", validate(&t, OUT, &dir));
        let mut t = good(); t.evidence.clear();
        println!("{:?}", validate(&t, OUT, &dir));
    }

    #[derive(Deserialize, JsonSchema)]
    #[allow(dead_code)]
    struct Limits { /// Short title
        #[schemars(length(max = 80))] title: String, line: Option<u32>, count: u8 }

    #[test]
    fn schema_transform() {
        let s = crate::schema::output_schema::<Limits>();
        println!("{}", serde_json::to_string_pretty(&s).unwrap());
        let r: Result<Limits, _> = serde_json::from_str(r#"{"title":"t","line":-3,"count":1}"#);
        println!("{}", r.err().unwrap());
        let r: Result<Limits, _> = serde_json::from_str(r#"{"title":"t","line":null,"count":300}"#);
        println!("{}", r.err().unwrap());
        let order: Vec<_> = crate::schema::output_schema::<Triage>()["properties"].as_object().unwrap().keys().cloned().collect();
        println!("{order:?}");
    }
}
#[cfg(test)]
mod escape {
    #[test]
    fn escape() {
        let dir = std::env::temp_dir().join("tern-triage-test");
        let t = super::Triage { files: vec!["../../../../../../../../etc/hosts".into()], ..super::tests_good() };
        println!("{:?}", super::validate(&t, "", &dir));
    }
}
#[cfg(test)]
fn tests_good() -> Triage { Triage { evidence: vec![Evidence{quote:"".into(), meaning:"".into()}], files: vec![], category: Category::Assertion, summary: "".into(), confidence: Confidence::Low, needs_human: false } }
