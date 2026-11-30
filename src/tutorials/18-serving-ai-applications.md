# 18. Serving AI Applications

## 1. Why This Exists

`tern` has been a command-line tool: one user, one process, one run at a time, a person at the terminal to watch it and answer approval prompts. Turning it into a service, a web app a team uses or an API other tools call, changes the shape of almost everything around the agent loop, because agent runs don't fit the way web requests normally work.

A normal web request takes milliseconds to a few seconds, and the connection stays open until the response is sent. An agent run takes minutes, sometimes much longer. It produces output gradually, wants to ask a person questions partway through, costs real money, and needs a sandbox for its whole lifetime. The user may close their laptop halfway through and expect to see the result in the morning. Many users run agents at once, sharing one API rate limit and one budget.

This chapter is the system design for that: runs as background tasks with their own lifecycle, a stream of events that clients can disconnect from and reconnect to, approvals that work when nobody's watching, cancellation, and quotas. It builds a working server on `axum` around `tern`'s agent, and tests it end to end with a stand-in agent. Rust's ownership model turns out to do a lot of the lifecycle work: quota slots, approval channels and sandbox cleanup are all released by `Drop`, so the ways a run can end don't each need their own cleanup code.

## 2. Mental Model

### A run is a job, not a request

![The run outlives any connection: clients start, watch, approve and cancel it](../diagrams/ch18-architecture.svg)

The core decision: **an agent run's lifetime is independent of any HTTP connection.** A request *starts* a run and returns its ID immediately. The run executes in the background, as its own Tokio task. Clients connect to a stream of the run's events, disconnect, reconnect and pick up where they left off. Other requests approve actions or cancel the run. The run ends when the agent finishes, fails, is cancelled or hits a limit, never because a browser tab closed.

The opposite design, running the agent inside the request handler, fails in both directions. If the connection drops, the server drops the handler's future, which stops the agent wherever it happens to be, perhaps halfway through a multi-file change. Or the handler keeps running with nobody connected to answer its approval prompts, holding a sandbox and an API slot indefinitely.

### Events are the interface

Everything a client needs to know about a run is an **event**: started, a tool was called, text was generated, an approval is needed, an approval was decided, done, failed, cancelled. The server keeps every event of a run, in order, with an increasing ID. That one structure supports:

- **Live viewing**: stream new events as they happen.
- **Reconnection**: a client that disconnected after event 41 asks for everything after 41.
- **Several viewers**: a second person can open the same run and see the same history.
- **After-the-fact review**: the event log *is* the run's record.

The transport for streaming events to browsers is **server-sent events** (SSE), the same format chapter 2 parsed from the API: a long-lived HTTP response with `Content-Type: text/event-stream`, carrying lines like `id: 42`, `event: tool_call` and `data: {...}`. Browsers reconnect automatically and send the last ID they saw in a `Last-Event-ID` header. It's simpler than WebSockets, works through proxies, and fits a one-way stream exactly.

### Approvals without a terminal

On the command line, an approval was a read from stdin. In a server, it's a **pending decision**: the run emits an `approval_requested` event and waits; any authorized client can answer through an endpoint; if nobody answers within a time limit, the request is **denied** (chapter 17's rule: a timeout never approves). The run then continues, with the denial reported to the model.

### Shared limits

Every run draws on shared resources: the API's rate limits (chapter 5), the organization's budget, sandbox capacity. So the server needs limits at three levels:

- **per run**: turns, time and cost (chapters 9 and 13);
- **per user**: concurrent runs, and spend per day;
- **global**: total concurrent runs, sized to what the API rate limits and the sandbox hosts can sustain.

Excess load is rejected early with a clear error (`429 Too Many Requests`), not queued until it times out (chapter 5's load shedding).

## 3. The Interface

The server's API, as a client sees it:

| Method and path | Does |
|---|---|
| `POST /runs` | start a run; returns `{"run_id": ...}` immediately |
| `GET /runs/{id}/events` | stream the run's events as SSE; honours `Last-Event-ID` |
| `POST /runs/{id}/approvals/{approval_id}` | answer a pending approval: `{"approved": true}` |
| `POST /runs/{id}/cancel` | cancel the run |

On the model side, nothing new is needed: `tern`'s client was async from chapter 1, so many runs share one Tokio runtime and one connection pool, and chapter 2's `EventStream` already delivers text as it's generated, ready to forward to viewers as `text` events.

The server uses `axum` (`cargo add axum`), the HTTP framework from the Tokio project. Its handlers are async functions whose arguments are *extractors* (`State`, `Path`, `HeaderMap`, `Json`) and whose return values implement `IntoResponse`; its `Sse` type turns any `Stream` of events into an SSE response. The design doesn't depend on it.

## 4. Small Example

The heart of the server is the event log: an ordered list of events, plus a way for any number of readers to follow it from any point, waiting for new events as they arrive:

<!-- check: in server.rs -->
```rust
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
```

`follow` returns a `Stream`, built with `futures::stream::unfold`: its state is the log and how many events have been sent, and each step either returns the next stored event, ends the stream (the log is closed and everything has been sent), or waits for a change. A reader that starts with `after = 0` gets the whole history and then live events; one that starts with `after = 41` gets event 42 onwards.

The waiting uses `tokio::sync::Notify`, and the order of two lines matters. The waiter (`notified()`) is created *before* the log is checked, because `notify_waiters` wakes every `Notified` that exists when it's called, polled or not. Check first and create the waiter second, and an event emitted between the two is missed: the reader sleeps until the *next* event, which for the last event of a run never comes. (The waiter is created from a clone of the `Arc` so that the stream's state can move into the return value while the waiter still exists; the compiler insisted, with a "cannot move out of `log` because it is borrowed".) The lock is a `std::sync::Mutex`, held only to push or read a `Vec` entry and never across an `.await`.

## 5. Build and Run

### Runs and their context

A run holds its event log, its pending approvals and a handle to the task executing it. The agent never touches the run directly. It gets a small context with exactly two abilities, emitting events and asking for approval:

<!-- check: in server.rs -->
```rust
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
```

An approval is a `tokio::sync::oneshot` channel: the agent awaits the receiver, and the approval endpoint takes the sender out of the map and sends the answer. Three outcomes, one rule:

- **An answer arrives**: use it.
- **The timeout passes**: deny.
- **The sender is dropped without sending** (the run is being torn down and the map cleared): the receiver gets an error, which also means deny.

There's no way to write the `match` without saying what each case means, and every case that isn't an explicit answer is `false`. The decision, either way, is itself an event, so every viewer (and the record) sees what was decided.

### Quotas that release themselves

<!-- check: in server.rs -->
```rust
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
```

A user's slot is a value, `UserSlot`, whose `Drop` gives the slot back. Holding the slot means holding the value; the run ends, the value is dropped, the count goes down. There's no `release` call to forget on some error path, because there's no `release` call at all.

### The run manager

The manager starts runs as background tasks, enforces quotas, and guarantees that every run ends with exactly one terminal event and releases everything it held:

<!-- check: in server.rs -->
```rust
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
```

Each run is two tasks:

- **The work task** runs the agent. It first acquires a global permit with `acquire_owned`, which returns a permit that owns a reference to the semaphore and so can live inside a spawned task. That queues runs beyond the global limit rather than rejecting them, while the per-user limit rejected immediately in `start`. Those are two different policies on purpose: a burst across many users waits briefly for capacity, while one user can't take more than their share. The permit is a local in the work task, so it's released when that task ends, however it ends.
- **The supervisor task** awaits the work task's `JoinHandle` and turns its result into exactly one terminal event. `Ok(Ok(answer))` is done; `Ok(Err(e))` is the agent failing; a `JoinError` that `is_cancelled()` is a cancellation; any other `JoinError` is a panic in the agent, which becomes a `failed` event instead of taking the server down. Then it clears pending approvals (dropping their senders, so any waiting `ask` denies), drops the user's slot, and closes the log so every follower's stream ends.

**Cancellation** is `AbortHandle::abort()`. It doesn't run any code inside the agent; it makes the runtime drop the agent's future the next time it's suspended at an `.await` (a model call, a sandbox command, an approval). Dropping a future drops everything it owns, in reverse order: the open HTTP request to the API (closed), chapter 15's `DockerSandbox` (its `Drop` removes the container), the global permit (released). The Python edition gets the same effect from `CancelledError` and `finally` blocks, with a rule to clean up and re-raise; in Rust, cleanup attached to ownership runs on cancellation automatically, and the supervisor records the outcome.

### The HTTP API

<!-- check: in server.rs -->
```rust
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
```

The `x-user` header stands in for real authentication: in a deployment it would come from a verified session or token, never from a header the client chooses. Every handler looks runs up through `RunManager::get`, which returns `None` for another user's run, and the handler answers 404, not 403, so run IDs don't reveal which runs exist. The SSE response maps the log's stream to `axum`'s SSE events, with a keep-alive comment every 15 seconds so proxies don't close quiet connections. When a viewer disconnects, `axum` drops the response stream, which drops that viewer's `follow`; the run's task doesn't notice.

### Plugging in the agent

The agent is any function from a `RunContext` to a boxed future (the `Agent` type). `tern`'s loop from chapters 9–17 becomes one by routing events and approvals through the context:

```rust,ignore
pub fn tern_agent(client: Arc<Client>, tools: Arc<Vec<Box<dyn Tool>>>) -> Agent {
    Arc::new(move |ctx: RunContext| {
        let (client, tools) = (client.clone(), tools.clone());
        Box::pin(async move {
            // chapter 13's loop, with three changes:
            //  - stream each turn (chapter 2) and ctx.emit("text", …) for each text delta
            //  - ctx.emit("tool_call", …) before dispatching each call
            //  - for calls the policy marks Ask, `if !ctx.ask(action, &reason).await { denied_result(…) }`
            run_long_with(&client, &tools, ctx).await
        })
    })
}
```

The budget, verification, taint and audit logic from earlier chapters slot in exactly where they did before. The `Arc`s are cloned into each run, because each run's future is `'static` and owns what it uses (chapter 6).

### Watching it work

The server's behaviour doesn't depend on what the agent does, so it can be tested end to end with a stand-in agent that makes no model calls: it reports three tool calls, 300 ms apart, then asks to push a branch, and it holds a guard whose `Drop` prints a line. The reference crate's test starts the real server on a local port, and a client (using chapter 2's `take_frames` to parse the SSE stream) starts a run, reads two events and disconnects, waits, reconnects with `Last-Event-ID: 2`, and approves the push when asked. Then it starts a run whose approval nobody answers, tries a third concurrent run for one user, cancels a run mid-work, and asks for another user's run. The output, unedited apart from line wrapping:

```text
first connection: ["started", "tool_call"]
status while nobody watches: Waiting
approve -> 200
reconnected from 2: ["tool_call", "tool_call", "approval_requested", "approval_decided",
                     "tool_result", "done"]
final: {"answer":"pushed"}
third concurrent run for bo: 429 at most 2 concurrent runs per user
unanswered approval: ["{\"approval_id\":\"6e51263c\",\"approved\":false}", "{\"answer\":\"not pushed\"}"]
active for cy before cancel: 1
[agent: cleanup ran]
cancel -> 200; events ["started", "tool_call", "cancelled"]; status Cancelled; active for cy: 0
another user's run: 404
```

Each line is one of the guarantees in section 7, observed. The run kept going while nobody watched (it had reached its approval and was waiting for it). Reconnection resumed at exactly event 3, with nothing lost or repeated. The approval went through. Silence became a denial after the one-second test timeout. The per-user limit held. The cancelled run stopped after its first tool call, its cleanup ran, it emitted exactly one terminal event, and its user's slot went from 1 to 0 without any code calling "release". And another user saw nothing.

**Try it.** Run the server with the real agent and open the event stream in a browser (`new EventSource("/runs/<id>/events")` in the console, with a proxy adding the user header). What to look for: text arriving token by token, tool calls appearing as they happen, an approval prompt you can answer from a second tab, and the stream resuming correctly after you put your machine to sleep and wake it.

## 6. What the Model Saw

Nothing about serving. The model saw the same requests it would have seen on the command line: the same prefix, the same tools, the same history. Streaming changed when its output reached a person, not what it saw or produced. An approval that was answered from a browser instead of a terminal looked identical in the transcript: a tool result saying the action was approved and its result, or that the user declined.

That separation is deliberate. The serving layer is transport and lifecycle. Keeping it out of the model's context means the agent can be developed and evaluated on the command line (chapter 8's harness) and deployed behind the server without behaving differently.

## 7. What the Code Guarantees

**Guaranteed by the server:**

- **A run's lifetime is independent of any connection.** Disconnecting drops only that viewer's stream.
- **Reconnecting with `Last-Event-ID` resumes exactly after that event**, with nothing lost or duplicated, and a follower can't miss the last event of a run.
- **Every run ends with exactly one terminal event** (`done`, `failed` or `cancelled`), including when the agent panics, and releases its quota slot, its global permit and its pending approvals.
- **An unanswered approval is denied after its timeout**, and an approval abandoned by a run that's shutting down is denied too; silence never approves.
- **No user can have more than the per-user limit of concurrent runs**; excess requests get a 429 before anything starts.
- **The total number of executing agents never exceeds the global limit.**
- **Users can see and act only on their own runs.**
- **Cancellation drops the agent's future at its next `.await`**, and every `Drop` it owns runs, sandboxes included.

**Not guaranteed by this version:**

- **Durability.** Runs and events live in memory. A server restart loses them (section 10).
- **Horizontal scale.** Everything is in one process.
- **That cancellation is instant.** An agent stuck in blocking code (a synchronous call that never reaches an `.await`) can't be aborted until it does. That's one more reason chapter 10 moved blocking work to `spawn_blocking`, and a reason to know that a `spawn_blocking` closure itself runs to completion even after its task is aborted.

## 8. Observe

**Watch run states as a time series.** How many runs are queued, running, waiting for approval, and finished each minute. What to look for: a growing queue (global capacity too low, or runs too long), many runs sitting in `waiting` (approvals going unanswered: maybe the timeout is too long, or notifications aren't reaching people), and a high cancelled share (users giving up: runs too slow, or going wrong visibly).

**Track time to first event and time to first text.** These are what a user feels: how long between clicking "run" and seeing anything happen. A long queue for a global permit or a slow sandbox start shows up here first.

**Count disconnects and reconnects.** Frequent reconnects from the same client suggest a proxy timing out idle streams, which the 15-second keep-alive is there to prevent; if they persist, check what the proxy's idle timeout really is.

## 9. Break It

### Check, then wait

Swap the two lines at the top of `follow`'s loop: check the log first, and create the `Notified` waiter afterwards. The end-to-end test will very probably still pass, because the race is narrow (exercise 6 builds a test that hits it every time). What it allows: a client that never receives `done` and waits forever. The window is small: the agent has to emit an event in the microseconds between a follower's check and its waiter's creation. The last event of a run is where it hurts, because no later event comes along to wake the follower. Bugs like this pass every test you run once and fail in production at a rate proportional to traffic. The fix is ordering, and the reason is in `Notify`'s documented guarantee: a waiter that exists is woken; one that doesn't yet, isn't.

### Run the agent inside the request

Write a version where `POST /runs` runs the agent to completion and streams its events in the same response. Start a run, then close the connection halfway. What to look for: `axum` drops the handler's future when the client goes away, so the agent is cancelled at an arbitrary `.await`, perhaps between editing two files. The run is now tied to a TCP connection, the least reliable part of the system.

### Approvals with no timeout

Remove the `tokio::time::timeout` from `ask`. Start a run that needs an approval, and don't answer it. What to look for: the run waiting forever, holding its user slot, its global permit and its sandbox. With enough of these, new runs queue behind runs that will never finish.

### No per-user limit

Make `Quota::admit` always succeed. Start twenty runs as one user. What to look for: one user's runs taking every global permit, everyone else's runs queueing behind them, and a burst of rate-limit errors from the API as twenty agents call it at once (chapter 5).

### Restart the server

Start a long run, then restart the server process. What to look for: the run is gone, along with its events, its pending approval and any record that it existed. Its sandbox container may still be running, orphaned, because a process that exits doesn't run destructors for tasks still in flight. That's the gap section 10 closes.

## 10. Improve It

**Make runs durable.** Store events in a database (an append-only table keyed by run ID and event ID) instead of memory, and store each run's conversation after every turn. A worker that restarts can resume a run from its last completed turn, because the conversation *is* the agent's state (chapter 9). Sandboxes need the same care: label containers with their run ID, and on startup, reconcile the containers that exist with the runs that do.

**Separate the API from the workers.** Put runs on a queue (a database table claimed with `SELECT … FOR UPDATE SKIP LOCKED`, or a message broker), and run agents in separate worker processes. The API servers stay fast and stateless; workers scale with load; a crashed worker's runs are picked up by another.

**Shut down gracefully.** On SIGTERM, stop accepting new runs, give running ones a deadline to finish or reach a checkpoint, and cancel the rest, so their destructors (and sandbox cleanup) run before the process exits. `axum::serve(…).with_graceful_shutdown(…)` handles the HTTP side.

**Notify people about approvals.** A pending approval nobody knows about will time out. Send a notification (chat, email, mobile) with a link to the approval, and show how long is left.

**Budget per user per day.** Track each user's spend across runs (chapter 2's accounting, summed), and refuse new runs, or require approval, past a daily limit.

**Use batch processing for work nobody's waiting for.** Nightly reviews of every open pull request, or re-running an eval suite, don't need streaming or fast responses. Chapter 19 shows how the Batches API cuts their cost in half.

## 11. Exercises

1. Turn the end-to-end test into assertions rather than prints: event kinds after reconnection, the denial on timeout, the 429, the cancelled status and the released slot.
2. Add `GET /runs/{id}` returning the run's status and event count, and use it in the test instead of reaching into the manager.
3. Persist events to SQLite (the `rusqlite` crate, or `sqlx`): an `events` table with `(run_id, id, kind, data)`, written on `emit`, read by `follow`. Restart the server mid-run and check that the event history survives.
4. Implement a daily spend limit per user: record each run's cost when it ends, and reject `POST /runs` once the user's spend for the day passes the limit.
5. Make the agent emit `text` events only every 100 milliseconds (batching deltas), and measure how many events a typical run produces with and without batching.
6. Write the race from section 9 as a test that fails reliably: give `EventLog` a hook that pauses between the check and the waiter's creation, and emit an event during the pause. Then fix the order and watch it pass.
7. Design (on paper) the changes needed to run API servers and agent workers as separate processes on separate machines. What moves out of memory, and what becomes a message between them? What happens to the `oneshot` channels?

## 12. Checkpoint

You should now be able to answer these:

- Why should an agent run's lifetime be independent of any HTTP connection?
- What does an event log give you, how does `Last-Event-ID` reconnection work, and why must a follower create its `Notified` waiter before checking the log?
- How do approvals work without a terminal, and why do a timeout and a dropped sender both deny?
- What limits does the server enforce per run, per user and globally, and how does each get released?
- What does `abort()` do to a running agent, and what runs when it does?
- What would you change to make runs survive a server restart?

Next, [chapter 19](19-cost-and-latency-engineering.md) turns to what all those runs cost and how long they take, and how to bring both down without making the agent worse.
