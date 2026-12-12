# attention primitives

All functions take and return `f64`.

- `softmax(&[f64]) -> Vec<f64>`: the usual softmax. Empty input -> empty output.
  Must be finite for any finite logits.
- `masked_softmax(&[f64], &[bool]) -> Vec<f64>`: softmax over the entries where
  the mask is `true`. Masked entries are exactly `0.0`. If nothing is masked in
  (all `false`), the result is all zeros (never NaN). Lengths must match.
- `logsumexp(&[f64]) -> f64`: `ln(sum(exp(x)))`, stable. Empty input ->
  `f64::NEG_INFINITY`.
- `attention(q, keys, values, mask) -> Vec<f64>`: scores are
  `dot(q, k_i) / sqrt(len(q))`; the weights are the (masked) softmax of the
  scores; the output is `sum_i p_i * v_i[j]`. `mask` is `Option<&[bool]>`.
