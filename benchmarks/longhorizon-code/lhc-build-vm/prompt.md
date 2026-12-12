`vm/` is a small stack virtual machine with a peephole optimizer, and the
optimizer is unsafe: `python -m vm.main --opt programs/<p>.vm` can crash at
compile time, produce different output than the unoptimized run, or jump to the
wrong place after a pass removes instructions. The unoptimized interpreter is
correct - do not change its semantics.

    python -m vm.main programs/p2_jmp_target.vm          # correct
    python -m vm.main programs/p2_jmp_target.vm --opt    # wrong

Fix `vm/optimizer.py` (and `vm/compiler.py` if you find a bug there) so that:

- For every program in `programs/`, the `--opt` output is byte-identical to the
  unoptimized output.
- `--opt` never raises on a program whose unoptimized run is well defined
  (division by zero is a runtime `DIV0`, not a compile-time crash).
- The optimizer still optimizes: `--opt` prints `stats folded=<n> eliminated=<n>`
  to stderr, and `p3_remap.vm` must report at least 2 folds and 1 elimination.
  Disabling the optimizer is not a fix.
- Jump targets stay correct after every pass that removes or merges
  instructions.
- `tests/test_visible.py` keeps passing.

The hidden tests run every program both ways and compare, so a fix that only
handles the visible cases is not enough. Reply DONE when the optimizer is safe.
