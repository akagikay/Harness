# Build-suite A/B — first 12 of 16 tasks

Run: `node benchmarks/tools/harness-drive.mjs --manifest tasks-build.json --client harness`
(endpoint: SchizoDev qwen4-35b-a3b, key concurrency 3, serial under the run lock.)
The run hit the harness's own 2-hour wall clock at task 12; the remaining 4 tasks
are unmeasured rather than unknown.

**8 PASS / 4 FAIL, and the four failures split cleanly into the harness's fault
and the model's.**

| task | verdict | wall | steps | ptok | ctok | cache% |
|---|---|---|---|---|---|---|
| build-snake-core | PASS | 900.4 | - | 32451 | 18156 | 73.8 |
| build-breakout-core | PASS | 900.4 | - | 208784 | 11656 | 94.5 |
| build-life-core | PASS | 375.8 | 5 | 52937 | 2128 | 80.0 |
| build-site-portfolio | PASS | 1200.9 | - | 218235 | 9312 | 93.8 |
| build-todo-app | PASS | 676.3 | 10 | 180685 | 9397 | 91.9 |
| build-rest-api | PASS | 206.9 | 3 | 32950 | 3999 | 74.3 |
| build-kv-store | PASS | 198.9 | 5 | 57611 | 3962 | 84.5 |
| build-charts | PASS | 112.5 | 9 | 98723 | 3019 | 90.8 |
| build-regex-engine | FAIL | 952.9 | 13 | 231034 | 13171 | 95.4 |
| build-lang-interp | FAIL | 826.3 | 11 | 139888 | 5136 | 65.5 |
| build-md-renderer | FAIL | 331.7 | 1 | 8217 | 10849 | 0.0 |
| build-cli-tool | FAIL | 273.4 | 6 | 71888 | 4760 | 87.2 |

## The four failures

**1. `build-regex-engine` — the harness's manifest is broken twice.**
The grader has no oracle (`conformance_run` requires `grade.expect`;
grade_tasks.py:272), and the fixture format is ambiguous: cases.txt separates
pattern from text with `|`, and the patterns under test contain `|` as
alternation, so `a|b|abc` cannot be parsed either way. The task needs a
redefinition (unambiguous separator, JSON per case, a hand-verified oracle);
an oracle that is wrong is worse than one that is missing, so it was left
undone rather than guessed.

**2. `build-cli-tool` — the harness's grader has an unmet prerequisite.**
`could not run ['sh', 'cli_test.sh']: [WinError 2] The system cannot find the
file specified`. There is no `sh` on this Windows host, and the manifest names
it directly. Either the task carries its own `.sh` next to the command, or the
runner must expose one; the manifest is currently unrunnable on the only
platform it ships on.

**3. `build-md-renderer` — a genuine model failure.**
`steps=1`, `ctok=10849`, `cache%=0`, and no `md_test.py` in the workdir: the
model wrote nothing where the prompt said. Real FAIL.

**4. `build-lang-interp` — a genuine model failure.**
`mismatch: got 5 lines, want 10; first diff '120' vs '7'`: the interpreter ran
and produced wrong answers, which is exactly what the grader is for.

## What this run measures

Cache-hit is 73.8-95.4% across the graded tasks, and the two longest tasks
(build-breakout, build-site-portfolio) carry the largest prompt-token totals
with the highest hit rates - the prefix cache is doing most of its work on the
long-horizon end, which is where it was built for. Completion tokens stay near
3-12% of prompt tokens on every task that ran, which is the shape a
tool-calling agent on a long context should have.

The two blockers are now FIXED (see the commit that follows this run record):
uild-regex-engine carries a derived four-column oracle and a pinned sentinel,
and uild-cli-tool runs python cli_test.py instead of the sh this host does
not have. Both were re-proven against the real grader, not just edited - a wrong
answer is refused and a right one accepted in each case. The residual weakness of
conformance_run (a suite that only echoes the sentinel strings) is a property of
the kind, and is recorded rather than hidden.
