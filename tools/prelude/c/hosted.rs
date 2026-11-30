//! Appendix C: a hosted agent platform (Claude Managed Agents) over raw HTTP.
use crate::claude::{Client, Error};
use crate::stream::take_frames;
use serde_json::{Value, json};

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
