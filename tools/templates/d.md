# D. Reading List

Each part of this book compresses material that has much more written about it. These are the sources worth your time, grouped by the part they extend, with a note on what each adds. The starred entry in each group is the one to read first.

The field moves quickly, and blog posts from model providers and practitioners are often the best current writing on it. Check dates, and prefer sources that show measurements over ones that only state opinions.

## Models as components (Part I)

- ★ **Chip Huyen, *AI Engineering: Building Applications with Foundation Models*** (O'Reilly, 2025). The broadest single book on building with models: evaluation, prompting, retrieval, agents, fine-tuning, inference cost and latency. A good companion to every part of this one.
- **Stephen Wolfram, *What Is ChatGPT Doing … and Why Does It Work?*** (Wolfram Media, 2023). An accessible explanation of next-token prediction and sampling, the mental model behind chapter 1.
- **Ashish Vaswani et al., "Attention Is All You Need"** (NeurIPS 2017). The transformer paper. Not needed to build systems, but worth reading once to know what's inside the component.
- **The Anthropic documentation** (platform.claude.com/docs), especially the prompt engineering guides, prompt caching, structured outputs and token counting pages. The source of truth for the API details in chapters 1–5, and updated as the API changes. With no official Rust SDK, the API reference pages (request and response shapes, streaming events, error types) are what `tern`'s client is written against.
- **Marc Brooker, "Exponential Backoff and Jitter"** (AWS Architecture Blog, 2015). The simulation-driven case for jitter that chapter 5's experiment reproduces.

## Workflows, retrieval and evals (Part II)

- ★ **Anthropic, "Building Effective Agents"** (2024). The workflow patterns of chapter 6 (chaining, routing, parallelization, orchestrator-workers, evaluator-optimizer) and the argument for starting simple before building agents.
- **Christopher Manning, Prabhakar Raghavan and Hinrich Schütze, *Introduction to Information Retrieval*** (Cambridge University Press, 2008; free online). Indexing, ranking and evaluation from first principles: the textbook behind chapter 7.
- **Stephen Robertson and Hugo Zaragoza, "The Probabilistic Relevance Framework: BM25 and Beyond"** (Foundations and Trends in Information Retrieval, 2009). Where BM25's formula comes from, and why each part is there.
- **Patrick Lewis et al., "Retrieval-Augmented Generation for Knowledge-Intensive NLP Tasks"** (NeurIPS 2020). The paper that named retrieval-augmented generation.
- **Gordon Cormack, Charles Clarke and Stefan Büttcher, "Reciprocal Rank Fusion Outperforms Condorcet and Individual Rank Learning Methods"** (SIGIR 2009). The origin of chapter 7's `fuse`.
- **Anthropic, "Introducing Contextual Retrieval"** (2024). Prepending context to chunks before indexing, measured.
- **Evan Miller, "Adding Error Bars to Evals: A Statistical Approach to Language Model Evaluations"** (2024). Confidence intervals, paired comparisons and sample sizes for evals, in more depth than chapter 8.
- **Lianmin Zheng et al., "Judging LLM-as-a-Judge with MT-Bench and Chatbot Arena"** (NeurIPS 2023). Position, verbosity and self-preference biases in model judges, measured.
- **Eugene Yan, Bryan Bischof, Charles Frye, Hamel Husain, Jason Liu and Shreya Shankar, "What We Learned from a Year of Building with LLMs"** (2024). Practitioners' lessons on evals, retrieval and operations.
- **Hamel Husain, "Your AI Product Needs Evals"** (2024). A short, practical argument for building evals before anything else.

## Agents (Part III)

- ★ **Anthropic, "Effective Context Engineering for AI Agents"** (2025). Context as a finite resource for agents: the ideas behind chapter 11.
- **Shunyu Yao et al., "ReAct: Synergizing Reasoning and Acting in Language Models"** (ICLR 2023). The interleaved reason-act loop that tool-using agents grew from.
- **John Yang et al., "SWE-agent: Agent-Computer Interfaces Enable Automated Software Engineering"** (NeurIPS 2024). Designing tools for models as interfaces in their own right, with measurements: chapter 10's subject.
- **Anthropic, "Writing Effective Tools for Agents — with Agents"** (2025). Tool naming, descriptions, output size and evaluation, from practice.
- **Anthropic, "How We Built Our Multi-Agent Research System"** (2025). When multi-agent designs pay off, what they cost, and how they fail.
- **Nelson Liu et al., "Lost in the Middle: How Language Models Use Long Contexts"** (TACL 2024). Measurements of how position in a long context affects what models use.

## Safety and control (Part IV)

- ★ **Simon Willison's writing on prompt injection** (simonwillison.net), starting with "Prompt Injection Attacks against GPT-3" (2022) and "The Lethal Trifecta for AI Agents" (2025). The clearest ongoing account of the problem chapter 16 is about, and the source of the trifecta framing.
- **Kai Greshake et al., "Not What You've Signed Up For: Compromising Real-World LLM-Integrated Applications with Indirect Prompt Injection"** (AISec 2023). Injection through retrieved and tool-provided content, demonstrated.
- **OWASP, "Top 10 for Large Language Model Applications"**. A checklist of common vulnerability classes, useful for reviews.
- **Jerome Saltzer and Michael Schroeder, "The Protection of Information in Computer Systems"** (Proceedings of the IEEE, 1975). Least privilege, fail-safe defaults and the other design principles chapter 15 applies to agents. Old, short and still right.
- **Norm Hardy, "The Confused Deputy"** (ACM SIGOPS Operating Systems Review, 1988). The classic description of a privileged program tricked into misusing its authority: an injected agent is a confused deputy.

## AI systems in production (Part V)

- ★ **Betsy Beyer et al. (eds.), *Site Reliability Engineering*** (O'Reilly, 2016; free online). Service-level objectives, handling overload, cascading failures and monitoring: the operational foundation under chapters 18–20.
- **Martin Kleppmann, *Designing Data-Intensive Applications*** (O'Reilly, 2017). Queues, durability and the system-design background for making chapter 18's runs durable and scalable.
- **John D. C. Little, "A Proof for the Queuing Formula: L = λW"** (Operations Research, 1961). The law behind chapter 22's capacity estimate.
- **The OpenTelemetry documentation**, including the semantic conventions for generative AI (opentelemetry.io). The standard names chapter 20 uses.
- **Mark Chen et al., "Evaluating Large Language Models Trained on Code"** (2021). Introduced pass@k for code generation.
- **Shunyu Yao et al., "τ-bench: A Benchmark for Tool-Agent-User Interaction in Real-World Domains"** (2024). Introduced pass^k to measure agents' consistency across repeated trials, chapter 21's reliability metric.
- **Carlos Jimenez et al., "SWE-bench: Can Language Models Resolve Real-World GitHub Issues?"** (ICLR 2024). Real repository issues with hidden tests as an agent benchmark: the model for chapter 21's eval tasks.

## The protocol and the platform (appendices B and C)

- ★ **The Model Context Protocol specification and documentation** (modelcontextprotocol.io). Every method, the versioning rules, transports and authorization.
- **The `rmcp` repository** (github.com/modelcontextprotocol/rust-sdk). The official Rust SDK; its tests are a precise, executable reference for message shapes, as appendix B found.
- **The JSON-RPC 2.0 specification** (jsonrpc.org). Two pages that define the message format underneath MCP.
- **The Claude Managed Agents documentation** (platform.claude.com/docs). Agents, environments, sessions, tools, permissions, vaults and budgets, for appendix C.

## Rust (appendix A)

- ★ **Jon Gjengset, *Rust for Rustaceans*** (No Starch Press, 2021). Intermediate Rust in depth: types and layout, trait objects and generics, error handling, async, testing and API design. The long version of most of appendix A.
- **Mara Bos, *Rust Atomics and Locks*** (O'Reilly, 2023; free online). How mutexes, condition variables, channels and atomics actually work, from the ground up: the background to A.7's shared state.
- **The Tokio tutorial** (tokio.rs/tokio/tutorial), and **Alice Ryhl's articles** "Async: What is blocking?" (2020) and "Actors with Tokio" (2021). Tasks, channels, cancellation and why blocking the runtime hurts, by one of Tokio's maintainers (A.5, A.6).
- ***Asynchronous Programming in Rust*** (rust-lang.github.io/async-book). Futures, `Pin`, executors and streams, from the language's side rather than the runtime's.
- **Nicholas Nethercote, *The Rust Performance Book*** (nnethercote.github.io/perf-book). Profiling, allocation, build configuration and benchmarking, briefly and practically (A.8).
- **Luca Palmieri, *Zero To Production In Rust*** (2022). A web service built test-first, with structured logging, configuration, error handling and deployment: the production habits behind chapters 18 and 20, at book length.
- **The serde documentation** (serde.rs), especially the attributes and enum representation pages. Everything A.4 uses, and the edge cases (like `deny_unknown_fields` and internally tagged enums) that chapter 4 ran into.
- **The `tracing` documentation** (docs.rs/tracing), especially spans, `Instrument` and the subscriber layers. The full story behind chapter 20's spans and the "declare fields up front" rule.
- **The `proptest` book** (proptest-rs.github.io/proptest). Property-based testing and shrinking beyond A.9's examples.
- ***The Cargo Book*** (doc.rust-lang.org/cargo) and the **Rust API Guidelines** (rust-lang.github.io/api-guidelines). Workspaces, features, build scripts and vendoring (A.10); naming, documentation and the conventions a public crate's users will expect.
