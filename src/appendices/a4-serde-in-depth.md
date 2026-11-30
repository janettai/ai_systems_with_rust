# A.4 serde in Depth

Every byte `tern` exchanges with the API, with tools and with the model's structured output goes through serde. Most of the time `#[derive(Serialize, Deserialize)]` is all you write. This page is about the rest: how enums are represented in JSON, the attributes the book uses, the ones with sharp edges, and the open-enum pattern that keeps `tern`'s client working when the API adds something new. The outputs below are from running the code with serde 1.0.229 and serde_json 1.0.154.

## How enums become JSON

JSON has no enums, so serde offers four representations, chosen with attributes. Here's the same two-variant enum in each:

```rust
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
enum External { Text { text: String }, Stop }

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Internal { Text { text: String }, Stop }

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
enum Adjacent { Text { text: String }, Stop }

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum Untagged { Text { text: String }, Number(u64) }
```

```text
external  {"Text":{"text":"hi"}}
external  "Stop"
internal  {"type":"text","text":"hi"}
internal  {"type":"stop"}
adjacent  {"type":"text","data":{"text":"hi"}}
untagged  {"text":"hi"}
untagged  7
```

- **Externally tagged** (the default): an object with one key naming the variant. Unit variants become bare strings.
- **Internally tagged** (`tag = "type"`): the variant name is a field inside the object. This is the Messages API's style: every content block, stream event and tool spec has a `"type"`. It's the representation the book uses most.
- **Adjacently tagged** (`tag` and `content`): the name and the payload as sibling fields.
- **Untagged**: no name at all. Deserializing tries each variant in order and takes the first that fits.

Untagged enums are powerful and have two costs. They're slower (each failed attempt is work), and their errors are useless, because serde can't know which variant you meant:

```text
untagged error: Err("data did not match any variant of untagged enum Untagged")
```

Use them where the shape genuinely varies with no tag (chapter 1's `System`, which is either a string or a list of blocks), and for the open-enum pattern below, where the error doesn't matter because the last variant always matches.

## The attributes the book uses

| Attribute | Does | Where in the book |
|---|---|---|
| `rename_all = "snake_case"` | `EndTurn` ↔ `"end_turn"` | every enum mirrored from the API |
| `rename = "type"` | a field named differently in JSON (here, a keyword) | `ToolSpec::Builtin`'s `kind` |
| `skip_serializing_if = "Option::is_none"` | omit absent optional fields | every optional request field |
| `default` | missing field ⇒ `Default::default()` | usage counters, configuration (chapter 22) |
| `default = "path"` | missing field ⇒ call a function | `FixArgs::max_cost_usd` (chapter 22) |
| `skip` | never serialize or deserialize | `Request::betas`, sent as a header instead |
| `deny_unknown_fields` | reject keys the struct doesn't have | the strict side of open enums; configuration; tool arguments |
| `flatten` | merge a nested struct's fields into this one | `Client::stream`, which sends a `Request` plus `"stream": true` (chapter 2) |
| `other` | catch-all unit variant | `StopReason::Unknown` |
| `borrow` | deserialize without copying (below) | |

`skip_serializing_if` deserves a habit: put it on every `Option` field of a request type. Sending `"temperature": null` and omitting `temperature` are different requests to some APIs, and the API documentation describes omission.

## Sharp edges

**`deny_unknown_fields` and unit variants.** On an internally tagged enum, `deny_unknown_fields` rejects extra keys on struct variants and silently accepts them on unit variants:

```rust
#[derive(serde::Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Strict { Text { text: String }, Ping }
```

```text
strict, extra field on struct variant: Err("unknown field `citations`, expected `text`")
strict, extra field on unit variant:   Ok(Ping)
```

Chapter 4 ran into this. If a unit variant must be strict, make it an empty struct variant (`Ping {}`).

**`deny_unknown_fields` and `flatten` don't combine.** A flattened struct receives "every key the outer struct didn't claim", so the outer one can't also reject them. serde's documentation says the combination isn't supported; don't rely on what it happens to do.

**`#[serde(other)]` works only on unit variants**, and only for internally tagged, adjacently tagged, or plain string enums. It catches unknown *names*; there's no way for it to keep the unknown variant's data. For that, use the open-enum pattern.

**Map key order.** `serde_json::Value` stores objects in a `BTreeMap` by default, so keys come out sorted, not in the order they arrived. With the `preserve_order` feature it uses an insertion-ordered map instead. That matters for anything where order is visible: chapter 4's schemas (property order affects how the model reads them), and chapter 11's cached prefix (a request whose bytes change from run to run can't be cached). `tern` enables `preserve_order`.

## Open enums: keep what you don't understand

The API adds content block types, fields and stop reasons over time. A client whose enums are closed fails on the first response that uses something new, which turns an API improvement into an outage. Chapter 1's pattern: a strict enum for what you know, wrapped in an untagged enum whose last variant keeps anything else as raw JSON.

```rust
use serde_json::{Value, json};

#[derive(serde::Deserialize, Debug)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum Block { Text { text: String } }

#[derive(serde::Deserialize, Debug)]
#[serde(untagged)]
enum ContentBlock { Known(Block), Other(Value) }

fn demo() {
    for v in [json!({"type": "text", "text": "a"}),
              json!({"type": "text", "text": "a", "citations": []}),
              json!({"type": "thinking", "thinking": "…"})] {
        println!("{:?}", serde_json::from_value::<ContentBlock>(v).unwrap());
    }
}
```

```text
open, known:      Known(Text { text: "a" })
open, new field:  Other(Object {"citations": Array [], "text": String("a"), "type": String("text")})
open, new type:   Other(Object {"thinking": String("…"), "type": String("thinking")})
```

The strict inner enum is what makes this work: `deny_unknown_fields` means a text block with a field `tern` doesn't model falls through to `Other` instead of being parsed into `Known` with the new field silently dropped. When `tern` re-sends the conversation, an `Other` block goes back exactly as it came, so nothing the API sent is lost. (In the real client, `Text` has an optional `citations` field, so the second example parses as `Known`; this cut-down version shows what happens before you add one.) Code that handles blocks matches on `Known(…)` and decides, in one place, what to do with `Other`.

For stop reasons, where there's no data to keep, `#[serde(other)]` is enough:

```text
other: ToolUse Unknown
```

`"pause_turn"`, a reason this enum didn't list, became `Unknown` instead of an error. The agent loop treats `Unknown` as "stop and report" (chapter 9), which is safe whatever the new reason means.

## Zero-copy deserialization

Deserializing into `String` copies each string out of the input. Deserializing into `&'a str` borrows from the input instead, which is faster, and works only when the string in the JSON has no escapes (an escaped string must be unescaped into new memory). `Cow<'a, str>` with `#[serde(borrow)]` takes the best of both:

```rust
use std::borrow::Cow;

#[derive(serde::Deserialize)]
struct Event<'a> {
    #[serde(borrow)]
    text: Cow<'a, str>, // borrowed when it can be, owned when it must be
    id: &'a str,        // must be borrowable, or deserialization fails
}
```

```text
borrowed: text is Borrowed, id msg_1
borrowed with escape: text is Owned
&str with escape: Err("invalid type: string \"a\\nb\", expected a borrowed string at line 1 column 6")
```

Model output is full of newlines, which JSON escapes, so `&str` fields are a trap for text: use `Cow` or `String`. `&str` is fine for IDs and enum-like values. In practice `tern` deserializes into owned types, because responses are small relative to the time spent waiting for them (A.8 measures a typed parse of a short response at about 230 ns), and owned types are much easier to pass around and store.

## `Value`, typed structs, and `RawValue`

`serde_json::Value` is a dynamic JSON tree. Use it for data whose shape you don't control or don't care about (the `Other` variant, tool inputs before they're validated, the bodies of beta APIs in appendix C), and convert to typed structs at the boundary where you start relying on the shape. Typed parsing is also faster: A.8 measures a short Messages response parsing in 225–237 ns as a struct and 386–394 ns as a `Value`.

`serde_json::value::RawValue` (behind the `raw_value` feature) keeps a piece of JSON as unparsed text. It's useful for passing a large payload through without paying to parse and re-serialize it.

## Writing a `Deserialize` by hand

Occasionally a derive can't express the rule. The usual approach is to deserialize into a helper type the derive *can* handle, then convert with `TryFrom` and `#[serde(try_from = "Helper")]`, which keeps validation in ordinary Rust:

```rust
#[derive(serde::Deserialize)]
#[serde(try_from = "String")]
struct Model(String);

impl TryFrom<String> for Model {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        if s.starts_with("claude-") { Ok(Model(s)) } else { Err(format!("not a Claude model: {s:?}")) }
    }
}
```

A `Model` that doesn't start with `claude-` now fails to deserialize, with your message, wherever it appears. Chapter 4's rule still holds: types and serde check shape; meaning is checked in code, and `try_from` is a convenient place for that code when the check belongs to a single value.

## Takeaways

- Internally tagged enums (`tag = "type"`) match the Messages API; untagged enums try each variant and give poor errors.
- Put `skip_serializing_if = "Option::is_none"` on optional request fields.
- `deny_unknown_fields` doesn't apply to unit variants of internally tagged enums, and doesn't combine with `flatten`.
- Open enums (a strict `Known` variant and an `Other(Value)` fallback) keep a client working, and lossless, when the API adds things.
- Borrow with `Cow<'a, str>`, not `&'a str`, for text that may contain escapes.
- Enable `preserve_order` when the order of keys is visible to the model or to a cache.
