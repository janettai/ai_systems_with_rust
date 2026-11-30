use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};

/// attempt number -> seconds to wait before the next attempt
type Policy = fn(u32, &mut StdRng) -> f64;

fn immediate(_attempt: u32, _rng: &mut StdRng) -> f64 {
    0.1
}

fn exponential(attempt: u32, _rng: &mut StdRng) -> f64 {
    (0.5 * 2f64.powi(attempt as i32)).min(30.0)
}

fn full_jitter(attempt: u32, rng: &mut StdRng) -> f64 {
    let ceiling = exponential(attempt, rng);
    rng.random_range(0.0..=ceiling)
}

/// Times in microseconds, so events order exactly in a heap of integers.
fn simulate(policy: Policy, clients: u32, capacity: u32, max_attempts: u32, seed: u64) -> (u32, u32, f64) {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut events: BinaryHeap<Reverse<(u64, u32)>> = (0..clients)
        .map(|_| Reverse((rng.random_range(0..1_000_000), 0))) // all arrive in the first second
        .collect();
    let mut used: HashMap<u64, u32> = HashMap::new(); // accepted requests in each second
    let (mut attempts, mut done, mut last) = (0, 0, 0);
    while let Some(Reverse((t, n))) = events.pop() {
        attempts += 1;
        let second = used.entry(t / 1_000_000).or_default();
        if *second < capacity {
            *second += 1;
            done += 1;
            last = t;
        } else if n + 1 < max_attempts {
            let wait = (policy(n, &mut rng) * 1e6) as u64;
            events.push(Reverse((t + wait, n + 1)));
        }
    }
    (attempts, done, last as f64 / 1e6)
}

fn trace(policy: Policy, seed: u64) -> Vec<(u32, u32)> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut events: BinaryHeap<Reverse<(u64, u32)>> = (0..500u32).map(|_| Reverse((rng.random_range(0..1_000_000), 0))).collect();
    let mut sec: Vec<(u32, u32)> = vec![(0, 0); 70];
    while let Some(Reverse((t, n))) = events.pop() {
        let s = (t / 1_000_000) as usize;
        if sec[s].0 < 50 { sec[s].0 += 1; } else { sec[s].1 += 1; if n + 1 < 8 { let w = (policy(n, &mut rng) * 1e6) as u64; events.push(Reverse((t + w, n + 1))); } }
    }
    sec
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("pick") {
        for seed in 1..=100 { let e = simulate(exponential, 500, 50, 8, seed); let j = simulate(full_jitter, 500, 50, 8, seed);
            println!("{seed} {:.1} {:.1} {}", e.2, j.2, j.1); }
        return;
    }
    if let Some(seed) = std::env::args().nth(2) { let seed: u64 = seed.parse().unwrap();
        let t = if std::env::args().nth(1).as_deref() == Some("exp") { trace(exponential, seed) } else { trace(full_jitter, seed) };
        println!("{:?}", t); return; }
    let policies: [(&str, Policy); 3] = [
        ("retry after 0.1 s", immediate),
        ("exponential backoff", exponential),
        ("backoff + full jitter", full_jitter),
    ];
    for (name, policy) in policies {
        let (a, d, t) = simulate(policy, 500, 50, 8, 1);
        println!("{name:24} attempts {a:5}   succeeded {d:3}/500   last success at {t:5.1} s");
    }
    for (name, policy) in policies {
        let mut lasts = Vec::new(); let mut fails = 0; let mut att = Vec::new();
        for seed in 1..=100 {
            let (a, d, t) = simulate(policy, 500, 50, 8, seed);
            lasts.push(t); fails += 500 - d; att.push(a);
        }
        lasts.sort_by(f64::total_cmp); att.sort();
        println!("{name:24} 100 seeds: last success median {:.1} s (min {:.1}, max {:.1}); attempts median {}; clients failed in total {}",
            lasts[49], lasts[0], lasts[99], att[49], fails);
    }
}
