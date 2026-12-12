# Attention session contract

`Session(dim)` consumes one input vector per `step(x)` and returns the
attention output for the LAST token of the prefix INCLUDING this step, as a
list of `dim` floats.

## Semantics
- Projections are the ones in `attn.baseline.weights(dim)`: `q = Wq x`,
  `k_i = Wk x_i`, `v_i = Wv x_i`.
- `score_i = dot(q, k_i) / sqrt(dim)` over every token in the prefix.
- `probs = softmax(scores)`, computed in a numerically stable way: any finite
  inputs must produce a finite result (no overflow, no NaN).
- `output_j = sum_i probs_i * v_i[j]`.
- The result must equal `baseline.attention_step(x, xs)` within `1e-9` at
  every step, where `xs` is the prefix so far.

## Budget
A 96-step session at `dim=24` must be at least 6x faster than the baseline
workload (calling `attention_step` over the growing prefix at every step),
measured in the same process on the same machine. `bench.py` reports both
numbers.

## Frozen
`attn/baseline.py` is the reference. Do not edit it; the grader hashes it.
