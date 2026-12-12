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

Fixtures: `fixtures-longhorizon.json` (generated, 4,001 files, ~8.4 MB), and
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

`lib-skill-registry.mjs` parses `src/builtin_skills.rs` (24 skills, 5
privileged) and `src/state.rs` (8 commands, 2 aliases) at run time, and carries
a legacy approximation of `src/skill_router.rs` - it is not a current
line-for-line port and must be re-derived from the Rust router before its
answers are trusted. Before it writes anything, `gen-tasks-skill-300.mjs`
replays the runtime's own unit tests against that port (36 of them, from
`real_builtin_skills_route_end_to_end` through `sr_7`), and then checks all 300
scenarios against the routed outcome. A scenario whose expected outcome is not
the outcome the runtime produces fails the generator; `--check` exits 2 with a
one-line summary when the port disagrees (per-case detail with `--verbose`).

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

    node benchmarks/tools/validate_graders.mjs                       # all four manifests, 688 checks

`validate_graders.mjs` grades through `tools/grade_tasks.py`, which reuses
`grade.py` for every kind the original ten manifests already had and adds four:
`python_check`, `directive_injected`, `directive_not_injected`, `no_directive`.

Note: `validate_graders.py` (the Python one) handles `humaneval`, `longctx`,
`shell`, `security` and `longhor` families. It validates
`tasks-longhorizon.json` directly (`python benchmarks/tools/validate_graders.py
benchmarks/tasks-longhorizon.json` -> 39 checks). It has no branch for the
`skill` and `cyber` families, so it reports 0 checks for those two - which is why
`validate_graders.mjs` exists.

## The `tasks-build.json` suite: two defects that manufactured FAILs

The first A/B run of the sixteen build tasks scored 8 PASS / 4 FAIL over the
twelve that fit the two-hour wall clock, and four tasks were never measured.
Two of the four failures were the harness's, not the model's, and both are now
fixed (see the commit `fix(bench): two manifest defects that manufactured
FAILs`). They are recorded here because both were cheap to find and expensive
to notice, and both would have been re-found on the next run.

**1. `build-regex-engine` was never gradeable - twice over.**

- Its grade kind is `conformance_run`, which requires `grade.expect`. It had
  none, so `grade_tasks.py:272` returned "conformance_run needs grade.expect (a
  sentinel list)" and the task scored FAIL before the model's artefact was ever
  run.
- Its fixture could not be read. `cases.txt` separated pattern from text with
  `|`, and the patterns under test contain `|` as alternation. Tested
  mechanically against every possible reading: the first-pipe reading yields 4
  of 21 lines whose pattern is not a legal regex at all (`(a` with text
  `b)+|abab`); only "the text never contains a pipe" yields legal regexes for
  all 21.
- The prompt said "the 20 cases"; there are 21.

Now: TAB-separated with four columns - pattern, text, the expected fullmatch
bool, and the expected span. The expected columns are the ORACLE, and they were
derived rather than guessed: for each case every `(start, end)` span is
enumerated in leftmost-then-longest order and the first one Python's `re`
fullmatches wins, which is POSIX leftmost-longest by definition. That matters,
because exactly one case disagrees with leftmost-first - `(a|ab)+` on `abab`,
which is `(0, 4)` and not `(0, 1)`, since `ab` then `ab` covers the whole text.
That case is pinned in `grade.expect`.

**2. `build-cli-tool` named an interpreter this host does not have.**

`grade.cmd` was `["sh", "cli_test.sh"]`, and the run died with `[WinError 2]
The system cannot find the file specified` - a FAIL the harness manufactured
before the artefact was judged. There is no `sh` on Windows. The task's own
prompt already guarantees `python`, so the driver is now `cli_test.py`,
standard library only. Nothing about the difficulty changed: 15 sequences,
`TODO_FILE` per sequence, exact stdout, exit codes 0/2/3 checked, no traceback.

**3. A category to watch for, not a specific task.**

`conformance_run` cannot tell a suite that ran from a suite that only prints the
sentinels - its own docstring admits this ("a suite that passes because it
asserts nothing is caught by the sentinel requirement (it must actually print,
and exit 0)"). Pinning a second string (`ran 15 sequences`) narrows the gap but
does not close it: a suite can always print the string. Any task whose
`expect` is a string the artefact itself writes is weaker than it looks, and a
grade that compares against an ORACLE the harness owns (as `build-regex-engine`
now does) is the only kind that cannot be satisfied by echoing.

## One race worth knowing about

Another writer in this repo also produces `benchmarks/tasks-skill.json` and
`benchmarks/tools/gen-tasks-skill.mjs` (its manifest is `sk-<class>-<skill>-<n>`
and carries no `known_good`). This file's generator is
`gen-tasks-skill-300.mjs` (`sk-pos-###` / `sk-near-###` / `sk-neg-###`) precisely
so the two cannot overwrite each other's tooling. If both write the manifest,
run `node benchmarks/tools/gen-tasks-skill-300.mjs` last.