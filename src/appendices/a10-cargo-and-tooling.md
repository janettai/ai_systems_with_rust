# A.10 Cargo and Tooling

`tern` started as one crate with one `main.rs` and grew to twenty-odd modules, a server, an MCP endpoint, examples and a test suite. This page covers the Cargo features that keep a project like that manageable: workspaces, features, profiles, dependency hygiene, offline builds (which chapter 15's sandbox depends on), and the tools worth running on every change.

## Packages, crates and targets

A **package** is a directory with a `Cargo.toml`. It contains **targets**: at most one library (`src/lib.rs`), any number of binaries (`src/main.rs`, `src/bin/*.rs`), examples (`examples/*.rs`), integration tests (`tests/*.rs`) and benchmarks (`benches/*.rs`). Each target is compiled as a separate **crate**.

The book's reference crate is a single binary with its modules declared in `main.rs`, which is the simplest thing that works. A project meant to be used by others should be a library with a thin binary on top: put the code in `src/lib.rs` and its modules, and make `src/main.rs` parse arguments and call into the library. That's what lets integration tests, examples and other binaries (an `mcp` server, a `tern-eval` runner) share the code, and it's the structure chapter 21 requires of eval fixtures, whose hidden tests can see only a library's public API.

## Workspaces

When one package becomes several (a core library, a CLI, a server, an eval runner with heavy dependencies the others don't need), a **workspace** builds them together with one lock file and one `target/` directory:

```toml
# Cargo.toml at the repository root
[workspace]
members = ["crates/tern-core", "crates/tern-cli", "crates/tern-server", "crates/tern-eval"]
resolver = "3"

[workspace.package]
edition = "2024"
rust-version = "1.90"

[workspace.dependencies]
tokio = { version = "1.54", features = ["full"] }
serde = { version = "1", features = ["derive"] }
serde_json = { version = "1", features = ["preserve_order"] }
```

```toml
# crates/tern-server/Cargo.toml
[package]
name = "tern-server"
version = "0.1.0"
edition.workspace = true

[dependencies]
tern-core = { path = "../tern-core" }
tokio.workspace = true
axum = "0.8"
```

`[workspace.dependencies]` declares versions and features once; members opt in with `dep.workspace = true`. That keeps every crate on the same `serde_json` features, which matters more than it looks: Cargo unifies features across a build, so if one crate enables `preserve_order`, every crate gets it, and a crate that silently depended on sorted keys changes behaviour. Declaring it once makes the choice visible.

Split along dependency lines, not by size: the server pulls in `axum`, the eval runner pulls in `syn` and statistics, and neither should be compiled to build the CLI.

## Features

Features are named, additive switches in `Cargo.toml` that enable optional dependencies and code:

```toml
[features]
default = []
otel = ["dep:opentelemetry", "dep:opentelemetry_sdk", "dep:tracing-opentelemetry"]
mcp = ["dep:rmcp"]

[dependencies]
opentelemetry = { version = "0.33", optional = true }
opentelemetry_sdk = { version = "0.33", optional = true }
tracing-opentelemetry = { version = "0.34", optional = true }
rmcp = { version = "3.12", optional = true, features = ["server", "macros", "transport-io"] }
```

Code behind a feature is gated with `#[cfg(feature = "otel")]`. Features must be **additive**: enabling one may add capabilities but must never change or remove behaviour, because Cargo unifies them and a crate can't know who else enabled what. So "use a different allocator" is a fine feature; "turn off sandboxing" is not.

Most of what the book adds with `cargo add --features …` is a dependency's features: `reqwest`'s `rustls` instead of the default native TLS, `tokio`'s `full`, `syn`'s `full` and `extra-traits` (chapter 21), `opentelemetry_sdk`'s `testing`. Check `cargo tree -e features` when a build pulls in more than you expect.

## Profiles

Profiles set compiler options per build kind. A.8 covers `release` for speed and profiling. Two more settings are worth knowing:

```toml
[profile.dev.package."*"]
opt-level = 2          # optimize dependencies in debug builds: tests using regex/serde get much faster

[profile.release]
debug = "line-tables-only"
panic = "unwind"       # tern relies on catch_unwind (chapter 9)
```

`cargo build --profile <name>` selects a custom profile, which inherits from another with `inherits = "release"`.

## Dependencies

- **Version requirements**: `serde = "1.0.229"` means "at least 1.0.229, below 2.0.0" (caret semantics). `Cargo.lock` records the exact versions chosen; commit it for binaries and workspaces, so builds are reproducible.
- **Keep the tree small and matched.** `cargo tree -d` lists crates compiled in more than one version. A duplicate is usually harmless, but for ecosystems whose crates must agree (the `opentelemetry` family in chapter 20, where `tracing-opentelemetry` 0.34 pairs with `opentelemetry` 0.33) two versions mean types that look the same and don't match, and a confusing trait error. `cargo tree -i <crate>` shows who pulls a crate in.
- **Audit**: `cargo audit` (from the RustSec advisory database) reports dependencies with known vulnerabilities; `cargo deny` adds licence and source policies. Both belong in CI for anything that runs on someone else's code, which `tern` does.
- **MSRV**: `rust-version = "1.90"` in `[package]` declares the oldest compiler the crate supports, and the dependency resolver (resolver 3) prefers dependency versions compatible with it.

## Offline builds and vendoring

Chapter 15's sandbox has no network, so `cargo test` inside it can't download anything. The solution is to make every dependency's source available locally before the run:

```console
$ cargo vendor vendor/ > .cargo/config.toml.vendor   # copies all sources, prints the config to use them
$ cat .cargo/config.toml.vendor
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
```

With that configuration in `.cargo/config.toml` (or passed via `--config`), and `--offline` on the command line, Cargo builds entirely from `vendor/`. Chapter 15 vendors on the host, where the network is, before the sandbox starts, so nothing needs fetching inside it; prebuilding an image with `CARGO_HOME` already populated, keyed by a hash of `Cargo.lock`, is the faster variant for large dependency trees. Two related details: build output in `target/` can be shared across runs through a cache directory to avoid recompiling the world (chapter 15's section 10), and running `cargo test` creates a `Cargo.lock` if there isn't one, which then appears in the agent's diff unless the harness accounts for it (chapter 13).

A vendored dependency is code that runs during the build (`build.rs` scripts and procedural macros) as well as in tests. That's why chapter 15 runs builds inside the sandbox, and why chapter 21 treats a new `build.rs` as tampering.

## Tools worth running

| Command | Does | When |
|---|---|---|
| `cargo fmt --check` | formatting, the one style everyone uses | every change (CI) |
| `cargo clippy --all-targets -- -D warnings` | hundreds of lints for bugs and unidiomatic code | every change (CI) |
| `cargo test` | unit, integration and doc tests | every change (CI) |
| `cargo doc --no-deps --open` | API documentation from doc comments | while designing an API |
| `cargo tree -d`, `-i`, `-e features` | the dependency graph | when a build is bigger or stranger than expected |
| `cargo audit` / `cargo deny check` | known vulnerabilities, licences, sources | CI, and before releases |
| `cargo expand` | shows code after macro expansion | when a derive or macro surprises you (`rmcp`'s `#[tool_router]`, serde's derives) |
| `cargo +nightly miri test` | detects undefined behaviour in `unsafe` code | if you write `unsafe` |

Clippy deserves its CI slot. It catches real bugs that compile (holding a lock guard across an await, `.unwrap()` on a fallible conversion in library code with `clippy::unwrap_used` enabled, needless clones, a `match` that should be `if let`) and teaches idioms as it goes. Configure it per crate with `#![warn(clippy::pedantic)]` and `#![allow(...)]` for the lints you disagree with, rather than ignoring its output.

`rust-analyzer` in your editor gives you most of this as you type: inferred types inline, errors before you build, "expand macro", and "go to definition" into dependencies, which is the fastest way to learn a crate's real API (the book checked `rmcp` and `opentelemetry` by reading their sources this way, rather than trusting memory).

## Takeaways

- Put code in a library with a thin binary; it's what makes tests, examples and extra binaries possible.
- Split a growing project into a workspace along dependency lines, with versions and features declared once.
- Features are additive and unified across the build; never use one to weaken a guarantee.
- Keep the dependency tree small, matched (`cargo tree -d`) and audited.
- Vendor dependencies and build `--offline` when the build runs without a network, as in chapter 15's sandbox.
- Run `fmt`, `clippy` and `test` on every change.
