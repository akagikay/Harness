`attention/` is a small Rust library of attention primitives: softmax, masked
softmax, logsumexp and single-head attention. It panics or returns NaN on large
logits and it ignores the mask in `attention`. `README.md` is the contract.

    cargo test
    cargo run --example demo   # if you want a quick smoke

Fix `src/lib.rs` so every function satisfies the contract:

- Stable for any finite logits (no overflow, no NaN).
- Masked entries are exactly `0.0`, and an all-masked row is all zeros.
- `logsumexp` matches its definition, including the empty slice.
- `attention` honours the optional mask and returns `sum_i p_i * v_i`.
- The visible tests in `tests/public.rs` keep passing.

Hidden integration tests exercise extreme logits, all-masked rows, empty
inputs and hand-computed attention outputs. Keep the public function names and
signatures exactly as they are. Reply DONE when the contract holds.
