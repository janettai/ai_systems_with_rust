# 4. Structured Output and Validation

## 1. Why This Exists

So far `tern` prints its answers for a person to read. People are forgiving: they skim past an odd phrase, notice when something looks wrong, and ask again. Programs aren't. The moment a model's output feeds into code, such as a router choosing a path, a dashboard counting categories, or an agent deciding which file to open, the output has to have a shape the code can rely on.

The old way was to ask nicely ("respond with JSON only") and parse what came back with regular expressions and retry loops. It mostly worked, which is the worst kind of working: it fails rarely, unpredictably, and in production. Current APIs can instead **constrain** the model's output to a JSON schema, so the response always parses and always has the declared shape.

That solves half the problem. Output can match a schema perfectly and still be wrong: a confident category for an ambiguous report, a file name that doesn't exist, a "quote" that isn't in the source. This chapter builds both halves: structured outputs for shape, and validation code for meaning. `tern` gains a `triage` command that turns a failing test's output into a structured diagnosis, and a validator that checks the diagnosis against reality before anything acts on it. Rust adds a third piece: a type that can only be constructed by the validator, so code that acts on a diagnosis can't be handed one that skipped the checks.

## 2. Mental Model

### Three layers of "valid"

![Three layers: the API guarantees the first two, your code owns the third](../diagrams/ch04-layers.svg)

1. **Syntax.** Is it parseable JSON? An unclosed brace or a trailing comment breaks everything downstream.
2. **Shape.** Does it match the schema? Required fields present, types right, enum values from the allowed set, no unexpected fields.
3. **Meaning.** Is it *true* and *consistent*? Does the cited file exist? Is the quoted line really in the log? Does "severity: low" fit a crash that loses data? Do the fields agree with each other?

Structured outputs guarantee layers 1 and 2. In Rust, deserializing into a type with serde checks them a second time for free: a response that somehow didn't match would fail to parse rather than produce a half-filled struct. Layer 3 can't be guaranteed by any API or any type, because it depends on facts about your world that only your code can check. Most of this chapter is about layer 3.

### How a schema constrains generation

Chapter 1 described generation as a loop: predict a distribution over the next token, sample one, append, repeat. **Constrained decoding** adds a step: before sampling, every token that would make the output violate the schema is removed from the distribution. If the schema says the next thing must be one of `"bug"`, `"flaky"` or `"environment"`, tokens that would start anything else simply can't be sampled.

![At each step, tokens that would break the schema are masked out](../diagrams/ch04-constrained.svg)

That's why the guarantee is real (it's enforced at generation, not checked afterwards) and it explains the most important consequence:

**A schema can force an answer the model wouldn't have given.** If the category field must be one of three values, the model must pick one, even when the honest answer is "I can't tell from this log". The constraint doesn't make the model more certain; it hides the uncertainty. So every schema that asks a judgment question needs a way to say "unknown", "not enough information" or "none of these", and code that handles that answer.

### Field order is generation order

The model writes JSON fields in schema order, one token at a time, and each field is generated with all earlier fields already in its context. A field can depend on the ones before it but not on the ones after. Put fields that gather evidence (quotes from the input, the files involved) before the fields that draw conclusions from them (category, severity). That way, the conclusion is written with its evidence already on the page.

In Rust, "schema order" should mean "the order of the fields in the struct". Section 9 shows a default that quietly makes it alphabetical instead.

One caution: don't add a field asking the model to write out its reasoning or "chain of thought". Current models already reason before answering (chapter 1's thinking blocks), and asking them to reproduce that reasoning as output duplicates work and can trigger a refusal. Quoting evidence *from the input* is different: it's checkable, and section 5 checks it.

## 3. The Interface

### JSON outputs

`output_config.format` constrains the response text to a JSON schema:

```json
"output_config": {
  "effort": "low",
  "format": {
    "type": "json_schema",
    "schema": {
      "type": "object",
      "properties": {
        "category": {"type": "string", "enum": ["bug", "feature_request", "question", "unclear"]},
        "component": {"type": ["string", "null"]}
      },
      "required": ["category", "component"],
      "additionalProperties": false
    }
  }
}
```

When `stop_reason` is `end_turn`, the text block in the response is JSON matching that schema. Our `OutputConfig` gains the field, and both it and `Effort` now derive `Default` (`Medium`, which is also the API's default on Opus 5.5), so a config that only sets effort is written `OutputConfig { effort: Effort::Low, ..Default::default() }`:

<!-- check: in claude.rs -->
```rust
#[derive(Debug, Clone, Default, Serialize)]
pub struct OutputConfig {
    pub effort: Effort,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<OutputFormat>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputFormat {
    JsonSchema { schema: serde_json::Value },
}
```

(Update chapters 1–3's `OutputConfig { effort }` literals the same way; the compiler will list every one.)

### Schemas from types

Writing schemas by hand duplicates the struct you'll parse into, and the two drift apart. The `schemars` crate derives a JSON schema from a Rust type, reading the same serde attributes the deserializer uses, and turning doc comments into `description`s:

```rust
# use serde::Deserialize;
use schemars::JsonSchema;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct Classification {
    category: ClassCategory,
    /// The part of the product the report is about, if it says
    component: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum ClassCategory {
    Bug,
    FeatureRequest,
    Question,
    Unclear,
}
```

An enum of unit variants becomes a string `enum`, `rename_all` and all; `Option<String>` becomes `["string", "null"]`; `deny_unknown_fields` becomes `"additionalProperties": false`. Doc comments are part of the prompt now: the model reads each field's `description` attached to the exact field it governs.

### What a schema can say

Structured outputs support a subset of JSON Schema. Supported: the basic types, `enum`, `const`, `anyOf`, `allOf`, `$ref` and definitions, and common string formats (`date`, `date-time`, `email`, `uri`, `uuid` and others). Every object must have `"additionalProperties": false`. **Not** supported: recursive schemas, numeric bounds (`minimum`, `maximum`), string lengths (`minLength`, `maxLength`) and complex array constraints.

`schemars` was written for JSON Schema in general, not for this subset, so its output needs adjusting. A `u32` field comes out as `{"type": "integer", "format": "uint32", "minimum": 0}`: a format the API doesn't know and a bound it can't enforce. An `Option` field is left out of `required`, so the model may omit it entirely. Rather than fight each case, `tern` post-processes every schema in one place:

<!-- check: in schema.rs -->
```rust
//! JSON schemas for structured outputs, derived from Rust types.
use schemars::JsonSchema;
use serde_json::{Map, Value};

/// Keywords structured outputs can't enforce during generation. They're moved into the
/// description, so the model is told about them, and must be checked after parsing.
const UNENFORCED: &[&str] = &[
    "minimum", "maximum", "exclusiveMinimum", "exclusiveMaximum",
    "minLength", "maxLength", "minItems", "maxItems", "multipleOf",
];

const FORMATS: &[&str] = &[
    "date", "date-time", "time", "duration", "email", "hostname", "uri", "ipv4", "ipv6", "uuid",
];

/// The schema for `T`, tightened for structured outputs: every object closed and fully
/// required, unsupported keywords moved into descriptions.
pub fn output_schema<T: JsonSchema>() -> Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(T)).expect("schemas serialize");
    if let Some(root) = schema.as_object_mut() {
        root.remove("$schema");
        root.remove("title");
    }
    tighten(&mut schema);
    schema
}

fn tighten(node: &mut Value) {
    match node {
        Value::Object(obj) => {
            if let Some(Value::Object(props)) = obj.get("properties") {
                let all: Vec<Value> = props.keys().map(|k| Value::String(k.clone())).collect();
                obj.insert("required".into(), Value::Array(all));
                obj.insert("additionalProperties".into(), Value::Bool(false));
            }
            move_unenforced(obj);
            for child in obj.values_mut() {
                tighten(child);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(tighten),
        _ => {}
    }
}

fn move_unenforced(obj: &mut Map<String, Value>) {
    let mut notes = Vec::new();
    for key in UNENFORCED {
        if let Some(v) = obj.remove(*key) {
            notes.push(format!("{key}: {v}"));
        }
    }
    if let Some(Value::String(f)) = obj.get("format") {
        if !FORMATS.contains(&f.as_str()) {
            obj.remove("format"); // e.g. "uint32": serde enforces the range when parsing
        }
    }
    if !notes.is_empty() {
        let note = format!("{{{}}}", notes.join(", "));
        let description = match obj.get("description").and_then(Value::as_str) {
            Some(d) => format!("{d} {note}"),
            None => note,
        };
        obj.insert("description".into(), Value::String(description));
    }
}
```

Run it on a small struct with a length limit, an optional `u32` and a `u8`:

```rust
# use serde::Deserialize;
# use schemars::JsonSchema;
#[derive(Deserialize, JsonSchema)]
struct Limits {
    /// Short title
    #[schemars(length(max = 80))]
    title: String,
    line: Option<u32>,
    count: u8,
}
```

and the schema `tern` sends is (key order within each object aside):

```json
{
  "type": "object",
  "properties": {
    "title": { "description": "Short title {maxLength: 80}", "type": "string" },
    "line":  { "type": ["integer", "null"], "description": "{minimum: 0}" },
    "count": { "type": "integer", "description": "{minimum: 0, maximum: 255}" }
  },
  "required": ["title", "line", "count"],
  "additionalProperties": false
}
```

Every property is now required, so the model always writes `line` and uses `null` for "not known", which is the honest-answer design from section 2 applied to optional fields. The bounds the API can't enforce are in the descriptions, where the model reads them as guidance. Which raises the question of who enforces them.

**Three kinds of constraint, three enforcers.** Know which of yours is which:

| Constraint | Enforced by | When |
|---|---|---|
| Types, required fields, enums, closed objects | the API (constrained decoding) | during generation |
| Integer ranges (`u8`, `u32`, non-negative) | serde, when parsing into the Rust type | after generation |
| String lengths, list sizes, anything about meaning | your validator | after parsing |

The middle row is a Rust bonus. A model can still write `"count": 300` (the API only knows it's an integer), and parsing fails with ``invalid value: integer `300`, expected u8``: an error, not a silently truncated value. The bottom row is entirely yours.

### When the guarantee doesn't apply

Check `stop_reason` first, as always:

- **`max_tokens`**: generation stopped mid-JSON. The output is truncated and won't parse.
- **`refusal`**: the model declined, and the output may not match the schema.

Two practical notes. The first request with a new schema is slower, because the schema is compiled into a constraint; compiled schemas are cached for 24 hours, so this is a one-time cost per schema. And structured outputs can't be combined with citations (chapter 7) or with prefilled responses.

### Strict tool inputs

When the model calls a tool (chapter 9), `"strict": true` on the tool definition applies the same constraint to the tool's arguments. Same schema rules, same guarantee, same `output_schema` function to build the schema.

## 4. Small Example

The client gets one generic method that does all of the above: attach `T`'s schema, send, check `stop_reason`, parse:

<!-- check: in claude.rs -->
```rust
    /// Constrain the response to `T`'s schema, then parse it into a `T`.
    pub async fn parse<T>(&self, request: &Request) -> Result<(T, Response), Error>
    where
        T: serde::de::DeserializeOwned + schemars::JsonSchema,
    {
        let mut request = request.clone();
        let config = request.output_config.get_or_insert_with(OutputConfig::default);
        config.format = Some(OutputFormat::JsonSchema { schema: crate::schema::output_schema::<T>() });
        let response = self.create(&request).await?;
        if response.stop_reason != Some(StopReason::EndTurn) {
            return Err(Error::Unusable(response.stop_reason));
        }
        let text: String = response.content.iter().filter_map(ContentBlock::as_text).collect();
        let value = serde_json::from_str(&text)?;
        Ok((value, response))
    }
```

The type parameter is the schema: `client.parse::<BugReport>(&request)` can only return a `BugReport`. It returns the raw `Response` too, because callers still want `usage` for cost and the content for retries. `Error` gains an `Unusable(Option<StopReason>)` variant for truncated and refused responses; a parse failure is the existing `Decode` variant.

Extracting a structured bug report from a user's free-text complaint, with honest room for "I don't know":

```rust
# use serde::Deserialize;
# use schemars::JsonSchema;
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BugReport {
    /// One sentence, in the reporter's terms
    pub summary: String,
    /// Empty if the report doesn't give any
    pub steps_to_reproduce: Vec<String>,
    /// What the reporter expected, if stated
    pub expected: Option<String>,
    /// What happened instead, if stated
    pub actual: Option<String>,
    /// unknown if the report doesn't say how much it affects the reporter
    pub severity: Severity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Blocker,
    Major,
    Minor,
    Unknown,
}

async fn extract(client: &Client, report: &str) -> Result<BugReport, Error> {
    let request = Request {
        model: "claude-opus-5-5".into(),
        max_tokens: 4_000,
        system: Some(
            "Extract a structured bug report from the user's message. Use only what the \
             message says; leave fields empty or null rather than inferring."
                .into(),
        ),
        messages: vec![Message::user(format!("<report>\n{report}\n</report>"))],
        output_config: Some(OutputConfig { effort: Effort::Low, ..Default::default() }),
        ..Request::default()
    };
    let (bug, _response) = client.parse::<BugReport>(&request).await?;
    Ok(bug)
}
```

Every field that might be absent from the input is an `Option` or a list that may be empty, and `Severity` has `Unknown`. Because `Severity` is a Rust enum, every `match` on it downstream has to say what `Unknown` means. You can't forget the honest answer exists.

## 5. Build and Run

`tern triage` reads a failing test run and produces a diagnosis that later chapters' agent will act on:

```console
$ cargo test parser 2>&1 | tern triage --repo .
```

The types put evidence first and conclusions last. With `schemars`, the struct *is* the schema, so field order in the struct is field order in generation:

<!-- check: in triage.rs -->
```rust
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
```

The API guarantees the shape. Now validate the meaning, against the actual test output and the actual repository:

<!-- check: in triage.rs -->
```rust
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
```

These checks are cheap, deterministic and specific to this tool. Each one turns a "the model usually does this" into "the code guarantees this": every quote really appears in the output, every file really exists inside the repository, and the fields don't contradict each other. Two details in the path check matter. `canonicalize` resolves `..` and symlinks and fails if the file doesn't exist, so one call does both jobs. And `Path::starts_with` compares whole components, so `/repo-evil/x` doesn't "start with" `/repo` the way a string comparison would say it does.

Unit tests for the validator need no model and no network: hand-write a good `Triage` and break one rule at a time. On a small test output, the reference crate's tests produce exactly the errors you'd hope for:

```text
["quote not found in output: \"assertion failed\""]
["file does not exist: ../../etc/passwd", "file does not exist: src/lexer.rs"]
["path escapes the repository: ../../../../../../../../etc/hosts"]
["unclear category with high confidence", "needs_human with high confidence"]
["expected 1-5 evidence lines, got 0"]
```

(The quote was a paraphrase of ``assertion `left == right` failed``. The first `../../etc/passwd` didn't resolve to a real file from the test directory, so it's reported as missing; climbing far enough to reach a file that exists, `/etc/hosts`, is reported as an escape.)

### Making "validated" a type

A list of errors is only useful if nobody skips the check. In Python that's a code-review rule. In Rust it can be a type: a wrapper whose only constructor is the validator.

<!-- check: in triage.rs -->
```rust
/// A value that has passed its checks. Only this module can make one.
#[derive(Debug, Clone)]
pub struct Checked<T>(T);

impl<T> std::ops::Deref for Checked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
```

<!-- check: in triage.rs -->
```rust
pub fn check(t: Triage, output: &str, repo: &Path) -> Result<Checked<Triage>, Vec<String>> {
    let errors = validate(&t, output, repo);
    if errors.is_empty() { Ok(Checked(t)) } else { Err(errors) }
}
```

The field of `Checked` is private, so code outside the `triage` module can't write `Checked(some_triage)`. `Deref` lets holders read every field (`diagnosis.files`) but not replace the value. Any function that acts on a diagnosis takes `&Checked<Triage>`, and from then on "this diagnosis was validated against this output and this repository" is something the compiler checks at every call site, not something a reviewer has to remember. It's the "parse, don't validate" idea: instead of checking a value and passing on the same type, turn it into a new type that records what was checked.

When validation fails, give the model one chance to fix it, telling it exactly what was wrong, then give up:

<!-- check: in triage.rs -->
```rust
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
```

The retry sends back the model's previous answer and the specific errors, so it isn't sampling blind. And the loop is bounded: if two attempts can't produce a diagnosis that survives the checks, the right output is an error that a human sees, not a third, fourth and fifth roll of the dice. The return type says it all: either a `Checked<Triage>` or a reason there isn't one.

**Try it.** Feed `tern triage` the output of a real failing test, then three degenerate inputs: output cut off before the error, output from a test that passed, and output containing a path that doesn't exist in your repository. What to look for: on the cut-off output, does it choose `unclear` and `needs_human`, or invent a cause? How often does the first attempt fail validation, and which check catches it? Does the retry fix it, or produce a different error?

## 6. What the Model Saw

The schema is part of the request, so the model sees it, and it costs tokens on every call. Print what `tern` sends:

```rust
fn show_schema() {
    println!("{}", serde_json::to_string_pretty(&output_schema::<Triage>()).unwrap());
}
```

The output has a `$defs` section for `Evidence`, `Category` and `Confidence`, a `properties` object with each field's type and the doc comments you wrote as `description`s, an `enum` for each Rust enum, and a `required` list naming every field. Those descriptions are instructions in the most precise position possible: attached to the exact field they govern. "An exact line copied from the test output" next to `quote` is more effective than the same sentence buried in a system prompt.

Notice what the model *didn't* see: the validation rules, and the `Checked` type. It was told quotes would be checked, but the checks themselves (set membership, `canonicalize`, `starts_with`) run in your code, on your machine, against facts the model has no access to. That asymmetry is the point. The prompt asks for good behaviour; the validator verifies it; the type system makes sure the verification happened.

On a retry, the model sees its own previous output followed by the list of failures, which is precise feedback about what to change.

## 7. What the Code Guarantees

**Guaranteed by the API (when `stop_reason` is `end_turn`):**

- **The output parses** as JSON.
- **It matches the schema's shape**: required fields present, types right, enum values from the declared set, no extra fields.

**Guaranteed by `tern`'s code:**

- **The schema matches the Rust type**, because it's derived from it, with the struct's field order.
- **Integer ranges hold**, because serde rejects a value that doesn't fit the field's type.
- **Every quoted evidence line appears verbatim in the test output.**
- **Every listed file exists and is inside the repository.** Nothing downstream will open `../../etc/passwd` because a model wrote it.
- **The fields don't contradict each other** in the ways the validator checks.
- **Nothing acts on an unvalidated diagnosis**, because acting requires a `Checked<Triage>` and only `check` makes one.
- **A diagnosis that fails validation twice is never returned.** The caller gets an error instead.

**Not guaranteed: the model only usually does it.**

- **That the category and summary are right.** A schema-valid, quote-backed diagnosis can still blame the wrong cause.
- **That "unclear" is used when it should be.** The option exists and the prompt asks for it; the model chooses.
- **That the evidence chosen is the most important.** The quotes are real; whether they're the right ones is judgment.
- **That confidence means anything calibrated.** "high" is the model's self-report, not a probability. Whether it correlates with being right is something to measure (chapter 8), not assume.
- **That length limits in descriptions are respected.** They're guidance; only a check after parsing enforces them.

## 8. Observe

**Count validation failures by kind.** Log every failed check with its message type ("quote not found", "file does not exist", "contradiction"). The distribution tells you where to improve: frequent missing quotes suggest the model paraphrases, so strengthen the field description; frequent missing files suggest it guesses paths from module names, so tell it to list only paths that appear verbatim. (Returning `Vec<String>` makes counting by kind awkward; exercise 5 turns the errors into an enum.)

**Watch the enum distribution.** Over a hundred triages, how often is each category chosen? What to look for: a category that's never chosen (maybe the description is unclear, or it's not needed); `unclear` chosen almost never (suspicious: are some inputs really ambiguous?) or very often (the inputs may be bad, or the threshold too cautious).

**Check confidence against outcomes.** When a developer confirms or corrects a diagnosis, record it. After enough cases, group by confidence: are "high" diagnoses right more often than "low" ones? If not, the field is decoration, and nothing should branch on it.

## 9. Break It

### Let the schema's fields sort themselves

Build the schema for `Triage` with `schemars` and `serde_json` as they come out of `cargo add`, and look at the order of `properties`:

```text
category, confidence, evidence, files, needs_human, summary
```

Alphabetical. `serde_json::Map` is a `BTreeMap` unless you enable serde_json's `preserve_order` feature, and `schemars` builds the schema in a `serde_json::Map`. The model now writes `category` and `confidence` first and gathers `evidence` afterwards, so the conclusion comes before the evidence, which is exactly the order section 2 warned against. Nothing fails: the schema is valid, the response parses, the validator passes. The only symptom is in the quality of the diagnoses, which you'd see only if you measured it.

The fix is one line in `Cargo.toml`:

```toml
serde_json = { version = "1", features = ["preserve_order"] }
```

With it, the reference crate's schema lists `evidence, files, category, summary, confidence, needs_human`: the struct's order. (Cargo features are unified across the dependency graph, so enabling it anywhere enables it everywhere. That's what you want here, and it also keeps the keys of transcripts and logs in the order they were written.) A test that asserts the property order of every schema you send costs three lines and turns this from an invisible quality bug into a failing build. Exercise 4 measures what the order changes.

### Take away "unclear"

Remove `Unclear` from `Category` and `needs_human` from `Triage`. Feed it output that's been cut off before the failure. What to look for: every response now has a confident-looking category, because the schema left no other option. Compare with the full schema on the same input. The constraint didn't make the model know more; it removed its way of saying it didn't know.

### Truncate the JSON

Set `max_tokens` to 300 and triage a long, noisy test output. What to look for: `stop_reason` is `max_tokens`, and `parse` returns `Error::Unusable(Some(MaxTokens))` instead of a half-built diagnosis. Without the `stop_reason` check, `serde_json::from_str` would fail with "EOF while parsing an object", an error that points nowhere near the cause.

### Trust a constraint the API doesn't enforce

Add `#[schemars(length(max = 80))]` to `summary` and ask for a diagnosis of a complicated failure. What to look for: the schema now says `{maxLength: 80}` in the description, the model usually respects it, and occasionally it doesn't, and nothing checks. If your code assumed the limit was enforced (a database column of 80 characters, say), the failure shows up somewhere far from the cause. Either express length as guidance and tolerate long values, or add the length check to `validate` and treat a violation as a retryable failure.

### Use a free-form string for a category

Change `category` to `String` with the doc comment "the kind of failure". Triage twenty failures. What to look for: synonyms. "assertion", "AssertionError", "assertion failure" and "failed assert" all mean the same thing to a person and four different things to a `HashMap<String, usize>`. Enums aren't just validation; they define the vocabulary, and in Rust they make every consumer handle every value.

## 10. Improve It

**Design schemas for honesty.** Every judgment field gets an explicit way out: `Unknown`, `Unclear`, `None`, an `Option` or an empty `Vec`. Then make sure code handles that answer as a first-class outcome, not an error. Rust's exhaustive `match` helps: an enum variant nobody handles is a compile error.

**Prefer enums to strings, and booleans to prose.** Anything code branches on should come from a closed set. Keep free text for what a human reads.

**Make evidence checkable.** Ask for quotes, line numbers or identifiers that code can verify against the input, and verify them. A claim with a verifiable anchor is worth far more than a claim with an eloquent justification.

**Put semantic checks in one function per schema, and its result in a type.** `validate(&result, inputs, world) -> Vec<Problem>` is easy to test with hand-written good and bad examples, without any model call. `Checked<T>` makes sure nothing downstream receives a value that skipped it.

**Bound retries and feed back specifics.** One or two retries with the exact errors, then fail loudly. Unbounded retries hide a broken prompt behind a growing bill.

**Don't parse prose.** If code needs a value, get it through a schema. If you find yourself reaching for the `regex` crate to read model output, that's the sign.

## 11. Exercises

1. Write the type for a code review comment: file, line, severity, the problem, a suggested fix. Which fields need an escape hatch? Which can code verify, and how? Print its `output_schema` and check every field is required.
2. Add a check to `validate` that every file in `files` actually appears, as a string, somewhere in the test output. What does this catch that the `canonicalize` check doesn't?
3. Add `#[schemars(length(max = 80))]` to `summary`, then add the matching check to `validate`. Write a unit test with an 81-character summary.
4. Swap the field order of `Triage` so `category` and `summary` come before `evidence` (or just remove `preserve_order`). Triage the same ten failures with each order. Do the conclusions change? Does the evidence start to look like it was chosen to fit the conclusion? Then write the test that pins the property order of `output_schema::<Triage>()`.
5. Replace `Vec<String>` in `validate` with `Vec<Problem>`, where `Problem` is an enum (`QuoteNotFound(String)`, `MissingFile(String)`, `Escapes(String)`, `Contradiction(&'static str)`, `EvidenceCount(usize)`) with a `Display` impl for the retry message. What does counting failures by kind (section 8) look like now?
6. Use strict tool input instead of `output_config.format`: define a `report_triage` tool with `"strict": true` and `output_schema::<Triage>()` as its `input_schema`. When would you choose a tool over a response format? (Chapter 9 revisits this.)
7. Try to construct a `Checked<Triage>` from `main.rs` without calling `check`. What does the compiler say? Then find the one way around it inside the `triage` module, and decide whether it needs guarding.

## 12. Checkpoint

You should now be able to answer these:

- What are the three layers of "valid" output, and which can an API guarantee?
- How does constrained decoding enforce a schema, and why can it force an answer the model wouldn't have given?
- Why does field order matter, what should come first, and what does `preserve_order` have to do with it?
- Which constraints does the API enforce during generation, which does serde enforce when parsing, and which are left to your validator?
- What does `output_schema` change in the schema `schemars` produces, and why?
- What did `tern`'s validator turn from "usually" into "guaranteed", and what does `Checked<T>` add on top?
- Why are retries bounded, and what should a retry send back?

Next, [chapter 5](05-reliability-at-the-api-boundary.md) turns to the other way calls fail: not wrong output, but no output at all. Timeouts, rate limits, overload and the retries that can make them worse.
