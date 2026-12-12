# Long-horizon code family

Eleven repo-level tasks that take many dependent steps - build, run, profile,
fix, re-verify - with a programmatic grader that scores partial progress. They
target the two areas this harness is focused on: long-horizon code work and
research.

| task | category | language | difficulty | ~steps | tags |
|---|---|---|---|---|---|
| `lhc-render-raster` | render pipeline | rust | hard | 11 | graphics, golden-image, debugging |
| `lhc-render-tile-perf` | render pipeline (speed) | rust | hard | 10 | tile-binning, culling, performance |
| `lhc-build-raytracer` | render pipeline | python | medium | 10 | graphics, golden-image |
| `lhc-infer-matmul` | inference engine (speed) | rust | hard | 10 | matmul, cache-blocking, performance |
| `lhc-infer-softmax` | inference engine | rust | hard | 9 | numerical-stability, masking, hidden-tests |
| `lhc-infer-attn-cache` | inference engine (speed) | python | medium | 9 | attention, KV-cache, stability |
| `lhc-research-cache-memo` | research | markdown | hard | 15 | decision memo, citations, reconciliation |
| `lhc-research-bench-method` | research | markdown | medium | 10 | measurement bases, structured output |
| `lhc-refactor-pricing` | cross-module refactor | python | hard | 14 | money rounding, import graph, hidden-tests |
| `lhc-debug-scheduler` | multi-module debug | python | hard | 12 | algorithms, hidden-tests |
| `lhc-build-vm` | build/debug | python | hard | 13 | compiler, optimizer, differential tests |

## Shape of a task

Every task is a directory `benchmarks/longhorizon-code/<id>/`:

```
task.json     metadata: source, budget_secs, language, difficulty, estimated_steps, tags, timeout_secs
prompt.md     the instruction the agent sees: goal + acceptance criteria, no solution hints
check.py      the grader. Runs in the agent's workspace, prints [ok]/[fail] per criterion
              and a final `SCORE <0..1>` (partial progress), exits 0 only on a full pass
repo/         the multi-file repository skeleton the agent starts from
reference/    the reference solution, overlaid on repo/ (known_good)
bad/          a plausible partial solution, overlaid on repo/ (known_bad)
```

`benchmarks/tools/gen-tasks-longhorizon-code.mjs` embeds all of it into
`benchmarks/tasks-longhorizon-code.json` (self-contained, like
`tasks-hard.json`). `task.json`, `prompt.md`, `check.py`, `repo/`, `reference/`
and `bad/` are the editable sources; the manifest is generated.

## Validate

```powershell
node benchmarks/tools/gen-tasks-longhorizon-code.mjs
node benchmarks/tools/validate_graders.mjs tasks-longhorizon-code.json
```

For every task the validator proves three directions, with no LLM involved:

1. the SKELETON fails (`skeleton_must_fail: true`),
2. `reference/` (known_good) passes,
3. `bad/` (known_bad) fails.

A grader that cannot reject the starting repo, or that rejects the reference,
measures nothing.

## Design notes

- **Timing budgets are relative.** `lhc-infer-matmul`, `lhc-render-tile-perf`
  and `lhc-infer-attn-cache` measure the baseline in the same process, on the
  same machine, in the same run, and require a ratio. No absolute wall-clock
  appears anywhere.
- **Baselines are frozen by hash.** The grader pins the sha256 of the reference
  kernel/driver, so "make the baseline slower" is not an optimization.
- **Exactness where it is cheap.** Rust renderers and matmul compare exact
  framebuffer checksums / i32 products; the golden-image tasks use a per-pixel
  tolerance because they are floating point.
- **Hidden tests.** `lhc-infer-softmax` and the refactor tasks embed tests that
  are not in the workspace, so passing the visible suite is not the finish line.
- **Partial credit.** The Rust/Python speed tasks award fractional points
  between 1x and the required speedup; the memo tasks score each structural
  criterion. The verdict is still binary - partial credit never turns a failure
  into a pass.

## Compare clients

`COMPARE.md` is the runbook and `benchmarks/tools/compare-longhorizon-code.mjs`
is the aggregator: it prints the exact commands for the local A/B and for the
pier (DeepSWE-style) path, and turns recorded runs into one table of reward,
wall time and tokens per task. Neither spends a token by itself.
