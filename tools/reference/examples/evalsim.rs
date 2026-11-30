use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};

fn wilson(k: u32, n: u32, z: f64) -> (f64, f64) {
    if n == 0 { return (0.0, 1.0); }
    let (k, n) = (k as f64, n as f64);
    let p = k / n;
    let d = 1.0 + z * z / n;
    let centre = (p + z * z / (2.0 * n)) / d;
    let half = z * (p * (1.0 - p) / n + z * z / (4.0 * n * n)).sqrt() / d;
    (centre - half, centre + half)
}

fn main() {
    for (k, n) in [(8, 10), (6, 12), (40, 50), (47, 50), (160, 200), (800, 1000)] {
        let (lo, hi) = wilson(k, n, 1.96);
        println!("{k}/{n}: {:.0}% - {:.0}%", lo * 100.0, hi * 100.0);
    }
    let mut rng = StdRng::seed_from_u64(1);
    let trials = 10_000;
    for n in [20u32, 50, 200, 1000] {
        let mut big = 0;
        for _ in 0..trials {
            let a = (0..n).filter(|_| rng.random_bool(0.8)).count() as f64 / n as f64;
            let b = (0..n).filter(|_| rng.random_bool(0.8)).count() as f64 / n as f64;
            if (a - b).abs() >= 0.10 - 1e-9 { big += 1; }
        }
        println!("noise n={n}: {:.1}% of pairs differ by >= 10 points", 100.0 * big as f64 / trials as f64);
    }
    // power: cases differ in difficulty; every run is a fresh sample
    let mix = [(0.60, 0.95), (0.25, 0.75), (0.15, 0.29)]; // (share of cases, A's pass probability)
    let case_p = |rng: &mut StdRng| { let u: f64 = rng.random(); if u < 0.60 { 0.95 } else if u < 0.85 { 0.75 } else { 0.29 } };
    let _ = mix;
    let improve = |p: f64| p + 0.25 * (1.0 - p); // B removes a quarter of each case's failure chance
    let mut mean = 0.0; for _ in 0..100_000 { mean += case_p(&mut rng); } println!("mean A {:.3}, B {:.3}", mean / 1e5, improve(mean/1e5));
    for n in [100u32, 200, 400, 900] {
        let (mut unpaired, mut paired) = (0, 0);
        for _ in 0..trials {
            // unpaired: A and B each on their own sample of n cases
            let ka = (0..n).filter(|_| { let p = case_p(&mut rng); rng.random_bool(p) }).count() as f64;
            let kb = (0..n).filter(|_| { let p = improve(case_p(&mut rng)); rng.random_bool(p) }).count() as f64;
            let nn = n as f64;
            let pool = (ka + kb) / (2.0 * nn);
            let se = (pool * (1.0 - pool) * 2.0 / nn).sqrt();
            if se > 0.0 && (kb - ka) / nn / se > 1.96 { unpaired += 1; }
            // paired: A and B on the same n cases, independent runs
            let (mut fixed, mut broke) = (0.0f64, 0.0f64);
            for _ in 0..n {
                let p = case_p(&mut rng);
                let a = rng.random_bool(p);
                let b = rng.random_bool(improve(p));
                if b && !a { fixed += 1.0 } else if a && !b { broke += 1.0 }
            }
            let d = fixed + broke;
            if d > 0.0 && fixed > broke && ((fixed - broke).abs() - 1.0).powi(2) / d > 3.84 { paired += 1; }
        }
        println!("power n={n}: unpaired {:.0}%  paired {:.0}%", 100.0 * unpaired as f64 / trials as f64, 100.0 * paired as f64 / trials as f64);
    }

    // stable cases: each case always passes or always fails; B flips a quarter of A's failures
    for n in [100u32, 200, 400, 900] {
        let (mut unpaired, mut paired) = (0, 0);
        for _ in 0..trials {
            let nn = n as f64;
            let ka = (0..n).filter(|_| rng.random_bool(0.8)).count() as f64;
            let kb = (0..n).filter(|_| rng.random_bool(0.85)).count() as f64;
            let pool = (ka + kb) / (2.0 * nn);
            let se = (pool * (1.0 - pool) * 2.0 / nn).sqrt();
            if se > 0.0 && (kb - ka) / nn / se > 1.96 { unpaired += 1; }
            let fixed = (0..n).filter(|_| !rng.random_bool(0.8) && rng.random_bool(0.25)).count() as f64;
            if fixed > 0.0 && (fixed - 1.0).powi(2) / fixed > 3.84 { paired += 1; }
        }
        println!("stable n={n}: unpaired {:.0}%  paired {:.0}%", 100.0 * unpaired as f64 / trials as f64, 100.0 * paired as f64 / trials as f64);
    }
}
