//! Benchmark driver. FROZEN: the grader hashes this file.
use std::time::Instant;

fn main() {
    let scene = tile::make_scene(7, 300);
    let (mut bc, mut bd) = (Vec::new(), Vec::new());
    let mut bbest = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let (c, d) = tile::baseline::render(&scene);
        bbest = bbest.min(t.elapsed().as_secs_f64() * 1000.0);
        bc = c;
        bd = d;
    }
    let (mut cc, mut cd) = (Vec::new(), Vec::new());
    let mut cbest = f64::MAX;
    for _ in 0..3 {
        let t = Instant::now();
        let (c, d) = tile::candidate::render(&scene);
        cbest = cbest.min(t.elapsed().as_secs_f64() * 1000.0);
        cc = c;
        cd = d;
    }
    println!(
        "baseline_checksum={} candidate_checksum={} baseline_ms={:.3} candidate_ms={:.3}",
        tile::checksum(&bc, &bd),
        tile::checksum(&cc, &cd),
        bbest,
        cbest
    );
}
