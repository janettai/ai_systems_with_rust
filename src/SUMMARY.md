# Summary

[Designing AI Systems from First Principles in Rust](README.md)

# Part I: The Model as a Component

- [1. What a Model Call Is](tutorials/01-what-a-model-call-is.md)
- [2. Tokens, Cost, and Latency](tutorials/02-tokens-cost-and-latency.md)
- [3. Prompts as Interfaces](tutorials/03-prompts-as-interfaces.md)
- [4. Structured Output and Validation](tutorials/04-structured-output-and-validation.md)
- [5. Reliability at the API Boundary](tutorials/05-reliability-at-the-api-boundary.md)

# Part II: Workflows Before Agents

- [6. Composing Calls](tutorials/06-composing-calls.md)
- [7. Retrieval](tutorials/07-retrieval.md)
- [8. Evals: Measuring a Non-Deterministic System](tutorials/08-evals-measuring-a-non-deterministic-system.md)

# Part III: Agents

- [9. The Agent Loop](tutorials/09-the-agent-loop.md)
- [10. Designing Tools](tutorials/10-designing-tools.md)
- [11. Context Engineering](tutorials/11-context-engineering.md)
- [12. Memory and State](tutorials/12-memory-and-state.md)
- [13. Planning and Long-Horizon Work](tutorials/13-planning-and-long-horizon-work.md)
- [14. Multi-Agent Systems](tutorials/14-multi-agent-systems.md)

# Part IV: Safety and Control

- [15. Sandboxing and Permissions](tutorials/15-sandboxing-and-permissions.md)
- [16. Prompt Injection and Untrusted Content](tutorials/16-prompt-injection-and-untrusted-content.md)
- [17. Guardrails and Human Oversight](tutorials/17-guardrails-and-human-oversight.md)

# Part V: AI Systems in Production

- [18. Serving AI Applications](tutorials/18-serving-ai-applications.md)
- [19. Cost and Latency Engineering](tutorials/19-cost-and-latency-engineering.md)
- [20. Observability for AI Systems](tutorials/20-observability-for-ai-systems.md)
- [21. Evaluating Agents in Production](tutorials/21-evaluating-agents-in-production.md)
- [22. Capstone: Shipping `tern`](tutorials/22-capstone-shipping-tern.md)

# Appendices

- [A. Rust for This Book](appendices/a-rust-for-this-book.md)
    - [A.1 Ownership in Async Code](appendices/a1-ownership-in-async-code.md)
    - [A.2 Traits, Generics and dyn](appendices/a2-traits-generics-and-dyn.md)
    - [A.3 Errors: thiserror and anyhow](appendices/a3-errors.md)
    - [A.4 serde in Depth](appendices/a4-serde-in-depth.md)
    - [A.5 Async and Tokio in Depth](appendices/a5-async-and-tokio-in-depth.md)
    - [A.6 Streams](appendices/a6-streams.md)
    - [A.7 Shared State and Concurrency](appendices/a7-shared-state-and-concurrency.md)
    - [A.8 Performance and Profiling](appendices/a8-performance-and-profiling.md)
    - [A.9 Testing](appendices/a9-testing.md)
    - [A.10 Cargo and Tooling](appendices/a10-cargo-and-tooling.md)
- [B. The Model Context Protocol](appendices/b-the-model-context-protocol.md)
- [C. Hosted Agent Platforms](appendices/c-hosted-agent-platforms.md)
- [D. Reading List](appendices/d-reading-list.md)
