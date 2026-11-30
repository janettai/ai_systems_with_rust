// sandbox.rs uses the tool system, which uses the rest of the crate: include every module.
#![allow(dead_code)]
#[path = "../src/claude.rs"]
mod claude;
#[path = "../src/pricing.rs"]
mod pricing;
#[path = "../src/prompts.rs"]
mod prompts;
#[path = "../src/schema.rs"]
mod schema;
#[path = "../src/triage.rs"]
mod triage;
#[path = "../src/reliability.rs"]
mod reliability;
#[path = "../src/workflows.rs"]
mod workflows;
#[path = "../src/retrieval.rs"]
mod retrieval;
#[path = "../src/rag.rs"]
mod rag;
#[path = "../src/eval.rs"]
mod eval;
#[path = "../src/tools.rs"]
mod tools;
#[path = "../src/agent.rs"]
mod agent;
#[path = "../src/workspace.rs"]
mod workspace;
#[path = "../src/context.rs"]
mod context;
#[path = "../src/memory.rs"]
mod memory;
#[path = "../src/long.rs"]
mod long;
#[path = "../src/subagents.rs"]
mod subagents;
#[path = "../src/sandbox.rs"]
mod sandbox;
#[path = "../src/policy.rs"]
mod policy;
#[path = "../src/injection.rs"]
mod injection;
#[path = "../src/oversight.rs"]
mod oversight;
#[path = "../src/server.rs"]
mod server;
#[path = "../src/cost.rs"]
mod cost;
#[path = "../src/observe.rs"]
mod observe;
#[path = "../src/trials.rs"]
mod trials;
#[path = "../src/ship.rs"]
mod ship;
#[path = "../src/mcp_hand.rs"]
mod mcp_hand;
#[path = "../src/hosted.rs"]
mod hosted;
#[path = "../src/stream.rs"]
mod stream;
use sandbox::{DockerSandbox, Sandbox};
use std::time::Duration;

#[tokio::main]
async fn main() {
    let ws = std::path::PathBuf::from(std::env::var("HOME").unwrap()).join(".cache/tern-sandbox-probe");
    let _ = std::fs::remove_dir_all(&ws);
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n").unwrap();
    std::fs::write(ws.join("src/lib.rs"), "pub fn add(a: u32, b: u32) -> u32 { a + b }\n#[test]\nfn adds() { assert_eq!(add(2, 2), 4); }\n").unwrap();
    let t = std::time::Instant::now();
    let box_ = DockerSandbox::start(&ws, "rust:1.100-alpine").await.unwrap();
    println!("start: {:.2}s", t.elapsed().as_secs_f64());
    let probes: &[(&str, &[&str], u64)] = &[
        ("id -u", &["id", "-u"], 10),
        ("wget https://example.com", &["sh", "-c", "wget -q -T 3 -O- https://example.com 2>&1 | head -1"], 10),
        ("touch /usr/x", &["touch", "/usr/x"], 10),
        ("echo hi > /work/made.txt", &["sh", "-c", "echo hi > /work/made.txt && cat /work/made.txt"], 10),
        ("ls ~/.ssh", &["sh", "-c", "ls ~/.ssh"], 10),
        ("sleep 10 with a 3 s limit", &["sleep", "10"], 3),
        ("cargo test (no dependencies)", &["cargo", "test", "--quiet"], 120),
    ];
    for (label, argv, secs) in probes {
        let t = std::time::Instant::now();
        let r = box_.exec(argv, Duration::from_secs(*secs)).await.unwrap();
        let first = r.output.lines().filter(|l| !l.trim().is_empty()).last().unwrap_or("").to_string();
        println!("{label:32} exit {:4} timed_out={} {:.1}s  {}", r.exit_code, r.timed_out, t.elapsed().as_secs_f64(), first.chars().take(90).collect::<String>());
    }
    println!("made.txt on the host: {:?}", std::fs::read_to_string(ws.join("made.txt")).ok());
    let r = box_.exec(&["cargo", "test", "--quiet", "--offline"], Duration::from_secs(120)).await.unwrap();
    println!("cargo test --offline (no deps): exit {}", r.exit_code);
    // add a dependency: needs the network
    std::fs::write(ws.join("Cargo.toml"), "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\nitoa = \"1\"\n").unwrap();
    let r = box_.exec(&["cargo", "test", "--quiet"], Duration::from_secs(120)).await.unwrap();
    println!("cargo test with a dependency: exit {} {}", r.exit_code, r.output.lines().filter(|l| l.contains("error") || l.contains("failed")).take(2).collect::<Vec<_>>().join(" | "));
    let r = box_.exec(&["sh", "-c", "for i in $(seq 400); do sleep 5 & done; wait"], Duration::from_secs(30)).await.unwrap();
    println!("400 background processes: exit {} {}", r.exit_code, r.output.lines().last().unwrap_or(""));
    let r = box_.exec(&["true"], Duration::from_secs(10)).await.unwrap();
    println!("next command, immediately: exit {} {}", r.exit_code, r.output.lines().last().unwrap_or(""));
    tokio::time::sleep(Duration::from_secs(6)).await;
    let r = box_.exec(&["true"], Duration::from_secs(10)).await.unwrap();
    println!("next command, 6 s later: exit {}", r.exit_code);
    let name = box_.name().to_string();
    if std::env::args().nth(1).as_deref() == Some("drop") {
        drop(box_);
        tokio::time::sleep(Duration::from_secs(3)).await;
    } else {
        box_.close().await;
    }
    let ps = std::process::Command::new("docker").args(["ps", "-a", "--filter", &format!("name={name}"), "-q"]).output().unwrap();
    println!("container after close/drop: {}", if ps.stdout.is_empty() { "gone" } else { "still there" });
}
