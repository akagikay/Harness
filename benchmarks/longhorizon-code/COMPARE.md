# Comparing the long-horizon CODE family across clients

The 11 tasks in `tasks-longhorizon-code.json` are repo-level, multi-step tasks
(Rust and Python builds, golden images, hidden tests, research memos). Both
clients must run the SAME subset against the SAME endpoint, and the comparison
must be started explicitly - `benchmarks/tools/compare-longhorizon-code.mjs`
never starts a model by itself.

## What gets recorded

One record per (client, task), as JSON in `target/bench/compare/`:

```json
{"client":"harness","task":"lhc-infer-matmul","reward":1,"score":1.0,
 "wall_s":812.4,"prompt_tokens":123456,"completion_tokens":7890}
```

`reward` is the grader's verdict (0/1), `score` the oracle's partial score when
it printed one, `wall_s` the whole task, and the token fields the client's own
telemetry (never estimated).

## 1. Local A/B (both clients, no container)

`harness-drive.mjs` runs both clients over HTTP on one endpoint, with the same
workspace and the same grader (`grade_tasks.py` understands this manifest's
`python_check` tasks).

```powershell
$env:BENCH_KEY_FILE = 'C:\path\to\key.txt'
# optional: $env:BENCH_BASE / $env:BENCH_MODEL / $env:BENCH_PROVIDER ...
node benchmarks/tools/harness-drive.mjs --manifest tasks-longhorizon-code.json `
  --client both --only lhc-refactor-pricing lhc-research-bench-method lhc-infer-attn-cache
```

Each run writes `target/bench/runs/<client>/<task>/result.json`.

## 2. DeepSWE-style path: our harness through pier

This is the containerized path: `benchmarks/pier-agent/harness_agent.py` is a
harbor `BaseInstalledAgent` that runs the Linux harness binary inside the task
container. Build the binary and library bundle exactly as
`benchmarks/pier-agent/README.md` describes, then:

```powershell
$env:PYTHONPATH = "benchmarks\pier-agent"
$env:MODEL_API_BASE = "https://<same-endpoint>/v1"
$env:MODEL_API_KEY = "<same key>"
$env:MODEL_NAME = "<same model id>"

pier run -p <pier-tasks-dir> -i <task-id> `
  --agent-import-path harness_agent:Harness `
  --ak harness_binary=target/pier-agent/harness-linux `
  --jobs-dir target/bench/pier-jobs
```

A pier task package for one of these tasks is: `instruction.md` (from the
task's `prompt.md`), an environment image with the task's toolchain
(`rust`/`cargo` for the Rust tasks, `python` for the others), the task's
`check.py` as the verifier, and the `reference/` files as the solution used by
`pier`'s own oracle run. Repeat `-i <task-id>` for every task in the subset.

For opencode on the same endpoint, use pier's opencode agent if the installed
pier version has one (`pier run --help` lists the closed set); otherwise the
opencode branch of step 1 is the same client/endpoint pair without the
container.

## 3. Aggregate and print the table

```powershell
# Convert harness-drive result.json files into records:
node benchmarks/tools/compare-longhorizon-code.mjs --import-runs

# Pier runs: copy reward / wall clock / token usage from the job's
# trajectory.json + harness-result.json into a record file named
# <client>-<task>.json (same schema as above).

node benchmarks/tools/compare-longhorizon-code.mjs --results target/bench/compare --table
```

The table has one row per task and, per client, reward, wall time (s) and total
tokens (prompt + completion). Totals are printed last.

## Fairness rules (same as the rest of the benchmark)

- Same endpoint, same model id, same key for both clients.
- Same task files: the manifest is the only source of workspace content.
- Same grader: `check.py` is run by `grade_tasks.py` for both.
- Report wall time AND tokens; a client that is fast because it stopped early
  shows up as a lower reward in the same row.
- Rust compile time is inside the wall time for both clients; it is part of
  doing the task.
