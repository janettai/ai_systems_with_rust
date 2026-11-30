# C. Hosted Agent Platforms

This book builds `tern`'s harness by hand: the loop, the tools, the sandbox, sessions, approvals, budgets and records. That's the right way to *learn* how agents work, and for some products it's the right way to *ship* them. But a lot of what Parts III–V built is infrastructure that every agent needs and few teams want to operate. **Hosted agent platforms** run that infrastructure for you: the provider runs the agent loop on its own servers and gives each session its own sandboxed workspace.

This appendix maps the book's layers onto what a hosted platform provides, shows a minimal example on Anthropic's platform (Claude Managed Agents), written against its HTTP API since there's no official Rust SDK, and gives a way to decide between hosting and owning. The platform is in beta, so check its documentation for details before relying on anything here.

## What a platform runs for you

![Who runs what: your own harness versus a hosted platform](../diagrams/appc-split.svg)

On a hosted platform, the split of responsibilities moves:

| Layer (chapter) | With your own harness | On a hosted platform |
|---|---|---|
| the agent loop (9) | your code | the platform's orchestration |
| built-in tools: shell, files, code execution (10) | you implement them | provided, configured per agent |
| your own tools (10) | functions in your process | custom tools: the session pauses, your code runs the tool and sends the result back |
| MCP servers (B) | your client code | declared on the agent; credentials in a vault |
| context management (11) | your request builder | handled by the platform's harness |
| sandbox (15) | your containers or VMs | a container per session, with configurable networking, or your own via a self-hosted environment |
| permissions and approvals (15, 17) | your policy and approvers | per-tool policies: always allow, always ask, or a model-evaluated mode that pauses when unsure |
| credentials (15, 16) | your problem | vaults: secrets substituted on the way out, so the sandbox holds only a placeholder |
| sessions, events, reconnection (18) | your server | sessions with an event stream |
| budgets (13, 18) | your accounting | a hard dollar cap per session |
| multi-agent (14) | your code | a roster of sub-agents on the agent definition |
| verification loop (13) | your `finish` check | "outcomes": a separate grader iterates the agent against a rubric |
| scheduling | your cron | scheduled deployments |
| traces and transcripts (20) | your instrumentation | a session viewer, plus OpenTelemetry export |

What *doesn't* move is everything that depends on your problem: the task specification, which tools exist and how they're described, the definition of done, the policy for what needs a person, the evals, and the injection defenses that depend on what your agent can reach. A hosted platform gives you the machinery; the design decisions are still yours.

## The shape of the API

Three kinds of object, created at different times:

1. **An environment** describes the workspace: a cloud container (with networking off, limited to listed hosts, or unrestricted) or a self-hosted one you run.
2. **An agent** is a persisted, *versioned* configuration: model, system prompt, tools, MCP servers, skills. You create it once, in setup or as a version-controlled file, and update it to change its behavior; each change makes a new version.
3. **A session** is one run: an agent version plus an environment, with its own container, event stream and optional budget. You create one per task.

You talk to a session by sending events (a user message, a tool result, an approval) and reading its event stream (agent messages, tool calls, status changes), which is chapter 18's design, provided as a service.

## A minimal example

A coding agent with the built-in toolset, web access off, a model-evaluated permission policy, a per-session budget, and an event loop that answers approval requests, denying them when nobody is there to decide. Every request carries the beta header `anthropic-beta: managed-agents-2026-04-01`, which `tern`'s client sends from its `betas` list (chapter 11), and the event stream is server-sent events, parsed with chapter 2's `take_frames`:

<!-- check: in hosted.rs -->
```rust
const BETA: &str = "managed-agents-2026-04-01";

fn betas() -> Vec<String> {
    vec![BETA.to_string()]
}

async fn create(client: &Client, path: &str, body: Value) -> Result<Value, Error> {
    Ok(client.post(path, &body, &betas()).await?.json().await?)
}

async fn send(client: &Client, events_path: &str, event: Value) -> Result<(), Error> {
    client.post(events_path, &json!({"events": [event]}), &betas()).await?;
    Ok(())
}

/// Setup: run once and store the IDs (or keep the definitions as version-controlled files).
pub async fn setup(client: &Client) -> Result<(String, String, u64), Error> {
    let env = create(client, "/v1/environments", json!({
        "name": "tern-env",
        "config": {"type": "cloud", "networking": {"type": "limited", "allow_package_managers": true, "allow_mcp_servers": false}}
    })).await?;
    let agent = create(client, "/v1/agents", json!({
        "name": "tern",
        "model": "claude-opus-5-5",
        "system": "You fix failing tests in Rust repositories. Verify with cargo test before finishing.",
        "tools": [{
            "type": "agent_toolset_20260401",
            "default_config": {"enabled": true, "permission_policy": {"type": "auto"}},
            "configs": [{"name": "web_fetch", "enabled": false}, {"name": "web_search", "enabled": false}]
        }]
    })).await?;
    let id = |v: &Value| v["id"].as_str().unwrap_or_default().to_string();
    Ok((id(&env), id(&agent), agent["version"].as_u64().unwrap_or(1)))
}

/// Per task: one session with a hard spend cap; paused calls are denied when nobody decides.
pub async fn run_task(client: &Client, env_id: &str, agent_id: &str, version: u64, task: &str, cap_cents: u64, approve: impl Fn(&Value) -> bool) -> Result<String, Error> {
    let session = create(client, "/v1/sessions", json!({
        "agent": {"type": "agent", "id": agent_id, "version": version},
        "environment_id": env_id,
        "budget": {"type": "limit", "max_list_cost": {"amount": cap_cents.to_string(), "currency": "USD"}}
    })).await?;
    let sid = session["id"].as_str().unwrap_or_default().to_string();
    let events = format!("/v1/sessions/{sid}/events");
    // Open the stream before sending the task, so no event is missed (chapter 18).
    let mut stream = client.get_beta(&format!("{}{events}/stream", client.base_url()), &betas()).await?;
    send(client, &events, json!({"type": "user.message", "content": [{"type": "text", "text": task}]})).await?;

    let (mut buf, mut text) = (Vec::new(), String::new());
    while let Some(chunk) = stream.chunk().await? {
        buf.extend_from_slice(&chunk);
        for frame in take_frames(&mut buf).map_err(|e| Error::Stream(e.to_string()))? {
            let event: Value = serde_json::from_str(&frame.data).map_err(Error::Decode)?;
            match event["type"].as_str().unwrap_or("") {
                "agent.message" => {
                    for block in event["content"].as_array().into_iter().flatten() {
                        text.push_str(block["text"].as_str().unwrap_or(""));
                    }
                }
                "agent.tool_use" | "agent.mcp_tool_use" if event["evaluated_permission"] == "ask" => {
                    let result = if approve(&event) { "allow" } else { "deny" };
                    send(client, &events, json!({"type": "user.tool_confirmation", "tool_use_id": event["id"], "result": result})).await?;
                }
                "session.status_idle" if event["stop_reason"]["type"] != "requires_action" => return Ok(text),
                "session.status_terminated" => return Ok(text),
                _ => {} // status changes, tool results, and event types this loop doesn't know
            }
        }
    }
    Err(Error::Stream("the event stream ended before the session went idle".into()))
}
```

The bodies are `serde_json::json!` values rather than typed structs, because this is a sketch of a beta API whose shapes may change; a production client would type them as chapter 1 typed the Messages API, with the same open enums for event types it doesn't know yet. The client gained one method for this: `get_beta`, a GET with the beta header, which the original `get` (chapter 19) now calls with an empty list.

The reference crate's test runs this against a local `axum` server that plays the platform: it records each request, streams a few events, pauses on a tool call marked `"evaluated_permission": "ask"` (a `git push`), and continues only once the client has answered. No real platform is involved:

```text
POST /v1/environments networking="limited" [beta: managed-agents-2026-04-01]
POST /v1/agents [beta: managed-agents-2026-04-01]
POST /v1/sessions budget={"amount":"300","currency":"USD"} [beta: managed-agents-2026-04-01]
GET events/stream [beta: managed-agents-2026-04-01]
POST events "user.message"  [beta: managed-agents-2026-04-01]
POST events "user.tool_confirmation" "deny" [beta: managed-agents-2026-04-01]
agent said: Running cargo test. Push denied; the fix is committed locally.
```

Several of the book's lessons are visible in that short program: the agent is created once and versioned, rather than in the request path (chapter 3's "prompts are code"); the web tools are off unless the job needs them (chapter 16's trifecta); the budget is a hard cap (chapter 13); the stream is opened *before* the first message is sent, so no events are missed (chapter 18), and the mock's log shows that order; and paused calls are denied when nobody's there to decide (chapter 17's rule that silence never approves). The `_ => {}` arm matters too: the platform adds event types over time, and a loop that failed on an unknown one would break on the day a new one shipped (chapter 1's open enums, again).

A few platform specifics worth knowing. The budget is in the currency's minor units, as a string (`"300"` is $3.00, which is why `run_task` takes whole cents), and it's checked before each model request, so a session can exceed it by at most one request; at the cap, the session pauses (idle, with stop reason `budget_reached`) rather than ending, and raising the budget resumes it. `run_task` treats that pause as the end of the run, which is right for an unattended job and something to surface to the user in an interactive one. Spend is measured at list prices and includes session running time ($0.08 an hour at the time of writing) as well as tokens. And sessions, with their history, persist until you delete them.

## What carries over from this book

Even when the platform runs the loop, the hardest parts of the job are the ones this book spent most of its pages on, and they transfer directly:

- **Tool design (10).** Custom tools on a platform are defined exactly as in chapter 10 (the same name, description and JSON Schema, which `schemars` can still derive): names, descriptions and schemas for a model, with errors it can act on. The platform runs the loop; your tools are still your interface.
- **The definition of done (13).** A platform's rubric-graded outcomes are a model judge (chapter 8), not a test run. For coding work, give the agent a custom `verify` tool whose result comes from your own test run, or run your hidden tests afterwards, so "done" is still decided by code.
- **Injection defenses (16).** Limited networking, vault credentials that never enter the sandbox, and permission policies remove legs of the trifecta, but only if you configure them that way. The defaults matter, and so does what you mount into the session.
- **Evals (8, 21).** A platform session is a system under test like any other: run your suite through it, compare versions of the agent (versioning makes this straightforward), and gate changes.
- **Observability (20).** Session viewers and OpenTelemetry export give you traces; deciding what to keep, what to redact and what to alert on is still yours.

## Deciding

Use a hosted platform when most of these are true:

- the agent is one feature among many, and operating sandboxes, sessions and scaling isn't where you want to spend effort;
- the platform's models, regions and data-handling terms fit your requirements (check them: hosted agent platforms aren't always covered by zero-data-retention or regulated-data agreements, and aren't available on every cloud);
- the platform's control points (tool policies, custom tools, budgets, networking settings) are enough for your guarantees;
- per-session runtime pricing works for your usage.

Own the harness when:

- the agent *is* your product, and its loop, context management and verification are where you differentiate;
- you need guarantees the platform's control points can't express, such as taint-dependent policies (chapter 16) or harness-written reports (chapter 17), applied inside the loop;
- you need a model provider, deployment or data-handling arrangement the platform doesn't offer;
- you need to run entirely inside your own infrastructure (though self-hosted environments cover some of this).

The choice isn't permanent, and it isn't all-or-nothing. A team can prototype on a hosted platform, keep its tools and evals portable, and move the loop in-house later, or the reverse. The parts that are hardest to change are the parts that are yours either way: the tools, the definition of done, the policies and the evals.
