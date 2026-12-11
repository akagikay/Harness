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
