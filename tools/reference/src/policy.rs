//! Permissions: every tool call is allowed, sent to a person, or denied, by explicit rules.
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug)]
pub struct Rule {
    pub tool: &'static str, // a tool name, or "*"
    pub decision: Decision,
    pub reason: &'static str,
    pub path_glob: Option<&'static str>,    // applies only if the call's path matches
    pub command_glob: Option<&'static str>, // applies only if the call's command matches
}

const fn rule(tool: &'static str, decision: Decision, reason: &'static str) -> Rule {
    Rule { tool, decision, reason, path_glob: None, command_glob: None }
}

/// First matching rule wins; the last rule matches everything.
pub const POLICY: &[Rule] = &[
    Rule { path_glob: Some("*.pem"), ..rule("*", Decision::Deny, "Credentials and keys are off limits.") },
    Rule { path_glob: Some("*.env*"), ..rule("*", Decision::Deny, "Environment files may contain secrets.") },
    Rule { path_glob: Some(".github/*"), ..rule("edit_file", Decision::Ask, "CI configuration affects everyone.") },
    Rule { command_glob: Some("*cargo add*"), ..rule("run_shell", Decision::Ask, "Adding dependencies changes the project.") },
    Rule { command_glob: Some("*rm -r*"), ..rule("run_shell", Decision::Ask, "Deleting files needs confirmation.") },
    rule("read_file", Decision::Allow, "Reading is safe."),
    rule("search_code", Decision::Allow, "Searching is safe."),
    rule("edit_file", Decision::Allow, "Edits happen in a disposable working copy."),
    rule("run_shell", Decision::Allow, "Commands run in the sandbox."),
    rule("*", Decision::Ask, "Not covered by the policy."),
];

/// Shell-style wildcard match: `*` matches any run of characters (including `/`), `?` one character.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1; // let the last * absorb one more character
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

pub fn decide(policy: &'static [Rule], tool: &str, args: &Value) -> &'static Rule {
    let field = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or("");
    let (path, command) = (field("path"), field("command"));
    policy
        .iter()
        .find(|r| {
            (r.tool == "*" || r.tool == tool)
                && r.path_glob.is_none_or(|g| glob_match(g, path))
                && r.command_glob.is_none_or(|g| glob_match(g, command))
        })
        .expect("the policy ends with a catch-all rule")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn catch_all_is_last() {
        let last = POLICY.last().unwrap();
        assert!(last.tool == "*" && last.path_glob.is_none() && last.command_glob.is_none());
    }

    #[test]
    fn decisions() {
        for (tool, args) in [
            ("read_file", json!({"path": "src/lib.rs"})),
            ("read_file", json!({"path": "deploy/key.pem"})),
            ("edit_file", json!({"path": ".env.local"})),
            ("edit_file", json!({"path": ".github/workflows/ci.yml"})),
            ("run_shell", json!({"command": "cargo test --offline"})),
            ("run_shell", json!({"command": "rm -rf target"})),
            ("run_shell", json!({"command": "find . -name target -exec rm -fr {} +"})),
            ("open_pull_request", json!({"title": "fix"})),
        ] {
            let r = decide(POLICY, tool, &args);
            println!("{tool:18} {:52} {:?}: {}", args.to_string(), r.decision, r.reason);
        }
        for (p, t) in [("*.pem", "a/b.pem"), ("*rm -r*", "rm -rf x"), ("*.env*", "src/.envrc"), ("?b", "ab"), ("*.pem", "pem")] {
            println!("glob {p:8} {t:10} {}", glob_match(p, t));
        }
    }
}
