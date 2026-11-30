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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::sse::{Event, Sse};
    use axum::routing::{get, post};
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    #[derive(Default)]
    struct Mock {
        log: Mutex<Vec<String>>,
        confirmed: Notify,
    }

    #[tokio::test]
    async fn event_loop_against_a_mock_platform() {
        let mock = Arc::new(Mock::default());
        let record = |m: &Arc<Mock>, h: &HeaderMap, what: String| m.log.lock().unwrap().push(format!("{what} [beta: {}]", h.get("anthropic-beta").and_then(|v| v.to_str().ok()).unwrap_or("-")));
        let app = axum::Router::new()
            .route("/v1/environments", post(move |State(m): State<Arc<Mock>>, h: HeaderMap, axum::Json(b): axum::Json<Value>| async move { record(&m, &h, format!("POST /v1/environments networking={}", b["config"]["networking"]["type"])); axum::Json(json!({"id": "env_1"})) }))
            .route("/v1/agents", post(move |State(m): State<Arc<Mock>>, h: HeaderMap, axum::Json(_b): axum::Json<Value>| async move { record(&m, &h, "POST /v1/agents".into()); axum::Json(json!({"id": "agent_1", "version": 1})) }))
            .route("/v1/sessions", post(move |State(m): State<Arc<Mock>>, h: HeaderMap, axum::Json(b): axum::Json<Value>| async move { record(&m, &h, format!("POST /v1/sessions budget={}", b["budget"]["max_list_cost"])); axum::Json(json!({"id": "sesn_1"})) }))
            .route("/v1/sessions/sesn_1/events", post(move |State(m): State<Arc<Mock>>, h: HeaderMap, axum::Json(b): axum::Json<Value>| async move {
                let e = &b["events"][0];
                record(&m, &h, format!("POST events {} {}", e["type"], e.get("result").map(|r| r.to_string()).unwrap_or_default()));
                if e["type"] == "user.tool_confirmation" { m.confirmed.notify_one(); }
                axum::Json(json!({}))
            }))
            .route("/v1/sessions/sesn_1/events/stream", get(move |State(m): State<Arc<Mock>>, h: HeaderMap| async move {
                record(&m, &h, "GET events/stream".into());
                let s = futures::stream::unfold(0, move |step| { let m = m.clone(); async move {
                    let data = match step {
                        0 => json!({"type": "session.status_running"}),
                        1 => json!({"type": "agent.message", "content": [{"type": "text", "text": "Running cargo test. "}]}),
                        2 => json!({"type": "agent.tool_use", "id": "sevt_9", "name": "bash", "input": {"command": "git push origin main"}, "evaluated_permission": "ask"}),
                        3 => { m.confirmed.notified().await; json!({"type": "agent.message", "content": [{"type": "text", "text": "Push denied; the fix is committed locally."}]}) }
                        4 => json!({"type": "session.status_idle", "stop_reason": {"type": "end_turn"}}),
                        _ => return None,
                    };
                    Some((Ok::<_, std::convert::Infallible>(Event::default().event(data["type"].as_str().unwrap()).data(data.to_string())), step + 1))
                }});
                Sse::new(s)
            }))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Client::new("test-key", base);
        let (env, agent, version) = setup(&client).await.unwrap();
        let text = run_task(&client, &env, &agent, version, "Make tests/parse.rs pass.", 300, |_| false).await.unwrap();
        for line in mock.log.lock().unwrap().iter() { println!("{line}"); }
        println!("agent said: {text}");
    }
}
