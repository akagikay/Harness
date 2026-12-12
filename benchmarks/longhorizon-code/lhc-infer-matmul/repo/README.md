# matmul

Two binaries, one product:

```
cargo build --release
target/release/baseline  384 7 3     # reference kernel
target/release/candidate 384 7 3     # src/kernel.rs
```

Each prints `checksum=<u64> elapsed_ms=<f64>` where elapsed is the best of
`reps` runs of the n x n i32 product.

- `src/baseline.rs` and `src/bin/baseline.rs` are the reference. Frozen.
- `src/kernel.rs` is the candidate kernel. Yours.
- `src/bin/candidate.rs` is the candidate driver. Yours, but keep the CLI and
  the output format.
- `src/lib.rs` has `fill` (deterministic matrices) and `checksum`.

The grader builds release, runs both binaries on seeds it chooses at run time,
requires the checksums to match, and requires the candidate's elapsed time to
be at least 2.5x lower at n=384. It also times the two processes from the
outside, so the reported number must be real.
