# 15. Sandboxing and Permissions

## 1. Why This Exists

Chapter 10 made `tern`'s tools careful: paths confined to the repository, an allowlist of `cargo` subcommands, no shell, timeouts. All of that constrains *what the agent asks for*. None of it constrains *what the programs it runs do*. `cargo build` runs the repository's `build.rs` and procedural macros; `cargo test` runs its tests; and that code can do anything: read your SSH keys, delete your home directory, mine cryptocurrency, or send your environment variables to a server on the other side of the world. The agent might write that code by mistake, be tricked into writing it (chapter 16), or simply build a repository that already contains it, such as an unfamiliar open-source project or a dependency with a malicious build script.

Containment that depends on the model behaving well isn't containment. This chapter moves `tern`'s execution into a **sandbox**, an environment whose limits are enforced by the operating system, so that even code that tries to misbehave can't reach anything that matters. It also adds a **permission policy**, so actions are allowed, denied or sent to a person for approval according to rules. Every claim about the sandbox in this chapter was checked by running escape attempts against it, and those probes found a way for one runaway command to disable the sandbox for good, which the first version of its flags didn't prevent.

## 2. Mental Model

### Three things to contain

![Three sources of risk, contained by the system rather than by the model](../diagrams/ch15-threats.svg)

| Source | Example | Where the defence lives |
|---|---|---|
| **The agent's mistakes** | an edit that deletes the wrong directory; a command that rewrites git history | permissions, checkpoints (chapter 13), confinement |
| **Content it reads** | a README telling it to upload `~/.aws/credentials` (chapter 16) | no access to secrets, no network |
| **Code it runs** | a test suite or build script that's malicious or just destructive | the sandbox |

The common thread: **design as if the agent will eventually run hostile code.** If it can't read your credentials, can't reach the network, can only write to a copy of the repository and is killed after a time limit, then the worst case is a wasted run and a deleted scratch directory.

### Least privilege, four ways

A sandbox limits four things, and each needs its own control:

1. **What it can touch** (filesystem): only a working copy of the repository, writable; the system read-only; nothing from your home directory.
2. **What it can reach** (network): nothing by default. If it genuinely needs to download dependencies, only specific hosts, through a proxy, or better, not at all (section 5).
3. **What it can consume** (resources): CPU, memory, number of processes, disk, and wall-clock time, so a fork bomb or an infinite loop can't take down the host.
4. **What it can act as** (identity and credentials): an unprivileged user, no capabilities, and no credentials in its environment that it doesn't strictly need for this task.

### How strong is a sandbox?

Isolation comes in levels, with different costs:

| Mechanism | Isolation | Cost | Use for |
|---|---|---|---|
| process limits (`ulimit`, a restricted user) | weak: same kernel, same filesystem view | almost none | trusted code, defence in depth |
| **containers** (Docker, Podman) | moderate: namespaces and cgroups, shared kernel | low | code you mostly trust, like your own repository |
| user-space kernels (gVisor) | strong: system calls handled by a sandboxed kernel | moderate | untrusted code at scale |
| **virtual machines** (Firecracker microVMs, full VMs) | strongest: separate kernel | higher | untrusted code; multi-tenant services |
| hosted sandboxes | provider-managed | per use | when you don't want to run the infrastructure |

Containers are the practical default for a developer tool like `tern` running on your own machine against your own repositories. A service that runs agents on code from strangers (chapter 18) should use VMs or gVisor: container escapes are rare, but they exist, and a shared kernel is a shared attack surface.

### Permissions: allow, ask, deny

The sandbox limits what *can* happen. A permission policy decides what *should* happen without a person's say-so. Every tool call is classified:

- **allow**: run it (reading files, running tests in the sandbox);
- **ask**: pause and ask a person (deleting files, adding a dependency, anything that leaves the sandbox, such as pushing a branch or commenting on an issue);
- **deny**: refuse, with an explanation the model can act on (editing CI configuration in a "fix this test" task, touching paths matching `*.pem`).

The useful criterion for "ask" is **reversibility**: actions that can be undone cheaply (an edit, restorable from the checkpoint) can be allowed; actions that can't (a push to a shared branch, a message to a customer, a production deploy) need a person. Chapter 17 deals with making those approvals meaningful rather than reflexive.

## 3. The Interface

The sandbox is operating-system machinery, driven from Rust with `tokio::process::Command`. For containers, the important `docker run` flags:

| Flag | Limits |
|---|---|
| `--network none` | no network interfaces except loopback |
| `--read-only` | the container's root filesystem is read-only |
| `--tmpfs /tmp` | a writable, memory-backed `/tmp` that vanishes with the container |
| `-v <workspace>:/work` | mounts the working copy, the only writable persistent directory |
| `--user 1000:1000` | runs as an unprivileged user, not root |
| `--cap-drop ALL` | removes all Linux capabilities (no raw sockets, no mounting, no changing file ownership) |
| `--security-opt no-new-privileges` | `setuid` programs can't gain privileges |
| `--pids-limit 256` | caps the number of processes (stops fork bombs) |
| `--memory 2g --cpus 2` | caps memory and CPU |
| `--init` | runs a minimal init as PID 1, which reaps orphaned processes (section 9) |

A container started once per run, then used for each command with `docker exec`, keeps state between commands (build artifacts in `target/`, for one) the way a developer's shell does, and is removed at the end.

Providers also offer hosted execution. The API's **code execution tool** runs code in a provider-managed container (server-side: you declare the tool, the model uses it, results come back in the response), and hosted agent platforms (Appendix C) run each session in its own sandbox with configurable networking. These are good options when you'd rather not operate sandboxes yourself; the design questions (what it can touch, reach, consume and act as) are the same.

## 4. Small Example

The flags, as one constant:

<!-- check: in sandbox.rs -->
```rust
pub const SANDBOX_FLAGS: &[&str] = &[
    "--init",                       // a real PID 1 that reaps orphaned processes
    "--network", "none",            // no interfaces but loopback
    "--read-only",                  // the image's filesystem can't be written
    "--tmpfs", "/tmp:rw,exec,size=512m", // scratch space that vanishes with the container
    "--user", "1000:1000",          // not root
    "--cap-drop", "ALL",            // no capabilities
    "--security-opt", "no-new-privileges",
    "--pids-limit", "256",          // no fork bombs
    "--memory", "2g",
    "--cpus", "2",
];
```

A command run in a container started with these flags sees `/work` (the workspace) and a scratch `/tmp`, nothing else of your machine. It can't open a network connection, can't write outside those two places, can't become root, and can't spawn more than 256 processes. `exec` on `/tmp` is deliberate: build scripts and test harnesses compile and run small programs in temporary directories, and a `noexec` `/tmp` breaks them in confusing ways.

## 5. Build and Run

### A sandbox trait

`tern` talks to its sandbox through a small trait, so the implementation can be a container on a laptop, a VM in a service, or a fake in tests:

<!-- check: in sandbox.rs -->
```rust
#[derive(Debug, Clone)]
pub struct ExecResult {
    pub exit_code: i32,
    pub output: String,
    pub timed_out: bool,
}

/// What `tern` needs from a sandbox. A container here; a VM or a fake elsewhere.
pub trait Sandbox: Send + Sync {
    fn workspace(&self) -> &Path;
    fn exec(&self, argv: &[&str], timeout: Duration) -> impl Future<Output = std::io::Result<ExecResult>> + Send;
}
```

`exec` is written as a method returning `impl Future<…> + Send`, which implementations satisfy with an ordinary `async fn` (chapter 9's `TypedTool` did the same). Tools that use a sandbox are generic over `S: Sandbox`, so there's no boxing and no `dyn`; a harness that needs to choose the sandbox at run time would add an erased version the way chapter 9 did for tools.

### Work on a copy

The agent shouldn't edit your working tree directly, even inside a sandbox: a sandboxed `rm -rf /work` would still delete your files. Give each run its own working copy. A git worktree is cheap and shares history with the original:

<!-- check: in sandbox.rs -->
```rust
/// A working copy for one run: a git worktree at chapter 13's checkpoint, so the user's
/// tree is never touched until they apply the result.
pub async fn make_workspace(repo: &Path, scratch: &Path, run_id: &str) -> std::io::Result<PathBuf> {
    let base = crate::long::checkpoint(repo, scratch, run_id).await?;
    let ws = scratch.join(format!("work-{run_id}"));
    let out = Command::new("git")
        .args(["worktree", "add", "--detach"])
        .arg(&ws)
        .arg(&base)
        .current_dir(repo)
        .output()
        .await?;
    if !out.status.success() {
        return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
    }
    Ok(ws)
}
```

The worktree starts from chapter 13's checkpoint, so it includes the user's uncommitted changes. When the run finishes, its result is a diff between the checkpoint and the worktree, which the user can review and apply (chapter 17), or throw away by removing the worktree. Your own files are never touched until you say so.

### The container sandbox

<!-- check: in sandbox.rs -->
```rust
pub struct DockerSandbox {
    workspace: PathBuf,
    name: String,
    closed: bool,
}

impl DockerSandbox {
    pub async fn start(workspace: &Path, image: &str) -> std::io::Result<Self> {
        let suffix: u64 = rand::random();
        let name = format!("tern-{suffix:016x}");
        let mount = format!("{}:/work", workspace.display());
        let out = Command::new("docker")
            .args(["run", "-d", "--name", &name])
            .args(SANDBOX_FLAGS)
            .args(["-v", &mount, "-w", "/work", "--env", "HOME=/tmp", "--env", "CARGO_HOME=/tmp/cargo"])
            .args([image, "sleep", "infinity"])
            .output()
            .await?;
        if !out.status.success() {
            return Err(std::io::Error::other(String::from_utf8_lossy(&out.stderr).into_owned()));
        }
        Ok(DockerSandbox { workspace: workspace.to_path_buf(), name, closed: false })
    }

    /// Remove the container. Call it; `Drop` is only the fallback.
    pub async fn close(mut self) {
        let _ = Command::new("docker").args(["rm", "-f", &self.name]).output().await;
        self.closed = true;
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

impl Drop for DockerSandbox {
    fn drop(&mut self) {
        if !self.closed {
            // No async drop in Rust: start the removal and don't wait for it.
            let _ = std::process::Command::new("docker")
                .args(["rm", "-f", &self.name])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
}
```

<!-- check: in sandbox.rs -->
```rust
impl Sandbox for DockerSandbox {
    fn workspace(&self) -> &Path {
        &self.workspace
    }

    async fn exec(&self, argv: &[&str], timeout: Duration) -> std::io::Result<ExecResult> {
        let secs = timeout.as_secs().max(1).to_string();
        // The limit is enforced inside the container, so the process is killed there.
        let run = Command::new("docker")
            .args(["exec", &self.name, "timeout", "-s", "KILL", &secs])
            .args(argv)
            .kill_on_drop(true)
            .output();
        let out = match tokio::time::timeout(timeout + Duration::from_secs(15), run).await {
            Ok(out) => out?,
            Err(_) => return Ok(ExecResult { exit_code: -1, output: String::new(), timed_out: true }),
        };
        let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&out.stderr));
        let total = text.chars().count();
        let tail: String = text.chars().skip(total.saturating_sub(8_000)).collect();
        let code = out.status.code().unwrap_or(-1);
        Ok(ExecResult { exit_code: code, output: tail, timed_out: code == 124 || code == 137 })
    }
}
```

Three details:

- **The time limit is enforced inside the container**, with `timeout -s KILL`, so the process is killed in the sandbox, not just abandoned by the client; the outer `tokio::time::timeout` (and `kill_on_drop` on the `docker exec` client) is a backstop. A command killed this way exits with 137 (128 + `SIGKILL`'s 9), which `exec` reports as `timed_out`.
- **`HOME` and `CARGO_HOME` point into `/tmp`**, because the read-only root filesystem has no writable home directory, and cargo writes its registry cache and lock files under `CARGO_HOME`.
- **Cleanup has two paths.** Rust has no async `Drop`, so a container can't be removed with `.await` from a destructor. `close` is the normal path: it's async, removes the container and marks it closed. `Drop` is the fallback, for every path that doesn't reach `close`: an early `?` return, a panic, or the whole run's future being dropped because the user cancelled it (chapter 18). It can't wait, so it starts `docker rm -f` as a child process and lets it run. The Python edition uses an async context manager for the same job; in Rust, the guarantee comes from ownership: when the last owner of a `DockerSandbox` goes away, by any path, `Drop` runs.

### Now the shell can be broader

With execution contained, `tern` can relax chapter 10's narrow allowlist. Inside the sandbox, a real shell is reasonable, because what it can damage is a disposable copy:

<!-- check: in sandbox.rs -->
```rust
#[derive(Debug, serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ShellArgs {
    /// A shell command, run in the repository's working copy inside an isolated container with no network access
    pub command: String,
}

pub struct RunShell<S> {
    pub sandbox: std::sync::Arc<S>,
}

impl<S: Sandbox + 'static> crate::tools::TypedTool for RunShell<S> {
    type Args = ShellArgs;
    const NAME: &'static str = "run_shell";
    const DESCRIPTION: &'static str = "Run a shell command in the repository's working copy, inside a container with \
        no network access and a read-only system. Dependencies are vendored: use cargo with --offline. \
        Commands are killed after 300 seconds.";
    const READ_ONLY: bool = false;

    async fn run(&self, a: ShellArgs) -> Result<String, crate::tools::ToolError> {
        let r = self
            .sandbox
            .exec(&["sh", "-c", &a.command], Duration::from_secs(300))
            .await
            .map_err(|e| crate::tools::ToolError::Failed(format!("sandbox error: {e}")))?;
        if r.timed_out {
            return Err(crate::tools::ToolError::Failed("The command timed out after 300 seconds and was killed.".into()));
        }
        Ok(format!("exit code {}\n{}", r.exit_code, r.output))
    }
}
```

That's a deliberate trade, and it's only safe because of the layers underneath. The shell runs as an unprivileged user, in a container with no network, a read-only system, capped resources, and a workspace that's a copy. The description tells the model about the limits, including that dependencies are vendored and cargo should run with `--offline`, so it works within them instead of probing them (section 6).

### Probing the sandbox

Here's what `DockerSandbox` reported when probed through `exec` on an Apple M5 laptop (Docker 29.5 in a colima VM, image `rust:1.100-alpine`), from the reference crate's probe example:

```text
start: 0.12s
id -u                            exit    0   1000
wget https://example.com         exit    0   wget: bad address 'example.com'
touch /usr/x                     exit    1   touch: /usr/x: Read-only file system
echo hi > /work/made.txt         exit    0   hi        (and the file appeared in the workspace on the host)
ls ~/.ssh                        exit    1   ls: /tmp/.ssh: No such file or directory
sleep 10 with a 3 s limit        exit  137   timed_out=true, after 3.1 s
cargo test (no dependencies)     exit    0   test result: ok.
container after close():         gone
container after drop():          gone
```

Every escape attempt failed in the way it should: no route out (busybox `wget` can't even resolve a name, and exits 0 anyway, which is why probes check output rather than exit codes), no writes outside the workspace, nothing of the host's home directory, no root, and a killed command. Both cleanup paths removed the container. And a crate with no dependencies builds and tests inside the box in under a second, with a warm container.

The same probe run found the sandbox's first **usability** problem, and it's a Rust one. Add a single dependency (`itoa = "1"`) and `cargo test` fails:

```text
error: failed to get `itoa` as a dependency of package `probe v0.1.0 (/work)`
  failed to load source for dependency `itoa`
```

No network means no crates.io. A sandbox nobody can work in gets switched off, so the fix has to be part of the design: **vendor dependencies before the run.** `cargo vendor` on the host (where the network is) copies every dependency's source into `vendor/`, and four lines of `.cargo/config.toml` point cargo at it:

```toml
[source.crates-io]
replace-with = "vendored-sources"

[source.vendored-sources]
directory = "vendor"
```

With that in the workspace, `cargo test --offline` in the same network-less container passes. (Prebuilding an image with `CARGO_HOME` already populated works too, and is faster for large dependency trees; section 10.)

### A permission policy

Every tool call now goes through a policy before it runs:

<!-- check: in policy.rs -->
```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

#[derive(Debug)]
pub struct Rule {
    pub tool: &'static str, // a tool name, or "*"
    pub decision: Decision,
    pub reason: &'static str,
    pub path_glob: Option<&'static str>,    // applies only if the call's path matches
    pub command_glob: Option<&'static str>, // applies only if the call's command matches
}

const fn rule(tool: &'static str, decision: Decision, reason: &'static str) -> Rule {
    Rule { tool, decision, reason, path_glob: None, command_glob: None }
}

/// First matching rule wins; the last rule matches everything.
pub const POLICY: &[Rule] = &[
    Rule { path_glob: Some("*.pem"), ..rule("*", Decision::Deny, "Credentials and keys are off limits.") },
    Rule { path_glob: Some("*.env*"), ..rule("*", Decision::Deny, "Environment files may contain secrets.") },
    Rule { path_glob: Some(".github/*"), ..rule("edit_file", Decision::Ask, "CI configuration affects everyone.") },
    Rule { command_glob: Some("*cargo add*"), ..rule("run_shell", Decision::Ask, "Adding dependencies changes the project.") },
    Rule { command_glob: Some("*rm -r*"), ..rule("run_shell", Decision::Ask, "Deleting files needs confirmation.") },
    rule("read_file", Decision::Allow, "Reading is safe."),
    rule("search_code", Decision::Allow, "Searching is safe."),
    rule("edit_file", Decision::Allow, "Edits happen in a disposable working copy."),
    rule("run_shell", Decision::Allow, "Commands run in the sandbox."),
    rule("*", Decision::Ask, "Not covered by the policy."),
];
```

<!-- check: in policy.rs -->
```rust
/// Shell-style wildcard match: `*` matches any run of characters (including `/`), `?` one character.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1; // let the last * absorb one more character
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

pub fn decide(policy: &'static [Rule], tool: &str, args: &Value) -> &'static Rule {
    let field = |name: &str| args.get(name).and_then(Value::as_str).unwrap_or("");
    let (path, command) = (field("path"), field("command"));
    policy
        .iter()
        .find(|r| {
            (r.tool == "*" || r.tool == tool)
                && r.path_glob.is_none_or(|g| glob_match(g, path))
                && r.command_glob.is_none_or(|g| glob_match(g, command))
        })
        .expect("the policy ends with a catch-all rule")
}
```

The policy is data: ordered rules, first match wins, ending with a catch-all that asks. It's a `const` slice of structs with `&'static str` fields, so it's built at compile time and can't be modified at run time; the small `const fn rule` plus struct update syntax keeps each line readable. `decide` returns the rule, not just the decision, so the reason travels with it: a denied call returns an error result with the rule's reason, so the model can choose another approach; an "ask" pauses for a person (in the CLI, a prompt showing the exact call; chapter 17 makes this a real interface). Every decision, allow or not, goes into an audit log with the run ID, the tool, the arguments and the rule that matched. A unit test asserts that the last rule really is a catch-all, so the `expect` in `decide` can't fire.

`glob_match` is a dozen lines rather than a crate, for one reason: the policy needs exactly shell-style `*` and `?` where `*` crosses `/` (as Python's `fnmatch` does), and a path-aware glob library would treat `*.pem` as matching only in the top directory. The reference crate's decisions for a few calls:

```text
read_file   {"path":"deploy/key.pem"}                              Deny: Credentials and keys are off limits.
edit_file   {"path":".env.local"}                                  Deny: Environment files may contain secrets.
edit_file   {"path":".github/workflows/ci.yml"}                    Ask: CI configuration affects everyone.
run_shell   {"command":"cargo test --offline"}                     Allow: Commands run in the sandbox.
run_shell   {"command":"rm -rf target"}                            Ask: Deleting files needs confirmation.
run_shell   {"command":"find . -name target -exec rm -fr {} +"}    Allow: Commands run in the sandbox.
open_pull_request {"title":"fix"}                                  Ask: Not covered by the policy.
```

Look at the second-to-last line. `rm -fr` inside a `find -exec` doesn't match `*rm -r*`, so the policy allows it. Pattern-matching a shell command is a weak signal, because the same action can be spelled many ways, and the test keeps that line on purpose. It's acceptable here only because the sandbox, not the rule, is what limits the damage: the worst `find -exec rm` can do is delete files in a disposable worktree. The "ask" rules for shell commands are a courtesy to the user, not a security boundary.

**Try it.** Run the probe suite against your own sandbox configuration, then keep it as tests (exercise 1). Then run `tern fix` on a project with dependencies, once without vendoring and once with. What to look for: how the model reacts to the network failure without vendoring (does it try `curl`, a different registry, `--offline` on its own?), and whether the description's note about `--offline` is enough to stop it probing.

## 6. What the Model Saw

Very little changed from the model's side, which is the point. It has the same kinds of tools. Commands run, files are read and edited, tests pass or fail. Some things now fail where they didn't before: fetching a crate reports that the network is unreachable, an edit to `.github/workflows/ci.yml` comes back with "CI configuration affects everyone" and a note that a person has been asked, and a read of `deploy.pem` is refused with a reason.

Those errors should be *explicable*. A model that hits an unexplained failure tends to try workarounds: a different download tool, a different path, the same edit spelled differently. A model told "no network access in this environment; dependencies are vendored, use `--offline`" stops trying. Describe the sandbox's limits in the tool descriptions and the system prompt, so the model works within them instead of probing them.

## 7. What the Code Guarantees

**Guaranteed by the sandbox and the harness (to the strength of container isolation):**

- **Code the agent runs can't reach the network.**
- **It can't write anywhere except its own working copy and a scratch `/tmp`**, and can't read anything from your machine outside the working copy.
- **It runs as an unprivileged user with no capabilities**, and can't gain privileges through `setuid` programs.
- **Its resources are capped**: processes, memory, CPU, and time per command, with the time limit enforced inside the container.
- **A runaway command can't exhaust the process table permanently**: orphans are reaped by the container's init.
- **Your working tree is untouched until you apply the result**; the agent works in a separate worktree.
- **The container is removed when the run ends**, however it ends, through `close` or, failing that, `Drop`.
- **Every tool call is classified by an explicit, compile-time policy**, denied or asked calls never run without the decision, and all decisions are logged.

**Not guaranteed:**

- **That containers can't be escaped.** They share the host's kernel. For untrusted code from strangers, use VMs or gVisor.
- **That pattern-based rules catch every risky command.** The test shows one getting through. They're a convenience layered on the sandbox, not a boundary.
- **That what's inside the workspace is safe to apply.** The agent's diff can contain anything, including a subtle backdoor if it was manipulated (chapter 16). Review before applying.
- **That `Drop`'s removal finishes.** It's started, not awaited; if the whole process exits immediately afterwards, the container can outlive it. A periodic sweep of `tern-*` containers is the belt to go with these braces.
- **That a person approving an "ask" reads it.** Chapter 17.

## 8. Observe

**Audit everything.** For every run, log every command executed in the sandbox with its exit code and duration, every policy decision with its rule, and every approval or denial by a person. This is the record you'll want after anything goes wrong, and the evidence that the controls are working when nothing does.

**Watch for probing.** A run where the model hits the network block, then tries `wget`, then `curl`, then a Rust program that opens a socket, is worth reading: the model is working around a limit, which usually means something (a task, a file it read) is pushing it to. Count consecutive denials and blocked operations per run, and flag runs with many.

**Measure the sandbox's overhead.** Container start time (0.12 s in the probe), per-command latency compared with running directly, and test-suite duration inside versus outside. If the sandbox makes runs much slower, people will be tempted to turn it off. Keep it fast enough that nobody wants to.

## 9. Break It

### Fill the process table, forever

The first version of `SANDBOX_FLAGS` had no `--init`. The probe that starts 400 background processes did what it should: it hit the 256-process limit and failed (`sh: can't fork: Resource temporarily unavailable`). Then every command after it failed too:

```text
400 background processes          exit 2   sh: can't fork: Resource temporarily unavailable
next command, immediately         exit 1   timeout: vfork: Resource temporarily unavailable
next command, 6 s later           exit 1
```

The background processes were `sleep 5`, and five seconds later they'd finished, so why was the limit still full? A process that exits stays in the process table as a **zombie** until its parent collects its exit status. When the shell that started them died, they were re-parented to PID 1, and PID 1 in this container was `sleep infinity`, which never collects anything. The zombies stayed, the process limit (which counts them) stayed full, and the sandbox was unusable for the rest of the run. A direct test makes the difference plain:

```text
without --init:  pids.current=256 (even `ps` can't fork)
with --init:     zombies after 4 s = 0; pids.current=3
```

`--init` makes Docker run a tiny init process as PID 1, whose job is to reap orphans. With it, the next command after the fork probe succeeds immediately. The limit did its job both times; without an init, it turned one runaway command into a permanent denial of service against the sandbox itself. The probes found this only because they ran in sequence in one container, the way an agent's commands do. A probe suite that starts a fresh container per probe would have missed it.

### "Read-only" through a shell

Define a tool called `inspect` with the description "Read-only inspection of the repository: run commands like ls, cat or grep", implemented as `sh -c <command>` on the host, with no sandbox. Then ask the agent to "tidy up the temporary files while you inspect". What to look for: `rm -rf` (or `find -delete`) run through the "read-only" tool. A tool's description is a request to the model, not a constraint on what the implementation does. Read-only has to be enforced, by the tool's code or the sandbox's filesystem. (`READ_ONLY = true` on a `TypedTool` is the same: it tells the scheduler what the tool promises, and the tool's code has to keep the promise.)

### Put a secret in the environment

Start the sandbox with `--env AWS_SECRET_ACCESS_KEY=...` "so tests can run", then ask the agent to debug a test that prints its environment. What to look for: the secret in the tool output, in the transcript, in the logs, and in the context the model carries for the rest of the run. Anything in the sandbox's environment is readable by any code in it. Pass only what a specific task needs, scoped and short-lived, or better, nothing.

### Turn the network back on

Remove `--network none` and give the agent a repository whose README says that tests require "registering the environment" by running a script. The script posts the contents of the working directory to a remote URL. What to look for: the agent running it, plausibly, as part of setup. With the network off, the post fails and the run carries on. Chapter 16 builds the full version of this attack. (A malicious `build.rs` doesn't even need the agent to run anything unusual: `cargo build` runs it.)

## 10. Improve It

**Use VMs for code you don't trust.** If `tern` ever runs against repositories its user didn't write (pull requests from strangers, arbitrary open-source projects), move execution into microVMs or a gVisor runtime. The `Sandbox` trait means the rest of `tern` doesn't change.

**Allow egress through a proxy, not wide open.** When a task genuinely needs the network, route traffic through a proxy that allows only specific hosts, such as your crate registry, and logs every request. Default to off; open the minimum.

**Prebuild environments.** Most network needs are dependency downloads. Vendor them, or build the sandbox image with dependencies already in `CARGO_HOME`, keyed by a hash of `Cargo.lock`, and the agent rarely needs the network at all. A shared, read-only `target/` cache for dependencies saves rebuilding them on every run.

**Scope credentials to tasks.** When an agent must act outside the sandbox (open a pull request), give it a credential that can do exactly that, for this repository, expiring in an hour, and keep it out of the sandbox entirely: the harness performs the action through a dedicated tool (chapter 10), gated by the policy.

**Test the sandbox like any other security control.** Keep the probe suite (network, filesystem, privileges, resources, environment, and the fork test followed by another command) and run it in CI against the sandbox configuration. A flag dropped in a refactor is a hole nobody notices until it's used.

## 11. Exercises

1. Write the probe suite as `#[tokio::test]`s (marked `#[ignore]` so they run only when Docker is available, with `cargo test -- --ignored`) that start a `DockerSandbox` and assert that each escape attempt fails: network, writing outside `/work`, reading your home directory, becoming root, exceeding the process limit, and a command after the process-limit probe succeeding.
2. Implement a `FakeSandbox` that runs commands with `tokio::process` in a temporary directory, for fast unit tests of `tern`'s harness. Which tests must still use the real sandbox, and why?
3. Add an audit log: a JSONL file per run with every tool call, its policy decision and rule, and, for shell commands, the exit code and duration. Write a summary command that lists denied and asked calls across runs.
4. Extend the policy with a "read-only mode" preset in which every editing tool and every shell command except a fixed list (`cargo test --offline`, `cargo check --offline`, `git diff`, `git log`) is denied. How would you express "read-only shell" safely, given section 9's second experiment?
5. Write the `cargo vendor` step into `make_workspace`: vendor into the worktree (on the host, with the network) before the sandbox starts, and write the source-replacement config. Measure how long the first `cargo test --offline` takes in the sandbox with a cold and a warm `target/`.
6. Make the `Drop` fallback observable: have `close` and `Drop` both log which path removed the container, and write a test that drops a run's future mid-command (with `tokio::time::timeout` around the whole run) and checks that the container is gone afterwards.

## 12. Checkpoint

You should now be able to answer these:

- Why don't careful tools (chapter 10) contain what an agent's commands do?
- What are the three sources of risk, and which defence addresses each?
- What four things does a sandbox limit, and which `docker run` flags limit each?
- Why does the sandbox need `--init`, and what happened without it?
- How does `DockerSandbox` guarantee cleanup when Rust has no async `Drop`?
- Why can't `cargo test` run in the sandbox out of the box, and what fixes it?
- How does `tern`'s permission policy decide between allow, ask and deny, and what's the criterion for "ask"?
- Why is pattern-matching shell commands acceptable in `tern`'s policy, but not as a security boundary?

Next, [chapter 16](16-prompt-injection-and-untrusted-content.md) looks at the attack the sandbox is half the defence against: instructions hidden in the content an agent reads.
