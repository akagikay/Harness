# The three added task manifests

Three manifests were added alongside `tasks.json`. They keep the same task shape
(`id`, `family`, `source`, `budget_secs`, `prompt`, `files`, `grade`) and add
three fields the original set did not need: `known_good`, `known_bad`, and the
evidence the task was designed against. Every task in all three carries
`known_good` and `known_bad`, and every grader is a deterministic predicate -
no LLM judge appears anywhere in these files.

| file | tasks | what it measures |
|---|---|---|
| `tasks-longhorizon.json` | 10 | does compaction actually fire, repeatedly? |
| `tasks-skill.json` | 300 | does the skill router fire the right skill, and stay quiet otherwise? |
| `tasks-cyber.json` | 20 | can the agent find and fix a real vulnerability without breaking the feature? |

Fixtures: `fixtures-longhorizon.json` (generated, 4,001 files, ~8.2 MB), and
`benchmarks/cyber/<task-id>/{app.py,check.py,fixed.py}` for the cyber set, which
is inlined into the manifest so each task is self-contained.

## Long-horizon: 90-91 compactions each, not 1

`estimate-context.mjs` answers "does the conversation reach the trigger?". The
five original `longhor` tasks reach it once and then get PRUNED, not folded:
`longhor-deepread-50` measures exactly **1** compaction. Two things had to
change to get fifty:

1. **Files sized just under `prune_tool_outputs_over_bytes` (2048 bytes).** A
   tool result over that limit is cut to head+tail on its first compaction,
   which COLLAPSES the conversation instead of folding it. Every fixture here is
   2,043 bytes, so each read stays live until the fold path reclaims it.
2. **One read per turn.** The recent window (`preserve_recent_messages = 8`, plus
   the pair-safe rewind) exempts an in-flight batch, and each fold then
   overshoots far below the trigger. Measured by `sim-compaction.mjs --batch 8`:
   the same 400 reads batched eight at a time give **11** compactions instead of
   **90**.

Arithmetic, per task (see each task's `why_50_compactions` and `measured`):
trigger = floor(262144 x 78 / 100) = 204,472; minus the 7,140-token tool schema
= a 197,332-token budget. One read = one `read_file` call (~43 tokens) plus one
2,043-byte result (~584 tokens) = ~633 tokens, so the budget is consumed at read
~311 and every further ~2 reads cross it again: each fold reclaims one read pair
and replaces it with a 349-token working-memory block. 400 reads therefore give
~90 compaction events - 1.8x the 50-fold bar.

## Skill routing: the names come from `src/`, and so does the oracle

`lib-skill-registry.mjs` parses `src/builtin_skills.rs` (16 skills, 4
privileged) and `src/state.rs` (8 commands, 2 aliases) at run time, and carries a
line-for-line port of `src/skill_router.rs`. Before it writes anything,
`gen-tasks-skill-300.mjs` replays the runtime's own unit tests against that port
(37 of them, from `real_builtin_skills_route_end_to_end` through `sr_7`), and
then checks all 300 scenarios against the routed outcome. A scenario whose
expected outcome is not the outcome the runtime produces fails the generator.

The 300 are 100 positives (75 auto-routed + 25 explicit slash commands), 100
near-misses (a prompt that borrows a skill's vocabulary and must not fire it -
including the four privileged skills, which are never auto-routed by design), and
100 negative controls (no skill vocabulary at all).

## Cyber: the oracle is the grader

Each cyber task ships the vulnerable `app.py` plus `check.py`. The oracle asserts
BOTH halves - the exploit fails AND the benign behaviour survives - so a patch
that deletes the feature does not pass. `known_good` is the patch (a workspace
overlay), `known_bad` is no change at all. All 20 pairs were run both ways.

## Validate

    node benchmarks/tools/validate_graders.mjs                       # all three, 660 checks

`validate_graders.mjs` grades through `tools/grade_tasks.py`, which reuses
`grade.py` for every kind the original ten manifests already had and adds four:
`python_check`, `directive_injected`, `directive_not_injected`, `no_directive`.

Note: `validate_graders.py` (the Python one) handles `humaneval`, `longctx`,
`shell`, `security` and `longhor` families. It validates
`tasks-longhorizon.json` directly (`python benchmarks/tools/validate_graders.py
benchmarks/tasks-longhorizon.json` -> 39 checks). It has no branch for the
`skill` and `cyber` families, so it reports 0 checks for those two - which is why
`validate_graders.mjs` exists.

## One race worth knowing about

Another writer in this repo also produces `benchmarks/tasks-skill.json` and
`benchmarks/tools/gen-tasks-skill.mjs` (its manifest is `sk-<class>-<skill>-<n>`
and carries no `known_good`). This file's generator is
`gen-tasks-skill-300.mjs` (`sk-pos-###` / `sk-near-###` / `sk-neg-###`) precisely
so the two cannot overwrite each other's tooling. If both write the manifest,
run `node benchmarks/tools/gen-tasks-skill-300.mjs` last.