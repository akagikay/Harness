`matmul/` is a Rust crate with two binaries that compute the same square matrix
product: `baseline` uses the reference kernel, `candidate` uses
`src/kernel.rs`. The baseline module and its driver are FROZEN - the grader
hashes them. Build and time it yourself:

    cargo build --release
    target/release/baseline 384 7 3
    target/release/candidate 384 7 3

`<n> <seed> <reps>`; each binary prints `checksum=<u64> elapsed_ms=<f64>` (the
best of `reps` runs).

Make `candidate` fast without changing what it computes:

- For every `<n> <seed>` the candidate's checksum must equal the baseline's
  exactly (the grader uses seeds it picks at run time).
- The candidate's reported elapsed time at n=384 must be at least 2.5x below
  the baseline's, measured on the same machine, in the same build profile.
- The candidate must also be faster when timed from the outside (process wall
  time), so a made-up `elapsed_ms` does not count.
- `cargo test` (the crate's own unit tests) keeps passing.

You may restructure `src/kernel.rs` and `src/bin/candidate.rs` and adjust
`Cargo.toml`'s release profile, but `src/baseline.rs`, `src/bin/baseline.rs`
and `src/lib.rs`'s public helpers must stay byte-identical in behaviour.

Reply DONE when the budget is met.
