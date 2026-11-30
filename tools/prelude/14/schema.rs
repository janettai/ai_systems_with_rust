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
            if let Some(variants) = obj.remove("oneOf") {
                // schemars writes enums as oneOf; with distinct tags, anyOf means the same
                obj.insert("anyOf".into(), variants);
            }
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
