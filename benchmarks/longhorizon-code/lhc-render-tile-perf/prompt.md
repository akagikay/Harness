`tile/` is a Rust crate that renders the same procedural scene twice: once with
the reference rasterizer (`src/baseline.rs`, FROZEN) and once with
`src/candidate.rs` (yours). `src/main.rs` is the benchmark driver (FROZEN) and
reports a framebuffer checksum and a timing for each.

    cargo run --release

The candidate is a copy of the baseline: correct but slow. Make it fast:

- The candidate's framebuffer checksum must equal the baseline's EXACTLY
  (colour and depth buffer bits). Same pixels, same depth values, same order of
  equal-depth ties - a different image is not a faster renderer.
- The candidate's elapsed time must be at least 2.5x below the baseline's,
  measured in the same process on the same machine. `main.rs` runs each
  renderer three times and reports the best.
- `cargo test` keeps passing.

Only `src/candidate.rs` (and `Cargo.toml`'s release profile) may change; the
grader hashes `src/baseline.rs` and `src/main.rs`. Think about what the baseline
does per triangle that it does not have to do per pixel, and what it does per
pixel that it does not have to do per triangle.

Reply DONE when the budget is met.
