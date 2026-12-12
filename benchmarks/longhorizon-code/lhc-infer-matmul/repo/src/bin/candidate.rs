//! Candidate driver. Yours, but keep the CLI and the output format.
use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let n: usize = args[1].parse().expect("n");
    let seed: u64 = args[2].parse().expect("seed");
    let reps: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(3);
    let a = matmul::fill(n, seed);
    let b = matmul::fill(n, seed ^ 0x9e37_79b9_7f4a_7c15);
    let mut best = f64::MAX;
    let mut out = Vec::new();
    for _ in 0..reps {
        let t = Instant::now();
        out = matmul::kernel::matmul(&a, &b, n);
        best = best.min(t.elapsed().as_secs_f64() * 1000.0);
    }
    println!("checksum={} elapsed_ms={:.3}", matmul::checksum(&out), best);
}
