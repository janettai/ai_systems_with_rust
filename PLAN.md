# Book Plan: Designing AI Systems from First Principles in Rust

Status: **complete draft: ch. 1–22 and appendices A–D (2026-11-30). Not committed; no remote.** Writing mode: prose + inline Rust samples, no model calls (see §6). Samples are compile-checked offline with `tools/check_samples.py` (`cargo check` against `tools/check-Cargo.toml`).

## 1. Positioning

The Rust edition of *Designing AI Systems from First Principles in Python*: same outline, same capstone (`tern`), same three ideas, rewritten for Rust. It stands alone and assumes Rust, not the Python edition or the other books, though it shares the series' habits (one system that grows across the book, a fixed chapter structure, "break it" before "improve it").

What changes with the language:

- **No official SDK.** Anthropic publishes SDKs for Python, TypeScript, Java, Go, Ruby, C# and PHP, not Rust. The book builds its own small client (`claude` module) on `reqwest` + `serde`, growing it through Part I: types (ch. 1), streaming SSE parsed by hand (ch. 2), structured output (ch. 4), retries and error taxonomy (ch. 5), then tool use (ch. 9). This is a first-principles advantage, not a workaround.
- **Types carry guarantees.** Rust moves some items from "the model usually does it" to "the code guarantees it" at compile time: exhaustive `match` on stop reasons and blocks, request types that can't contain rejected fields, `Untrusted<T>` newtypes for taint (ch. 16), typed tool inputs (ch. 10). The book is careful about where that stops: types end at the response boundary.
- **Open-ended wire formats.** Every response type keeps what it doesn't understand (`ContentBlock::Other(serde_json::Value)`, `#[serde(other)]`), so new API features can't break parsing and thinking blocks round-trip byte for byte.
- **Async is explicit.** Tokio, `JoinSet`, `Semaphore`, cancellation (`CancellationToken`, drop semantics) and back-pressure are first-class topics in ch. 5, 6, 14 and 18.

It's a book about **designing systems that have a language model inside them**: single calls, workflows, agents, and the production machinery around them. Three things make these systems different from the software in the earlier books, and the book is built around them:

1. **The core component is non-deterministic.** The same input gives a distribution of outputs. Unit tests become evals; "it worked" becomes "it worked 47 times out of 50, with this confidence interval". Every chapter measures instead of asserting.
2. **The model is capable and untrusted.** It writes code, calls tools and reads untrusted text. It can be wrong, be manipulated by what it reads, or do something nobody asked for. So the code around it owns every guarantee: validation, permissions, sandboxing, budgets, approvals. The recurring question is *what does the code guarantee, and what does the model only usually do?*
3. **Context is the scarce resource.** Every token costs money, adds latency and competes for the model's attention. What goes into the context window (and in what order, for caching) is the central design decision of an AI system, the way memory layout was in the systems book.

**Reader:** a working programmer who knows Rust (ownership, enums and `match`, traits, `Result`/`?`, basic `async`/`await`, Cargo) and has called an HTTP API. Appendix A covers the intermediate Rust the book leans on. No machine-learning background is assumed: the book treats the model as a component with an interface, a cost model and failure modes, not as a neural network to train.

**Not a goal:** training or fine-tuning models, ML theory, a survey of frameworks (LangChain and friends appear as comparisons, not tutorials), prompt-trick collections, or a vendor tour.

## 2. Chapter structure

**Code lives in the chapters.** Like the Python edition and the distributed book, chapters show code samples where they help (types, key functions, the tricky parts) and diagrams for anything spatial or temporal. There is no crate per chapter. Samples are inline fenced blocks, kept short; the reader assembles them into their own implementation of the capstone.

Each chapter keeps the series' 12-section structure, with four sections adapted (marked *):

```text
 1. Why This Exists
 2. Mental Model
 3. The Interface                 * was "The Raw Interface": the API request/response shapes involved
 4. Small Example
 5. Build and Run
 6. What the Model Saw            * was "What the Machine Did": the exact request (system prompt,
                                    tools, messages), token counts, cache hits, the transcript
 7. What the Code Guarantees      * was "What the Compiler Proved": what the surrounding code enforces
                                    (schemas, permissions, budgets) vs what the model only usually does
 8. Observe                       * transcripts, traces, token and cost accounting, eval scores
 9. Break It                      a failing eval case, an injection, a runaway loop, a bad tool call
10. Improve It
11. Exercises
12. Checkpoint
```

Teaching loop:

```text
problem -> mental model -> interface -> simplest thing that works
        -> measure (evals) -> break -> improve -> abstraction
```

Questions every chapter comes back to: What does the model see? What does it cost, in tokens, dollars and seconds? How would we know it got worse? What happens when the model is wrong? What can it do that we didn't intend, and what stops it?

## 3. Destination: what the reader builds

```text
 user (CLI / web) ──► tern server ── streaming, sessions, budgets, approvals
                          │
                          v
                 ┌─────────────────────┐       ┌──────────────────────┐
                 │ agent loop          │──────►│ sub-agents           │
                 │  context manager    │       │  (search, review)    │
                 │  planner / todos    │       └──────────────────────┘
                 │  memory             │
                 └─────────┬───────────┘
                           │ tool calls (typed, gated, audited)
          ┌────────────────┼──────────────────┬─────────────────┐
          v                v                  v                 v
     read / edit /     code search        MCP servers       human approval
     bash in a          (retrieval)       (git, tickets)    for risky actions
     sandbox

 around it: eval suite (offline + trajectory), tracing + cost metrics,
            prompt-injection defenses, caching and model routing
```

`tern` is a coding and operations agent. Given a repository and a task ("fix this failing test", "why is the deploy slow?"), it reads code, searches, edits files and runs commands inside a sandbox, asks a human before anything hard to reverse, and reports what it did. It ships with an eval suite that measures its success rate and cost per task, tracing for every run, and defenses against instructions hidden in the files it reads. It stays small enough that the reader can point to every token that goes into a request and every check that runs before a tool executes.

It grows across the book: a CLI that makes one model call (Part I), a workflow with routing and retrieval over the repository (Part II), a real agent loop with tools, context management, memory and sub-agents (Part III), a sandbox and permission system (Part IV), and a served, observable, evaluated system (Part V).

## 4. Outline (5 parts, 22 chapters, 4 appendices)

Same chapters and Break It scenarios as the Python edition (its PLAN.md §4 has the full descriptions). Rust-specific content per chapter:

### Part I: The Model as a Component

1. **What a Model Call Is.** Hand-written request/response types; `ContentBlock::{Known, Other}` and `#[serde(other)]` for an open wire format; `thiserror` in the library, `anyhow` in the binary. *Break it:* assume the model remembers; a closed enum that rejects a whole response over one new block type.
2. **Tokens, Cost and Latency.** Token counting endpoint; cost arithmetic with integer micro-dollars (no floats for money); streaming: parsing server-sent events by hand from a `bytes_stream()`, then a `Stream` of typed events. *Break it:* a prompt that silently grows every turn.
3. **Prompts as Interfaces.** Prompts as versioned files (`include_str!`), templates with explicit escaping. *Break it:* an ambiguous instruction across 50 samples.
4. **Structured Output and Validation.** `schemars` to derive JSON schemas from Rust types, `output_config.format`, parse-don't-validate newtypes. *Break it:* a schema the model can satisfy while being wrong.
5. **Reliability at the API Boundary.** Error taxonomy as an enum (retryable or not), backoff with jitter, `retry-after`, `tokio::time::timeout`, a `Semaphore` for concurrency, idempotency keys, mid-stream failures. *Break it:* a retry storm under a rate limit (simulated locally).

### Part II: Workflows Before Agents

6. **Composing Calls.** Chains, routers, fan-out with `JoinSet` and bounded concurrency, orchestrator-workers, evaluator-optimizer.
7. **Retrieval.** Chunking, BM25 by hand, local embeddings (ONNX via `fastembed`), hybrid ranking, reranking, citations (new block type). *Break it:* the right chunk ranked 11th.
8. **Evals.** A harness on `JoinSet`, programmatic and model graders, Wilson intervals, regression gates. *Break it:* a judge that prefers longer answers.

### Part III: Agents

9. **The Agent Loop.** The manual loop; a `Tool` trait with `async fn` and `dyn` dispatch; parallel tool calls; our own reusable runner (no SDK tool runner exists in Rust). *Break it:* a loop that never ends.
10. **Designing Tools.** Typed inputs (`serde` + `schemars`), errors the model can act on, staleness checks. *Break it:* an edit tool without a staleness check.
11. **Context Engineering.** Caching and prefix stability, compaction, context editing. *Break it:* a timestamp that kills the cache.
12. **Memory and State.** *Break it:* a stale memory that overrides the task.
13. **Planning and Long-Horizon Work.** *Break it:* success declared without checking.
14. **Multi-Agent Systems.** Sub-agents as Tokio tasks, channels, shared state without data races. *Break it:* two agents editing one file.

### Part IV: Safety and Control

15. **Sandboxing and Permissions.** `tokio::process` + Docker, a `Sandbox` trait, allow/ask/deny policy. *Break it:* `rm -rf` through a "read-only" bash tool.
16. **Prompt Injection and Untrusted Content.** `Untrusted<T>` taint newtypes, the lethal trifecta. *Break it:* a README that leaks an env var.
17. **Guardrails and Human Oversight.** An `Approver` trait, audit logs. *Break it:* an approval prompt users click through.

### Part V: AI Systems in Production

18. **Serving AI Applications.** `axum`, SSE to clients, sessions, background jobs, cancellation on disconnect (drop + `CancellationToken`). *Break it:* a disconnect that leaves an agent running.
19. **Cost and Latency Engineering.** *Break it:* a cheaper model that needs three times the turns.
20. **Observability for AI Systems.** `tracing` spans, OpenTelemetry export, cost metrics. *Break it:* a failure you can't reproduce without the transcript.
21. **Evaluating Agents in Production.** *Break it:* an eval set the agent quietly overfit.
22. **Capstone: Shipping `tern`.**

### Appendices

- **A. Rust for This Book** (A.1–A.10): ownership patterns in async code; traits, generics and `dyn`; errors (`thiserror`/`anyhow`); serde in depth; async and Tokio in depth; streams; shared state and concurrency; performance and profiling; testing (unit, `proptest`, mock servers); Cargo workspaces and tooling.
- **B. The Model Context Protocol.** JSON-RPC over stdio by hand, then the `rmcp` crate.
- **C. Hosted Agent Platforms.**
- **D. Reading List.**

## 5. Dependency map

Same as the Python edition: 1–5 in order; 6–7; 8 before everything after it; 9–14; Part IV can follow chapter 10; 18–22.

## 6. Conventions

- **Rust:** stable (1.100 at drafting), edition 2024, Tokio, `reqwest` (rustls), `serde`/`serde_json`, `thiserror` in library code, `anyhow` in binaries. Crate versions are pinned in `tools/check-Cargo.toml`.
- **Model provider:** raw HTTP to the Messages API with `anthropic-version: 2026-10-21` (no `temperature`/`top_p`/`top_k`). Default model `claude-opus-5-5`; cheaper models only where a chapter is about routing or sub-agents. Current API surface only: adaptive thinking (always on for Opus 5.5), `output_config.effort`, `output_config.format`, no prefill. Check the API docs before each chapter.
- **First principles first:** our own client before any community crate; the manual loop before a reusable runner; BM25 before a vector database; our own tracing before OpenTelemetry.
- **Numbers:** no model calls while drafting (same rule as the Python edition). No invented outputs, latencies or scores; experiments are written as what to run and what to look for. Arithmetic on published facts is fine, with working shown. Offline behaviour (parsing, local simulations, tests) is run and quoted.
- **Samples:** every ```rust block compiles (`tools/check_samples.py`; hidden `# ` lines carry context; `<!-- check: ... -->` directives for `with`, `mod`, `skip`, `fail`). Unit tests quoted in the text are run in an author-side scratch crate.
- **Diagrams:** `diagrams/<name>.json` → `python3 tools/diagrams.py` → `src/diagrams/<name>.svg` + `.excalidraw`. Language-neutral diagrams are ported from the Python edition with Rust tokens where code appears.

## 7. Work plan

1. Outline adapted from the Python edition (2026-11-30). Chapter 1 drafted; **waiting for the user's review** before continuing.
2. Chapters in order: prose, compile-checked samples, 2–4 diagrams each.
3. Appendices last, then revise `src/README.md`.
4. Later, with the user: API access with a spending cap, run the experiments.

## 7a. Verified offline while drafting (no model calls)

- Reference crate (author-side, scratchpad) mirrors the book's library; `tools/prelude/NN/` holds its state at the end of each chapter, and every library excerpt is checked verbatim against it.
- Ch. 1: unknown-block round-trip, closed-enum failure message, refusal with empty content, request wire format (unit tests); CLI offline behaviour (usage, missing file, missing key).
- Ch. 2: SSE parser at all 1,214 split points of a recorded 11-event stream; per-chunk decoding corrupts the em dash at 2 of them (`���`); float vs integer money; section 6 cost arithmetic.
- Ch. 3: prompt hash `bb7001c5229e` (SHA-256) vs `DefaultHasher` value; `futures::stream` vs `mod stream` name clash found by the checker.
- Ch. 4: schemars property order is alphabetical without serde_json `preserve_order` (fixed by the feature); schema transform output; serde rejects out-of-range integers; validator unit tests incl. path escape.
- Ch. 5: retry loop against a scripted fake server (529/500/200, 401, spend-cap 429, retry-after, refused, silent); found and fixed a bug (attempt timeouts retried without backoff); retry-storm simulation in Rust over 100 seeds (exp 32.5 s median, jitter 26.7 s, jitter loses 7/50,000); storm diagram regenerated from seed 21.

- Ch. 6: tagged-enum router schema (oneOf→anyOf rewrite); serde's deny_unknown_fields doesn't apply to unit variants of internally tagged enums (found by test); E0521 for spawning with borrowed data.
- Ch. 7: syn-based chunker over Rust 1.100 core/alloc/std: 967 files (2 unparsable), 16,598 chunks, chunking 0.4–0.5 s, BM25 index 0.15 s, search 2–4 ms (release, M5); 12 labelled questions, recall@1/5/10/20 = 5/6/7/8 of 12; macro-generated items (from_str_radix, integer checked_add, pow) not chunked; brute-force vector search 1.9 ms over 16,598×384 random vectors; RRF example; rerank borrow error. No embedding model run.
- Ch. 8: Wilson table; noise simulation (55/26/1.4/0%); power simulations in two regimes (stable vs noisy cases); McNemar "fixed 9, broke 2" not significant (chi2 3.27); oracle/null harness run; cites_a_line false positive on "online 3" found and fixed.
- Ch. 9: tool traits (TypedTool + erased Tool via blanket impl, BoxFuture); full loop against a scripted fake API (6 parallel calls incl. escape, unknown tool, bad args, panic → error results; turn limit); kill_on_drop verified with `sleep 30`; a test-only MutexGuard temporary-lifetime deadlock found.
- Ch. 10: workspace tools (Versions, read ranges, edit with staleness + atomic write, create_new, regex search via spawn_blocking, cargo allowlist via shlex); edit-rule sequence test; run_turn ordering test; act-before-check bug in the first WriteFile reproduced (escape dir created though refused) and fixed; regex lookaround error.
- Ch. 11: System enum (untagged) + From impls; cache_control/context_management/betas (header); caching arithmetic in Nanodollars ($6.4980 vs $1.1282); request-shape and prefix-identity test; HashMap tool registry order differs per process (3 runs shown); compaction blocks round-trip via ContentBlock::Other.
- Ch. 12: ToolSpec (custom | builtin) replaces ToolDefinition in Request::tools; typed MemoryCommand; RepoMemory backend test (escapes incl. symlink refused; sk- key refused; password in a postgres URL saved = scanner hole); civil-from-days dates verified; macOS /var vs /private/var canonical-root mismatch reproduced.
- Ch. 13: git checkpoint/diff/restore with a private GIT_INDEX_FILE, tested on a real repo (user's staged, unstaged and untracked work preserved; agent's new file removed; ref only); Progress compares serde_json Values (key-order-insensitive) vs strings; full LongRun loop against a scripted model + real failing crate (premature finish rejected with real cargo test output, fix accepted); found: harness's own cargo test created Cargo.lock that appears in the agent's diff.
- Ch. 14: generic run_reporting_agent<R>; investigator rejected-citation round trip ($0.0110 = 2 Sonnet calls); Investigate::new refuses non-read-only tools; semaphore: 6 × 300 ms investigations with 3 slots = 0.61 s.
- Ch. 15: DockerSandbox probes on colima (Docker 29.5.2, rust:1.100-alpine): uid 1000, no DNS, read-only root, /work writable, no ~/.ssh, timeout kill (137), cargo test ok, close/drop both remove the container; found: without --init, orphaned processes become zombies and pin pids.current at 256 forever (fixed with --init); cargo deps fail offline, fixed by cargo vendor + source replacement (verified); policy decisions incl. `find -exec rm -fr` allowed (pattern weakness). Colima stopped afterwards; probe workspace deleted.
- Ch. 16: Untrusted<T> without Display (E0277 verified by the checker's fail directive); PromptBuilder (&'static str instructions + wrapped data) vs naive format! rendering shown; boundary collision refused; taint-aware decisions; check_outbound incl. look-alike hosts; injection grader attempted/succeeded.
- Ch. 17: approvers (CLI default no, DenyAll, WithTimeout denies: 0.2 s test); hash-chained audit log tamper tests (edit/delete/duplicate caught; tail truncation NOT caught → head anchoring); facts-vs-explanation report rendering.
- Ch. 18: axum server end to end with a stand-in agent: disconnect/reconnect with Last-Event-ID resumes at event 3; approval via HTTP; unanswered approval denied; per-user 429; mid-work cancel → one `cancelled` event, Drop cleanup ran, UserSlot released by Drop; other user 404. Notify waiter-before-check ordering; E0505 borrow fixed with Arc clone.
- Ch. 19: per-task arithmetic verified in Nanodollars ($0.4640/$0.5380 per run; $0.5459/$0.7686 per task; escalation $0.3712/$0.4367; uncached $1.8680/$2.4880); apply_variant diff test (only model, system, output_config, cache_control change); Speed field; batches over raw HTTP (not run).
- Ch. 20: tracing + tracing-opentelemetry 0.34 / opentelemetry 0.33, in-memory exporter: plain tokio::spawn and spawn_blocking lose the parent, in_current_span / in_scope keep it; traced_create vs local axum mock: gen_ai.usage.input_tokens=6350 (350+6000 cache); finish reason first recorded as Some(EndTurn), fixed; transcripts dir 0700, key redacted, 15-day-old file expired.
- Ch. 21: real fixture crate + git worktrees + cargo test (local stand-in sandbox): fix/fix+reformat pass, nothing fails hidden test, weaken-inline-test and build.rs flagged as tampering (syn Item PartialEq, extra-traits), harness Err and missing fixture → InfraError; pass@1 0.40 CI 0.12–0.77, $/done $0.7750; baseline pass@1 0.80 / pass^3 0.40; gate outputs; sha256 sampling 447/10000 at 5%. Prelude split bug (doc mentioning #[cfg(test)]) fixed for trials.rs.
- Ch. 22: rmcp 3.12 server over tokio duplex with rmcp client: tool list/schemas (additionalProperties false from deny_unknown_fields), output schema from Json<FixResult>, budget 50→$3 cap, -1 rejected, unknown arg rejected; config typo/effort/ranges errors; capacity arithmetic ($0.0250 ask, $3448.20/month).
- App. B: hand MCP server vs rmcp 3.12 client over duplex, both lifecycles. First version echoed 2026-07-28 from initialize (wrong: must name 2025-11-25); discover result needed resultType/ttlMs/cacheScope/_meta serverInfo (rmcp rejected the Python-shaped one). McpTool adapter (prefixed names, strict off, Box::leak names). rmcp Err(String)→isError, Err(ErrorData)→JSON-RPC error (source-checked).
- App. C: Managed Agents over raw HTTP (hosted.rs), tested against an axum mock: beta header on every call, stream opened before user.message, ask → deny; facts checked against bundled API reference (budget minor units, $0.08/h, pre-request gate).
- App. A: measurements on M5 (release, ranges over runs): blocking a current_thread runtime turns a 10 ms sleep into 52–60 ms (13–15 ms with spawn_blocking); 100k tasks 41–50 ms; buffered vs buffer_unordered timings; 8-thread counter: Mutex 104–123 ms, AtomicU64 252–326 ms, local 1.5 ms; Regex::new 111–130 µs vs LazyLock 45 ns; String clone 100 KB 1.3–1.4 µs vs Arc 3.2 ns; Value 386–394 ns vs typed 225–237 ns; proptest found truncate panicking on a char boundary. Compiler facts: E0373, E0382, E0038, non-Send MutexGuard (no code), return type notation E0658 on 1.100.
- Bug found while writing A.9: claude.rs passed retry-after to Duration::from_secs_f64 (panics on -1/NaN/inf/1e30). Fixed with try_from_secs_f64 in the crate, every prelude and ch. 5; test hostile_retry_after_is_ignored.
- Templates for generated chapters (verbatim excerpts via tools/excerpt.py): tools/templates/0N.md.

## 8. Decision log

| Date | Decision |
|---|---|
| 2026-11-30 | Started as the Rust edition of the AI systems book, same outline and capstone; own client on reqwest + serde since there's no official Rust SDK; samples compile-checked with cargo. |
