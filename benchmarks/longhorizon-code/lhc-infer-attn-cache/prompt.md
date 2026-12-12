The `attn/` package is a toy attention engine. `attn/baseline.py` is the
reference and is FROZEN - do not edit it; `attn/engine.py` is the session
implementation you own. `docs/CONTRACT.md` states the semantics, and
`bench.py` profiles the two.

    python bench.py

The engine is both wrong and slow: it can overflow on large inputs, and a
session costs as much as recomputing the whole prefix on every step. Fix
`attn/engine.py` so that:

- `Session(dim).step(x)` returns exactly what the baseline computes for the
  same prefix (within 1e-9), for ordinary AND extreme inputs (no overflow,
  no NaN).
- A 96-step session at dim 24 is at least 6x faster than the baseline
  workload, measured on the same machine in the same process.
- `tests/test_attention.py` keeps passing.

Keep the public names `Session` and `step`. Reply DONE when the contract holds.
