//! Serving: runs as background jobs, an event log clients can follow and resume, approvals over HTTP.
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, oneshot};

#[derive(Debug, Clone)]
pub struct Event {
    pub id: u64,
    pub kind: &'static str,
    pub data: Value,
}

/// Every event of a run, in order, plus a way for any number of readers to follow it.
#[derive(Default)]
pub struct EventLog {
    state: Mutex<(Vec<Event>, bool)>, // (events, closed)
    changed: Notify,
}

impl EventLog {
    pub fn emit(&self, kind: &'static str, data: Value) {
        let mut state = self.state.lock().expect("log lock");
        let id = state.0.len() as u64 + 1;
        state.0.push(Event { id, kind, data });
        drop(state);
        self.changed.notify_waiters();
    }

    pub fn close(&self) {
        self.state.lock().expect("log lock").1 = true;
        self.changed.notify_waiters();
    }

    /// Events with id > after, then new ones as they arrive, until the run ends.
    pub fn follow(self: Arc<Self>, after: u64) -> impl Stream<Item = Event> + Send {
        futures::stream::unfold((self, after), |(log, sent)| async move {
            loop {
                // Create the waiter before checking: notify_waiters wakes every Notified that
                // exists when it's called, so an event emitted after the check can't be missed.
                let waiter = log.clone();
                let notified = waiter.changed.notified();
                {
                    let state = log.state.lock().expect("log lock");
                    if let Some(event) = state.0.get(sent as usize) {
                        let event = event.clone();
                        drop(state);
                        return Some((event, (log, sent + 1)));
                    }
                    if state.1 {
                        return None; // closed, and everything has been sent
                    }
                }
                notified.await;
            }
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Queued,
    Running,
    Waiting,
    Done,
    Failed,
    Cancelled,
}

pub struct Run {
    pub id: String,
    pub user: String,
    pub task: String,
    pub status: Mutex<Status>,
    pub log: Arc<EventLog>,
    pub approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    handle: Mutex<Option<tokio::task::AbortHandle>>,
}

impl Run {
    fn set(&self, s: Status) {
        *self.status.lock().expect("status lock") = s;
    }
}

/// What the agent gets: emitting events and asking for approval. Nothing else of the run.
pub struct RunContext {
    run: Arc<Run>,
    approval_timeout: Duration,
}

impl RunContext {
    pub fn task(&self) -> &str {
        &self.run.task
    }

    pub fn emit(&self, kind: &'static str, data: Value) {
        self.run.log.emit(kind, data);
    }

    pub async fn ask(&self, action: Value, reason: &str) -> bool {
        let approval_id = format!("{:08x}", rand::random::<u32>());
        let (tx, rx) = oneshot::channel();
        self.run.approvals.lock().expect("approvals lock").insert(approval_id.clone(), tx);
        self.run.set(Status::Waiting);
        let timeout_s = self.approval_timeout.as_secs();
        self.emit("approval_requested", json!({ "approval_id": approval_id, "action": action, "reason": reason, "timeout_s": timeout_s }));
        let approved = match tokio::time::timeout(self.approval_timeout, rx).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) | Err(_) => false, // the sender was dropped, or nobody answered: deny
        };
        self.run.approvals.lock().expect("approvals lock").remove(&approval_id);
        self.run.set(Status::Running);
        self.emit("approval_decided", json!({ "approval_id": approval_id, "approved": approved }));
        approved
    }
}

/// A user's concurrent-run slot. Released when dropped, so it can't be forgotten.
struct UserSlot {
    user: String,
    active: Arc<Mutex<HashMap<String, usize>>>,
}

impl Drop for UserSlot {
    fn drop(&mut self) {
        if let Some(n) = self.active.lock().expect("quota lock").get_mut(&self.user) {
            *n -= 1;
        }
    }
}

pub struct Quota {
    per_user: usize,
    active: Arc<Mutex<HashMap<String, usize>>>,
    total: Arc<Semaphore>,
}

impl Quota {
    pub fn new(per_user: usize, total: usize) -> Self {
        Quota { per_user, active: Default::default(), total: Arc::new(Semaphore::new(total)) }
    }

    fn admit(&self, user: &str) -> Result<UserSlot, String> {
        let mut active = self.active.lock().expect("quota lock");
        let n = active.entry(user.to_string()).or_default();
        if *n >= self.per_user {
            return Err(format!("at most {} concurrent runs per user", self.per_user));
        }
        *n += 1;
        Ok(UserSlot { user: user.to_string(), active: self.active.clone() })
    }

    pub fn active(&self, user: &str) -> usize {
        self.active.lock().expect("quota lock").get(user).copied().unwrap_or(0)
    }
}

pub type Agent = Arc<dyn Fn(RunContext) -> futures::future::BoxFuture<'static, anyhow::Result<String>> + Send + Sync>;

pub struct RunManager {
    agent: Agent,
    pub quota: Quota,
    approval_timeout: Duration,
    runs: Mutex<HashMap<String, Arc<Run>>>,
}

impl RunManager {
    pub fn new(agent: Agent, quota: Quota, approval_timeout: Duration) -> Arc<Self> {
        Arc::new(RunManager { agent, quota, approval_timeout, runs: Default::default() })
    }

    pub fn get(&self, id: &str, user: &str) -> Option<Arc<Run>> {
        self.runs.lock().expect("runs lock").get(id).filter(|r| r.user == user).cloned()
    }

    pub fn start(self: &Arc<Self>, user: &str, task: &str) -> Result<Arc<Run>, String> {
        let slot = self.quota.admit(user)?; // may refuse before anything starts
        let run = Arc::new(Run {
            id: format!("{:012x}", rand::random::<u64>() >> 16),
            user: user.into(),
            task: task.into(),
            status: Mutex::new(Status::Queued),
            log: Arc::default(),
            approvals: Default::default(),
            handle: Mutex::new(None),
        });
        self.runs.lock().expect("runs lock").insert(run.id.clone(), run.clone());
        let (manager, r) = (self.clone(), run.clone());
        let work = tokio::spawn(async move {
            let _permit: OwnedSemaphorePermit = manager.quota.total.clone().acquire_owned().await.expect("never closed");
            r.set(Status::Running);
            r.log.emit("started", json!({ "task": r.task }));
            (manager.agent)(RunContext { run: r.clone(), approval_timeout: manager.approval_timeout }).await
        });
        *run.handle.lock().expect("handle lock") = Some(work.abort_handle());
        let r = run.clone();
        tokio::spawn(async move {
            // The supervisor: exactly one terminal event, then release everything.
            let (status, kind, data) = match work.await {
                Ok(Ok(answer)) => (Status::Done, "done", json!({ "answer": answer })),
                Ok(Err(e)) => (Status::Failed, "failed", json!({ "error": format!("{e:#}") })),
                Err(e) if e.is_cancelled() => (Status::Cancelled, "cancelled", json!({})),
                Err(_) => (Status::Failed, "failed", json!({ "error": "the agent panicked" })),
            };
            r.set(status);
            r.log.emit(kind, data);
            r.approvals.lock().expect("approvals lock").clear(); // dropped senders: pending asks deny
            drop(slot); // the user's slot; the global permit went with the agent's task
            r.log.close();
        });
        Ok(run)
    }

    pub fn cancel(&self, run: &Run) {
        if let Some(handle) = run.handle.lock().expect("handle lock").as_ref() {
            handle.abort(); // drops the agent's future at its next await: every Drop inside it runs
        }
    }
}

fn user(headers: &HeaderMap) -> Result<String, StatusCode> {
    // A stand-in for real authentication: in production this comes from a verified session.
    headers.get("x-user").and_then(|v| v.to_str().ok()).map(String::from).ok_or(StatusCode::UNAUTHORIZED)
}

#[derive(serde::Deserialize)]
struct StartRun {
    task: String,
}

#[derive(serde::Deserialize)]
struct DecisionBody {
    approved: bool,
}

pub fn router(manager: Arc<RunManager>) -> Router {
    Router::new()
        .route("/runs", post(start))
        .route("/runs/{run_id}/events", get(events))
        .route("/runs/{run_id}/approvals/{approval_id}", post(decide))
        .route("/runs/{run_id}/cancel", post(cancel))
        .with_state(manager)
}

async fn start(State(m): State<Arc<RunManager>>, headers: HeaderMap, Json(body): Json<StartRun>) -> Result<Json<Value>, (StatusCode, String)> {
    let user = user(&headers).map_err(|s| (s, "no user".into()))?;
    let run = m.start(&user, &body.task).map_err(|e| (StatusCode::TOO_MANY_REQUESTS, e))?;
    Ok(Json(json!({ "run_id": run.id })))
}

async fn events(
    State(m): State<Arc<RunManager>>,
    Path(run_id): Path<String>,
    headers: HeaderMap,
) -> Result<Sse<impl Stream<Item = Result<SseEvent, std::convert::Infallible>>>, StatusCode> {
    let user = user(&headers)?;
    let run = m.get(&run_id, &user).ok_or(StatusCode::NOT_FOUND)?;
    let after = headers.get("last-event-id").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
    let stream = futures::StreamExt::map(run.log.clone().follow(after), |e| {
        Ok(SseEvent::default().id(e.id.to_string()).event(e.kind).data(e.data.to_string()))
    });
    // When the viewer disconnects, axum drops this stream. The run doesn't notice.
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

async fn decide(
    State(m): State<Arc<RunManager>>,
    Path((run_id, approval_id)): Path<(String, String)>,
    headers: HeaderMap,
    Json(body): Json<DecisionBody>,
) -> Result<Json<Value>, StatusCode> {
    let user = user(&headers)?;
    let run = m.get(&run_id, &user).ok_or(StatusCode::NOT_FOUND)?;
    let sender = run.approvals.lock().expect("approvals lock").remove(&approval_id).ok_or(StatusCode::CONFLICT)?;
    sender.send(body.approved).map_err(|_| StatusCode::CONFLICT)?;
    Ok(Json(json!({ "ok": true })))
}

async fn cancel(State(m): State<Arc<RunManager>>, Path(run_id): Path<String>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    let user = user(&headers)?;
    let run = m.get(&run_id, &user).ok_or(StatusCode::NOT_FOUND)?;
    m.cancel(&run);
    Ok(Json(json!({ "status": "cancelling" })))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Cleanup(&'static str);
    impl Drop for Cleanup {
        fn drop(&mut self) { eprintln!("[{}: cleanup ran]", self.0); }
    }

    fn stand_in() -> Agent {
        Arc::new(|ctx: RunContext| Box::pin(async move {
            let _guard = Cleanup("agent");
            for (i, tool) in ["read_file", "run_shell", "edit_file"].iter().enumerate() {
                tokio::time::sleep(Duration::from_millis(300)).await;
                ctx.emit("tool_call", json!({ "turn": i + 1, "tool": tool }));
            }
            let approved = ctx.ask(json!({ "tool": "push_branch", "args": { "branch": "fix/parser" } }), "outbound action").await;
            ctx.emit("tool_result", json!({ "approved": approved }));
            Ok(if approved { "pushed".to_string() } else { "not pushed".to_string() })
        }))
    }

    async fn read_events(resp: &mut reqwest::Response, n: Option<usize>, until: Option<&str>) -> Vec<(u64, String, Value)> {
        let mut buf = Vec::new();
        let mut out = Vec::new();
        while let Some(chunk) = resp.chunk().await.unwrap() {
            buf.extend_from_slice(&chunk);
            for f in crate::stream::take_frames(&mut buf).unwrap() {
                let (id, data) = (0, serde_json::from_str::<Value>(&f.data).unwrap_or(Value::Null));
                let _ = id;
                out.push((out.len() as u64, f.event.clone(), data));
                if n.is_some_and(|n| out.len() >= n) || until.is_some_and(|u| f.event == u) { return out; }
            }
        }
        out
    }

    #[tokio::test]
    async fn end_to_end() {
        let manager = RunManager::new(stand_in(), Quota::new(2, 8), Duration::from_secs(1));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = router(manager.clone());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let post = |path: String, user: &'static str, body: Value| { let http = http.clone(); async move {
            let r = http.post(path).header("x-user", user).json(&body).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap()) } };

        let (_, body) = post(format!("{base}/runs"), "ann", json!({"task": "fix the parser"})).await;
        let run_id = serde_json::from_str::<Value>(&body).unwrap()["run_id"].as_str().unwrap().to_string();
        let mut resp = http.get(format!("{base}/runs/{run_id}/events")).header("x-user", "ann").send().await.unwrap();
        let first = read_events(&mut resp, Some(2), None).await;
        drop(resp); // disconnect
        println!("first connection: {:?}", first.iter().map(|e| e.1.as_str()).collect::<Vec<_>>());
        tokio::time::sleep(Duration::from_millis(700)).await;
        println!("status while nobody watches: {:?}", *manager.get(&run_id, "ann").unwrap().status.lock().unwrap());
        let mut resp = http.get(format!("{base}/runs/{run_id}/events")).header("x-user", "ann").header("last-event-id", "2").send().await.unwrap();
        let mut seen = read_events(&mut resp, None, Some("approval_requested")).await;
        let approval_id = seen.last().unwrap().2["approval_id"].as_str().unwrap().to_string();
        let (code, _) = post(format!("{base}/runs/{run_id}/approvals/{approval_id}"), "ann", json!({"approved": true})).await;
        println!("approve -> {code}");
        seen.extend(read_events(&mut resp, None, Some("done")).await);
        println!("reconnected from 2: {:?}", seen.iter().map(|e| e.1.as_str()).collect::<Vec<_>>());
        println!("final: {}", seen.last().unwrap().2);

        let (_, body) = post(format!("{base}/runs"), "bo", json!({"task": "a"})).await;
        let silent = serde_json::from_str::<Value>(&body).unwrap()["run_id"].as_str().unwrap().to_string();
        let (_, body) = post(format!("{base}/runs"), "bo", json!({"task": "b"})).await;
        let second = serde_json::from_str::<Value>(&body).unwrap()["run_id"].as_str().unwrap().to_string();
        let (code, body) = post(format!("{base}/runs"), "bo", json!({"task": "c"})).await;
        println!("third concurrent run for bo: {code} {body}");
        let mut resp = http.get(format!("{base}/runs/{silent}/events")).header("x-user", "bo").send().await.unwrap();
        let events = read_events(&mut resp, None, Some("done")).await;
        println!("unanswered approval: {:?}", events.iter().filter(|e| e.1 == "approval_decided" || e.1 == "done").map(|e| e.2.to_string()).collect::<Vec<_>>());
        let _ = second;
        let (_, body) = post(format!("{base}/runs"), "cy", json!({"task": "long"})).await;
        let doomed = serde_json::from_str::<Value>(&body).unwrap()["run_id"].as_str().unwrap().to_string();
        tokio::time::sleep(Duration::from_millis(400)).await; // mid-work: after one tool call
        println!("active for cy before cancel: {}", manager.quota.active("cy"));
        let (code, _) = post(format!("{base}/runs/{doomed}/cancel"), "cy", json!({})).await;
        let mut resp = http.get(format!("{base}/runs/{doomed}/events")).header("x-user", "cy").send().await.unwrap();
        let events = read_events(&mut resp, None, None).await;
        println!("cancel -> {code}; events {:?}; status {:?}; active for cy: {}", events.iter().map(|e| e.1.as_str()).collect::<Vec<_>>(),
            *manager.get(&doomed, "cy").unwrap().status.lock().unwrap(), manager.quota.active("cy"));
        let r = http.get(format!("{base}/runs/{run_id}/events")).header("x-user", "bo").send().await.unwrap();
        println!("another user's run: {}", r.status().as_u16());
    }
}
