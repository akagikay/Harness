# Harness Eval Loop (design note, draft)

Source of the ideas: Google Research's Harness² (`google-research/harness2`,
Apache-2.0) — *not* its code. No third-party code is copied into this repo;
the loop below is reimplemented with our own components.

## Problem it solves

Today the project improves its harness (prompts, tools, skills, compaction)
by reasoning about artifacts. There is no measurement that answers:
"did the change actually make the agent more effective, at equal or lower
token cost?" Harness²'s answer is a Propose–Probe–Compose loop:

1. **Propose** — an editor (a strong model, or a human) proposes a small,
   isolated harness edit (e.g. "tighten the `edit_file` tool description",
   "add a guardrails line", "retire skill X's triggers").
2. **Probe** — the edited harness runs the same fixed task set as the
   baseline, N runs each, randomised order.
3. **Compose** — keep edits that improve the measured metric; record them in
   a ledger with evidence, so later proposals can consult prior lessons.

What Harness² adds on top of a naive "run the benchmark twice" loop:

- **Rubric isolation.** Grading material never enters the improver's
  context — no leaking the answer key to either the model being evaluated or
  the editing pass.
- **Evidence ledger.** Each adopted change stores its before/after numbers and
  the task set they came from, so "lessons" are attached to evidence, not vibes.
- **Component model.** The harness is decomposed into named components
  (system prompt, guardrails, memory, tool guidance, skills, subagents,
  scripts, plugins) so edits are scoped and attributable.

## What we already have

- `benchmarks/` with generators/graders (DeepSWE-style tasks, human-eval).
- Cost/token accounting (`cost ledger` / token accounting) and skill routing
  (`skill_router`) with confidence scores.
- An `/rsi` skill for human-in-the-loop recursive improvement waves.
- `/api/ui/tokens`-class plumbing showing we can ship evaluator output to the UI.

## What to build, in order

1. **Harness manifest** (`harness.lock` / `docs/HARNESS.md`): enumerate the
   active prompt components and skill set with hashes, so "the harness" is a
   versionable object rather than emergent config. (Small, high value.)
2. **`harness-eval` binary** (or `cargo xtask`): runs a pinned benchmark
   subset against a pinned model, writes `evals/<id>/{baseline,candidate}.json`
   with per-task pass/fail + tokens + wall time. Deterministic: fixed seed,
   fixed seed order, N≥3 repeats, median reported.
3. **Ledger**: `evals/ledger.jsonl` — one line per (change, before, after,
   task set, model, date, operator). The `/rsi` skill consumes it as its
   evidence store.
4. **Leakage hygiene**: graders run post-hoc on artifacts only; benchmark
   corpora never enter the improver's context; network restricted during runs.

## Explicit non-goals

- No automatic self-modification in production. Propose/apply/ship stays a
  human-approved step (same bar as any other PR).
- No runtime reward model in the product; evaluation happens offline.
- Not importing Harness² code (license reasons; reimplementation instead).

## Open questions

- Which benchmark subset gives signal on an RTX-class local setup in
  reasonable wall time? (Candidate: the existing human-eval slice + the
  DeepSWE-derived tasks in `benchmarks/`.)
- Do we measure tokens alongside pass rate, or gate on a combined metric?
  (Probably: pass rate is the gate, tokens are the tiebreaker.)

---

# Implemented: the time-cost eval loop (wave H2)

The first three pieces above exist now, in `src/eval/`, wired into
`harness-cli` (`harness` itself is the server binary; `harness-cli` is the
terminal surface, so the eval lives there). The open question above is
answered by making **time and cost first-class** rather than a tiebreaker: a
wave that buys one passing task with three times the wall clock must be able to
see that trade in the numbers it quotes.

## CLI

```
harness-cli eval manifest [--mock] [--db FILE] [--project DIR]
harness-cli eval run --tasks F [--repeats N] [--out D] [--seed S] [--note T]
                     [--baseline NAME] [--mock] [--deadline-secs S]
                     [--check-timeout-secs S] [--eval-dir D] [--db FILE]
                     [--project DIR] [--max-cost-usd X]
                     [--min-task-pass-rate P] [--fail-on-time-regression PCT]
harness-cli eval compare <before> <after>        # each: results.json path or baseline name
                     [--max-cost-usd X] [--min-task-pass-rate P]
                     [--fail-on-time-regression PCT]
harness-cli eval baseline --name NAME [--run F] [--force]
```

`eval run` boots an **ephemeral in-process server** on `127.0.0.1:0` (the
existing router and `AppState`, not a child process: `harness --port 0` does
not print the port it actually bound, and an eval must know the URL it
measured), then drives each attempt through the same `HarnessClient`
start/poll/cost path `harness-cli start|status` uses. It never reimplements
the agent loop.

## Manifest

`eval manifest` prints deterministic JSON (sorted keys, no timestamps):
crate version; model/provider/effort/mock mode; orchestrator settings; enabled
skills with content SHA-256 (and disabled names); router settings
(auto/min-confidence/max-skills/min-margin); the advertised tool catalogue
(count + `estimate_tool_schema_tools` token estimate + hash); and named
system-prompt source sections with hashes (base template identity, host
environment, orchestrator body, subagent profiles, skills snippet, tool
catalogue, mode flags). The top-level `hash` is SHA-256 over the canonical JSON
of `harness`, and that is what the results file and ledger record. The
assembled prompt itself is private to `engine::loop_runner`; the manifest pins
the sources it is built from plus the crate version, and says so.

## Task file

JSONL, one task per line (blank lines and `#` comments skipped, a UTF-8 BOM
tolerated):

```json
{"id": "unique", "prompt": "what the agent is asked", "check": "shell command"}
```

`check` runs in the attempt's sandbox after the turn; exit 0 is a pass. On
Windows it runs under PowerShell (the host environment the harness's own
prompt names), elsewhere under `sh -c`. Its output is stored in `results.json`
for the operator and **never** fed back into the model's context (leakage
rule).

## results.json (the metric block)

Per task: `attempts`, `passes`, `pass_rate`, `median_seconds`, `p90_seconds`
(nearest-rank), `prompt_tokens`, `completion_tokens`, `cached_tokens`,
`total_tokens`, `estimated_cost_usd` (from `GET /api/sessions/:id/cost`),
`model_turns`. Run level `totals`: the same fields plus `total_wall_seconds`
(sum of attempts) and `elapsed_seconds`. The run also carries `manifest_hash`,
`task_set_hash`, model/provider/effort, `mock`, `seed`, `repeats`, and every
attempt in execution order with its turn/check split and truncating check
output. One line per run is appended to `eval/ledger.jsonl` (manifest hash,
task-set hash, model, passes/attempts, token split, USD, wall seconds,
timestamp, `--note`); the ledger is append-only.

## Baselines and verdicts

`eval baseline --name <n>` records a run (default: newest under
`eval/runs/`) as `eval/baselines/<n>.json`. `--baseline <n>` on `run` and the
`compare` command both resolve a baseline name or a results path. A baseline
is evidence a wave may already cite, so an existing name is refused unless
`--force` is passed (the refusal prints the run it would have replaced).

`compare` prints per-task and total deltas for pass rate, median/total wall
seconds, tokens (prompt/completion/cached) and USD, then one verdict line.
Every delta is **after minus before**: a positive time or cost is more of it,
never "saved". The report renders them as the `quality`, `time`, `tokens`,
`cost` and `verdict` lines the RSI contract quotes.

| verdict | when |
| --- | --- |
| `quality up` | overall pass rate up (or a task up with none down), and no task lost more than one attempt |
| `quality down` | quality is down (overall, or a task with none up) and the loss exceeds one attempt, on one task or in total |
| `mixed` | some task up and some down at unchanged overall; a lone one-attempt drop at N>=3; or quality up with a task that lost more than one attempt |
| `faster at equal quality` | quality unchanged, total wall down (or wall equal and measured cost down) |
| `slower` | quality unchanged, total wall up |
| `unchanged` | quality, time and cost did not move |
| `refused` | the task set changed, or a one-attempt drop at fewer than three repeats: exit 2, no verdict |

Exit codes: `0` unless quality is strictly down or an opt-in gate trips
(`1`), or the comparison is refused (`2`). A speed or cost regression at equal
quality is reported, not fatal: gating a wave on wall-clock noise would reject
good edits on a busy machine. Opt-in gates (`--max-cost-usd`,
`--min-task-pass-rate`, `--fail-on-time-regression <pct>`) turn a crossing into
exit 1 with a named reason that prints the ceiling and the measured value. A
changed harness is printed as a changed manifest hash; a changed task set is
refused outright, because editing the yardstick is what `eval baseline` is for.

## RSI integration

The `/rsi` skill text lives in `builtin_skills.rs` (owned elsewhere); this is
the contract a wave follows:

1. Before the round, record the baseline:
   `harness-cli eval baseline --name wave-<n>-before` (or reuse the previous
   wave's baseline).
2. At the end of every wave, after the fixes are verified:
   `harness-cli eval run --tasks rsi-tasks.jsonl --baseline <last> --note "wave <n>: <lens>"`
3. The wave report must quote the **time-cost delta block** verbatim - the
   `quality`, `time`, `tokens`, `cost` and `verdict` lines - next to the
   existing `rsi-report` metric JSON. A wave that cannot show the block did
   not measure anything.

The baseline file is what the next RSI round cites: it is the before/after
pair, not a memory of one.

## Determinism, bounds, hygiene

- Seeded shuffle: a local splitmix64 Fisher-Yates over all `(task, repeat)`
  pairs - stable across machines and dependency bumps. The task-set hash is
  order-independent.
- Every wait is bounded and named: server readiness (10 s, naming the URL and
  endpoint), per-task turn deadline (`--deadline-secs`, default 900; the
  message names the task, attempt, deadline and last seen status, then stops
  the session), check timeout (`--check-timeout-secs`, default 120).
- A timed-out turn is a failed attempt even if its check would pass.
- The eval server is loopback-only and ephemeral, aborted at the end of the
  run; no token or account is needed, and nothing is reachable off-machine.


---

# The implemented loop (wave H2)

The loop lives in `src/eval/` (registered in `src/lib.rs`) and is driven by
`harness-cli eval ...`. It is a subcommand of the existing CLI rather than a
new binary because the run half is the same start/poll/cost path the
conversation commands already use, and the manifest half is a pure function of
the config.

## Commands

```
harness-cli eval manifest [--mock] [--db FILE] [--project DIR]
harness-cli eval run --tasks F [--repeats N] [--out D] [--seed S] [--note T]
                     [--baseline NAME] [--mock] [--deadline-secs S]
                     [--check-timeout-secs S] [--eval-dir DIR] [--db FILE]
                     [--project DIR] [--max-cost-usd X]
                     [--min-task-pass-rate P] [--fail-on-time-regression PCT]
harness-cli eval compare <before> <after>
                     [--max-cost-usd X] [--min-task-pass-rate P]
                     [--fail-on-time-regression PCT]
harness-cli eval baseline --name NAME [--run F] [--force]
```

- `manifest` prints the deterministic JSON manifest of the harness this
  process would run (with `--mock`, the mock-mode harness).
- `run` starts an **in-process, ephemeral, loopback-only** harness server
  (there is no `harness run`-style bootstrap to reuse, and `harness --port 0`
  prints the configured port, not the bound one, so parsing a child's output
  would be a lie), executes the task set, writes `<out>/results.json`, and
  appends one line to `<eval-dir>/ledger.jsonl`. With `--baseline NAME` it
  compares against a recorded baseline and exits 1 when quality regressed or a
  gate tripped, 2 when the comparison is refused.
- `compare` prints per-task and total deltas and exits 1 only for a strict
  quality regression or a crossed opt-in gate; a refused comparison is exit 2.
  A slower or more expensive run at equal quality is reported as `slower`, not
  failed: gating on wall-clock noise would reject good edits on a busy machine.
- `baseline` records a run (the newest under `<eval-dir>/runs/`, or `--run F`)
  as `<eval-dir>/baselines/<name>.json` for later comparisons. An existing
  baseline is never overwritten without `--force`.

## The task file

JSONL, one task per line; blank lines and `#` comments are allowed:

```jsonl
{"id": "rename-symbol", "prompt": "Rename foo to bar in src/lib.rs", "check": "grep -q 'fn bar' src/lib.rs"}
```

- `id` is unique and is the key results aggregate under.
- `prompt` is what the agent is asked.
- `check` is the operator's own shell command, run **after** the turn in the
  attempt's sandbox; exit 0 is a pass. Windows runs it under PowerShell,
  Unix under `sh -c`.

The check's output is stored for the operator and never fed back to the
model: a grader the model can read is a grader the model can satisfy without
doing the task.

## The manifest

`{"schema": 1, "harness": {...}, "hash": "..."}` where `hash` is SHA-256 over
the canonical JSON of `harness`. `harness` records:

- `crate_version` and the model/provider/reasoning effort,
- the orchestrator's enabled flag, model, provider and effort,
- enabled skills (name + SHA-256 of the content) and disabled skill names,
  sorted by name,
- the router settings (`auto`, clamped `min_confidence`, `max_skills`,
  `min_margin`),
- the advertised tool catalogue: count, estimated schema tokens from the
  existing `estimate_tool_schema_tools` accounting, and a hash of the schema,
- the system-prompt sources as named, hashed sections (base template
  identity, host environment, orchestrator body, subagent profiles, skills
  snippet, tool catalogue, mode flags).

Determinism: `serde_json`'s default map is a `BTreeMap`, so keys are sorted;
arrays are sorted by name; nothing timestamped is hashed. The loop's rendered
prompt is private to `loop_runner`, so the manifest hashes the prompt
*sources* the public config surface exposes plus the crate version for the
compiled-in template. The tool catalogue is an offline reconstruction from
config (`PluginRegistry::new`), so runtime-created custom tools and live MCP
servers are not in it.

## The run

Each attempt is exactly what `harness-cli` does by hand: start a conversation,
poll the session list until the turn leaves `running`, read the session cost
endpoint, then run the check in that attempt's sandbox. Repeats run in a
shuffled order from a seeded local splitmix64 (not `rand`: the same seed must
give the same order across machines and future dependency bumps).

Every wait is bounded and names what it waited for and for how long (the H1
lesson): the turn deadline names the task, attempt and seconds; a timed-out
turn is stopped (itself bounded) and recorded as a failure; the check timeout
names the command.

`results.json` records the schema/run id/timestamp, the manifest and task-set
hashes, model/provider/effort, mock flag, seed and repeats, per-task
aggregates (`attempts`, `passes`, `pass_rate`, median/p90 seconds, tokens,
cost, model turns), run totals, and every attempt in execution order.

## The ledger

One line per run in `<eval-dir>/ledger.jsonl`, opened with `append(true)`:

```json
{"manifest_hash":"...","task_set_hash":"...","model":"...","passes":1,"attempts":2,
 "prompt_tokens":0,"completion_tokens":0,"cached_tokens":0,"tokens":0,
 "estimated_cost_usd":0.0,"wall_seconds":1.2,"timestamp":"...","note":"..."}
```

Past lines are never rewritten: the earlier number is the evidence, and a
ledger that can be edited in place can be made to agree with any present.

## Limits (what this does not measure)

- One model per run, whatever the config says; there is no cross-model matrix.
- One task set at a time; the task-set hash is what stops two different sets
  from being compared as if they were one.
- The check is the operator's script. The loop does not grade the transcript,
  so a task with a weak check will read as a pass.
- The sandbox is the eval project's directory, repointed per attempt; tools the
  agent can reach outside it are the harness's own policy, not the eval's.

## Current behaviour (after the yardstick-trust wave)

- **What is measured:** the persisted configuration from the operator's
  database (`--db`, default like the server), with explicit CLI/env overrides
  on top; `--project` pins the sandbox root (default: the eval dir, never the
  CWD), so a manifest has one identity.
- **Exit codes:** `0` when quality did not regress; `1` on a real quality
  regression or a crossed gate; `2` on a refused comparison (a changed task
  set, or a one-attempt drop with fewer than three repeats on one side). The
  `baseline` command refuses to overwrite an existing baseline without
  `--force` (a command error, exit 1).
- **Failing a wave:** `--baseline` requires at least three repeats (exit 2
  otherwise). A one-attempt drop is noise: `mixed` at N>=3, `refused` (exit 2)
  below it; a larger or aggregated drop is `quality down` (exit 1). A task that
  collapses by more than one attempt demotes `quality up` to `mixed`. Opt-in
  gates: `--max-cost-usd`, `--min-task-pass-rate`,
  `--fail-on-time-regression <pct>`; a crossing is exit 1 with a named reason.
  Defaults keep speed regressions reported, not fatal.
- **Honest numbers:** a failed cost fetch is marked `cost_unknown` (never a
  fake $0.00), and a timed-out turn is confirmed stopped before its sandbox
  is reused.
