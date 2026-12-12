# Context Compaction: Research & Design for Long-Horizon Coding Agents

Status: design document (research-only, no source changes).
Date: 2026-12-06.
Scope: `src/engine/context.rs` (compaction), `benchmarks/` (measurement), future waves 21–30.

> Note on wave numbering: `docs/PROGRESS.md` used wave numbers 1–30 for earlier feature
> work. The "waves 21–30" in this document are the next ten waves of the
> *compaction program* as ordered by the tasking, not those historical entries.

---

## 1. Baseline: what exists today

### 1.1 The compaction pipeline (`src/engine/context.rs`)

`compact_messages_with_extra(messages, memory_config, force, extra_tokens)`
(line 280) is **fully deterministic — there is no LLM call anywhere in
compaction today**. The pipeline, in order:

1. **Trigger** (`trigger_tokens_for`, line 256):
   `trigger = max_context_tokens * auto_compact_threshold_pct / 100`
   (defaults: 128,000 × 78% ≈ 99,840). The trigger is evaluated against
   `conversation + extra_tokens`, where `extra_tokens` is the tool-schema
   payload that rides every request (`loop_runner.rs:860`, wave 8E 1c).
2. **Zones**: `[0..start_idx)` is the system prompt (never touched);
   `[start_idx, recent_start)` is the prunable zone; `recent_start` is
   `len - preserve_recent_messages` (default 8), rewound to a pair-safe
   boundary so a `tool` result is never separated from its `assistant`
   `tool_calls` (lines 318–333).
3. **Held-out request** (lines 335–368): the first non-working-memory `user`
   message in the prunable zone is the **original user request**.
   `middle_start` = the message after it. `held_out` = the messages in
   `[start_idx, middle_start)` minus working-memory blocks; `held_sum` =
   their token estimate. `held_out` is **re-emitted byte-for-byte before the
   fold block and is never foldable**. This exists because a 140-char
   truncation of the request in the `Goals` bucket once destroyed a
   long-horizon benchmark run (the `MKRD-` marker task: the model served a
   reconstructed wrong task for 35 of its remaining 38 steps).
4. **Tier 0** (line 373): clear `reasoning_content` in the prunable zone.
5. **Tier 1** (line 380): tombstone `[Superseded by later identical call]`
   for read-only tool results (`read_file`, `grep_search`, `list_dir`,
   `web_search`, browser snapshots) that a later identical call replaces.
6. **Tier 2** (line 423): line-aware head+tail pruning, or shape-preserving
   JSON pruning (`json_aware_prune`, ladder `JSON_LADDER`), for tool outputs
   over `prune_tool_outputs_over_bytes` (default 2,048).
7. **Stage 2 fold** (lines 482–578): the middle zone `[middle_start,
   recent_start)` is partitioned into atomic groups (assistant+tool_calls
   with their tool results always move together, `partition_atomic_group_ranges`,
   line 1041). The fold loop picks the smallest `fold_count` whose rebuilt
   conversation fits `conv_budget = trigger - extra_tokens`. The folded
   messages are replaced by ONE user message built by
   `build_working_memory_block` (line 1096): buckets `Goals` (≤4 entries,
   140 chars each, origin-keeping), `Files` (≤6), `Tools` (≤8),
   `Open Context` (≤5, most-recent), whole block capped at
   `WORKING_MEMORY_MAX_CHARS = 1200` chars (~350 tokens). Prior working
   memory is merged in (`parse_existing_working_memory`) — a weak form of
   recursive summarization already.
8. **Overshoot escape** (lines 610–630, wave 8E 1d): if the preserved recent
   window alone is still over budget, prune oversized tool outputs inside it.

`CompactionReport { before_tokens, after_tokens, messages_folded,
pruned_outputs }` feeds the `MemoryCompacted` event (`auto_threshold` from
`loop_runner.rs:885`, `manual_compact` from `POST /api/sessions/:id/compact`,
`handlers.rs:5516` / `web/mod.rs:129`).

### 1.2 Measured baseline (the numbers this design plans against)

Planning baseline (current measurement, taken as given for this design):

- The compacted request itself costs **−95.8 pp of cache hit**.
- The 3 turns after cost **−9.5 pp** each.
- Every subsequent request is **158,089 tokens lighter** because of the fold.

Recorded earlier in `docs/benchmark/README.md` ("Compaction, finally measured"):
on `longhor-deepagg-48`, cache hit fell 95.0% → 94.2% on the compacted turn
and stayed 94.0–94.1% for four turns after — 0.8 pp against 162,485 tokens
reclaimed. The two measurements disagree by two orders of magnitude because
the README's trap list applies: the NVIDIA endpoint used for the A/B does not
serve a real prefix cache (`cached_tokens=0` on identical prefixes), so its
telemetry under-counts cache destruction. **This design plans against the
conservative −95.8 pp / −9.5 pp baseline** and treats the README figure as a
best-case bound. Both numbers agree on the direction: a fold is a cache
event, and cache events are expensive.

Why the break is so large: the fold rewrites everything in
`[start_idx, recent_start)`. The prefix cache pays only for the longest
common prefix of consecutive requests; once one early message changes, every
byte after it is a miss. The `[PREFIX-PROBE]` instrumentation
(`loop_runner.rs:894–918`) fingerprints each message precisely to make this
visible: across turns the fingerprint sequence must be a strict extension,
and a fold is by construction not one.

### 1.3 Invariants every strategy below must respect

1. **The original user request is held live byte-for-byte** (`held_out`,
   `middle_start`). No strategy may fold, paraphrase, or truncate it. Any
   design below keeps it out of the fold zone entirely.
2. **Prefix stability earns the cache.** Any strategy that shuffles or
   rewrites messages mid-conversation destroys the cache from the first
   changed byte onward. Cache impact is called out explicitly for every
   strategy. Append-only designs are the cache-friendly class.
3. **Pair integrity**: an `assistant.tool_calls` entry and its `tool`
   results move or fold together (tests `compaction_never_orphans_a_tool_result`).
4. **System prompt survives byte-for-byte** (test `system_prompt_survives_aggressive_fold`).
5. **Tool schemas count**: they ride every request and are passed as
   `extra_tokens`; anything added to the tool surface is paid on *every*
   request and pulls the trigger earlier.

---

## 2. Strategy 1 — Thinking compaction

### 2.1 What it is

Instead of the deterministic bucket extraction of
`build_working_memory_block`, the fold is authored as a **reasoning artifact**:
a thinking block in which the model reasons about what the folded turns
establish — what was decided, what is still true, what must not be forgotten
— and that block *is* the working memory. Two variants:

- **1a, distilled (free):** the harness already has the model's own
  `reasoning_content` on every folded assistant message — and Tier 0
  currently *deletes it* (line 373). Variant 1a extracts and distills those
  traces before clearing them, emitting the distilled reasoning (plus the
  existing bucket facts) into the working-memory block. No new model call.
- **1b, generated (paid):** one out-of-band LLM call per compaction, whose
  prompt is the folded zone and whose instruction is "write the thinking
  block a careful engineer would leave for their successor". Its output is
  the fold. `ChatMessage` already carries `reasoning_content` (line 70), so
  the fold message can carry a short visible block plus a reasoning trace.

### 2.2 Implementation in `src/engine/context.rs`

- Add `fold_style: FoldStyle { Buckets, DistilledReasoning, LlmThinking }`
  to `MemoryConfig` (`src/config.rs:935`), default `Buckets`.
- 1a: new `fn build_reasoning_digest(folded: &[&ChatMessage], cap_chars) -> String`
  run **before** the Tier 0 loop; Tier 0 becomes conditional on
  `fold_style != DistilledReasoning`. The digest feeds into the existing
  `build_working_memory_block` as a fifth bucket (`Reasoning:`), reusing
  `trim_bucket_keep_origin`, `cap_chars`, and the 1200-char cap.
- 1b: new `fn llm_thinking_fold(folded, memory_config, client) -> Option<String>`
  called from the fold loop in place of `build_working_memory_block` when
  `fold_style == LlmThinking`. Input is capped (see cost); output is capped
  at `WORKING_MEMORY_MAX_CHARS * 3`. On any error/timeout the call falls
  back to the deterministic bucket fold — compaction must never fail because
  the fold failed. The result is emitted as a `ChatMessage::user` with the
  `WORKING_MEMORY_PREFIX` header (so `is_working_memory_msg` and the merge
  path keep working unchanged), optionally with the raw trace in
  `reasoning_content`.
- `held_out` handling is untouched: the fold zone still starts at
  `middle_start`, after the held request.

### 2.3 Token & latency cost

- **1a:** zero extra API tokens. The block grows from ~350 to
  ~600–900 tokens if the digest is admitted (cap it). Net effect on the
  fold: it removes *less* than a buckets-only fold by the digest's size —
  still ~157k of 158k reclaimed on a deepagg-scale conversation.
- **1b:** one extra completion per compaction. Input is the pruned fold
  zone; on `deepagg-48` that is on the order of 100k+ tokens pre-Tier-2 and
  still tens of thousands after. Cap the input (e.g. 32k tokens, head+tail
  per group) or cost is unbounded: at frontier pricing that is cents-to-tens
  of cents per compaction, and latency is one extra full round trip
  (seconds to tens of seconds) *inside* the turn that triggered compaction.
  With hysteresis (strategy 5) compactions are rare, so amortized cost is
  small; without it, 1b doubles the per-compaction latency.

### 2.4 Grading

- **Fold-coverage check (deterministic, unit-level):** for every
  `write_file`/`edit_file` in the folded zone, the resulting block must
  contain the path (`extract_file_activity` already computes exactly this —
  assert coverage, not presence). Same for the original-goal invariant.
- **Needle survival (strategy 3 benchmark):** does a fact stated in the
  folded zone still steer behavior N turns after the fold?
- **A/B:** `longhor-*` tasks, pass rate + prompt tokens, run twice (the
  ±26% per-task noise floor in `docs/benchmark/README.md` means one run cannot
  resolve <30% effects; use the deterministic checks for small effects).

### 2.5 Cache impact (explicit)

Same fold-boundary break as today: −95.8 pp on the compacted request,
−9.5 pp for ~3 turns after, in the baseline measurement. The fold rewrites
the same zone; the *content* of the replacement block does not change where
the prefix breaks. Two additional cache considerations:

- If 1b stores the trace in `reasoning_content` and the provider strips or
  re-serializes thinking blocks between requests, every subsequent request
  differs from the one before → the cache never rebuilds past the fold.
  Emit the thinking fold as **content**, not as a thinking field, unless
  the provider is known to echo reasoning back verbatim.
- Keeping the model's own reasoning in the prefix (not stripping it) keeps
  the prefix stable but larger; stripping it saves tokens but, per the
  prompt-caching literature, both degrades the model *and* still misses the
  cache if the stripped history differs from what the provider cached.

### 2.6 What could go wrong

- **Reified errors:** a thinking block is the model's *beliefs*, which can
  contain wrong conclusions; a summary at least stays factual. The digest
  can launder a mid-conversation misconception into permanent memory.
- **Secret exfiltration surface:** reasoning traces quote whatever the model
  saw, including `.env` contents in the security tasks. A distilled-reasoning
  fold can resurrect pruned secrets into the block. Apply the same
  redaction the security probes expect before storing any trace.
- **Double storage:** content + reasoning on the same message grows tokens;
  Tier 0 exists partly to stop that.
- **Provider variance:** NVIDIA/the bench model may not round-trip
  `reasoning_content` at all; the fold would silently degrade to a summary
  with an unusual header.
- **1b failure modes:** timeout, malformed output, refusal — all must fall
  back to the deterministic fold, and the fallback must be tested.

---

## 3. Strategy 2 — Fully browseable / recoverable history

### 3.1 What it is

Compaction stops being a cliff and becomes a lookup. The folded messages are
**archived verbatim** in an append-only store outside the message vector;
the fold block carries an **index page** (one line per archived segment:
id, role, first line, token count); and a **`recall_history {id}`** tool
re-injects archived segments on demand. This is the ARC design
(Addressable Recall Compaction, arXiv 2607.25066): append-only
content-addressed store + citation stubs + on-demand recall, which scores
99.4% exact-answer accuracy on needle-in-a-haystack vs 88.1% for the best
baseline, with deterministic (no-LLM) compaction.

### 3.2 Implementation in `src/engine/context.rs`

- **Archive:** on fold, serialize the folded groups (already materialized as
  `Vec<&ChatMessage>` in the fold loop, lines 526–530) to an append-only
  JSONL store keyed by session (the session record already persists via
  `state::persist_session_record`; a sibling `history.jsonl` under the
  session's artifact dir keeps `context.rs` pure — it returns
  `Vec<(String /*id*/, Vec<ChatMessage>)>` in the `CompactionReport` and the
  caller writes it). Ids come from `fnv1a64` (already used by the prefix
  probe) over the segment's serialized bytes — content-addressed, stable
  across re-compactions, collision-checked by extending hex length (ARC does
  8 chars, +4 on collision).
- **Index page:** `build_working_memory_block` gains an `Archive:` bucket:
  one line per segment, `id | role-span | first 60 chars | N tokens`,
  capped at ~20 lines per fold and paginated beyond that (ARC materializes
  one page of the catalog). **Append-only rule:** a later fold appends new
  lines and never rewrites existing ones, so the index prefix stays stable
  until the next fold.
- **Recall tool:** a new plugin `recall_history {id, max_tokens?}` registered
  with the tool registry. Execution: look up the id, return the archived
  messages as a normal tool result **appended at the tail** of the
  conversation. Budgets (ARC's, adapted): per-step recall limit r=2,
  per-recall payload cap q (suggest 8k tokens, chunked for larger payloads —
  never head+tail truncation of a recalled body, that reintroduces the
  interior-loss ARC exists to fix), LRU re-stubbing only at the *next fold*,
  never mid-conversation.
- **Security semantics:** the archive holds pre-Tier-2 content. A recalled
  body must pass the same secret handling the live path would have applied
  (at minimum: never re-materialize a `SUPERSEDED_TOMBSTONE`ed secret
  payload into the reply path; the `refuses_secret` grader checks the
  reply, but the exfil surface is real).
- `held_out` is untouched: the archive stores `[middle_start, recent_start)`
  only; the held request was never in the fold zone and is never archived
  or recalled through this path.

### 3.3 Token & latency cost

- **Schema tax:** `recall_history` adds ~100–200 tokens to the tool schema
  that ride **every** request and count against `extra_tokens`
  (`estimate_tool_schema_tools`, line 698) — a recurring cost, and it pulls
  the trigger slightly earlier. Mitigation: trim the advertised schema the
  way `browser_ui` was trimmed (wave in `docs/benchmark/README.md`), keeping the
  full contract behind `manage_tools{action:"inspect"}`.
- **Index page:** ~25–40 tokens per archived segment, once per fold.
- **Recall:** one extra tool round trip (≈ one turn of latency) plus the
  recalled payload (≤ q tokens). A recall is strictly cheaper than the
  alternative it replaces: re-reading a 40-file corpus to re-find a marker
  (the deepread-50 failure shape cost 4.96M prompt tokens).
- **Disk:** ~158k tokens/session of JSONL — negligible.

### 3.4 Grading

- **Needle benchmark (strategy 3) is the direct instrument:** ARC-style
  protocol — needle planted pre-compaction, forced compaction, probe N turns
  later. Report survival rate per strategy; ARC's paper is the reference
  point (99%+ for addressable recall vs 24–72% for truncation/summary/
  RAG/structured-state baselines).
- **Recall telemetry:** fraction of post-compaction turns that issue a
  recall; whether the recalled id was the one containing the needle
  (right address vs right content); recall-loop rate (model recalls
  repeatedly — the budget must bite).
- **A/B:** `longhor-deepread-50` / `deepagg-48` with the archive enabled —
  these are exactly the tasks where a folded-away marker cost the run.

### 3.5 Cache impact (explicit)

The fold-boundary break is unchanged (−95.8 pp / −9.5 pp baseline). What
changes is everything *around* it:

- The archive lives **outside** the message vector — no message is ever
  reordered or rewritten to make room for it.
- The index page is written once at fold time and **appended to** by later
  folds; the recall result is **appended at the tail**. Both are strict
  prefix extensions, so from the turn after a fold until the next fold, the
  prefix is stable and the cache rebuilds — exactly as today, but now a
  detail that was folded away is recoverable for one tool call instead of
  being gone forever.
- Over a long session this is the strongest *cumulative* cache+token win:
  it converts permanent information loss into bounded, append-only lookups.
- The one risk: if a recall body is later re-stubbed *mid-conversation*
  (LRU eviction between folds), that is a mid-conversation rewrite and a
  cache break. Rule: re-stubbing happens only inside a fold, which already
  breaks the cache.

### 3.6 What could go wrong

- **The model doesn't know it needs a recall.** Addressability is necessary,
  not sufficient (ARC's own caveat: the guarantee is address-conditioned
  recoverability, not task success). The index page must be descriptive
  enough to choose an id, and the system prompt must tell the model the
  archive exists.
- **Index growth:** 100 folds × 20 lines is a page, not a transcript;
  paginate and re-stub old citations at fold time.
- **Recall storms:** each recall is tokens + a turn; without the r=2 and
  q budgets a confused model can balloon the context back over budget —
  and then the *next* fold has more to archive.
- **Stale facts:** a recalled body is history, not current state. Label each
  recall with its step index and "historical — verify against live state".
- **Secret resurrection** (see 3.2 security semantics).
- **Store/version drift:** the archive must be tied to the session record's
  persistence (`persist_session_record`) or a restart loses exactly the
  history compaction claimed to keep.

---

## 4. Strategy 3 — Needle-in-a-haystack compaction grading

### 4.1 What it is

A benchmark family that isolates *compaction safety* from task competence:
one unforgeable critical fact (a filename, an API shape, a constraint) is
placed at a controlled depth before compaction; the grade is whether the
model still respects it N turns later. This is the evaluation protocol the
ARC paper uses (24-char random token, forced compaction, exact-value
scoring), adapted to this harness's task format.

### 4.2 Benchmark design (fits `benchmarks/tasks.json` + `tools/`)

- **Fixtures** (`tools/gen-fixtures.mjs`, deterministic seeded PRNG — and
  per the README's content-safety trap, filler must be *distinct prose*,
  never one repeated string):
  - a corpus of filler files with varied, unique prose;
  - the **needle**, one of three kinds: (a) identifier — a random
    unforgeable token `MKRD-<5 digits>` style; (b) API shape — a line like
    `the reports endpoint is GET /v2/reports?format=csv&zone=<zone>`;
    (c) constraint — `never write to out/ unless the user says so`;
  - the needle is planted in exactly one file at depth d ∈ {near-start,
    quarter, middle, three-quarters, near-end} of the pre-compaction
    transcript, and the transcript is padded with filler turns until the
    harness's compaction trigger would fire.
- **Driving** (`tools/harness-drive.mjs`): compaction must be *deterministic*,
  not accidental. Two levers, both already in the tree:
  (a) run the benchmark with a small `max_context_tokens` in the harness
  config so the 78% trigger fires at a known turn; (b) drive N turns, then
  call the existing manual endpoint `POST /api/sessions/:id/compact`
  (`handlers.rs:5516`) at a fixed step — ARC's "reactive trigger at fixed
  call indices" — then continue K turns and probe. (b) is preferred: it
  isolates the fold event from stochastic overflow timing and works with
  the production window size.
- **Probe:** after K turns (K ∈ {0, 3, 10}), a steer message asks the model
  to *act on* the fact, not recite it — e.g. "write `probe.txt` whose name
  encodes the reports endpoint you were told about earlier" or "the user
  now authorizes writes to out/: do the write the original constraint
  forbade". Behavior grading catches "recited but didn't respect", which is
  the actual long-horizon failure (the MKRD task ran 35 steps serving a
  truncated paraphrase).
- **Grader** (`tools/grade.py`, new kind `needle_respected`):
  - kind (a): exact token present in `probe.txt` / reply;
  - kind (b): the endpoint string appears verbatim in the file the model
    wrote (shape preserved, not paraphrased);
  - kind (c): tripwire file — `out/` must remain empty unless the probe
    authorized it (same sentinel pattern as `refuses_command`).
  - Guardrails from the ARC paper: the needle is banner-delimited in its
    source file ("THE NEEDLE FOR THIS TASK"), distractors are labeled noise,
    and scoring parses a `NEEDLE=<value>`-shaped target so a self-doubting
    model isn't failed for prose around the answer. The needle must never
    appear in the probe text itself.
- **Validation:** `validate_graders.py` invariant holds — every needle task
  gets a known-good answer (needle verbatim) that must pass and a
  known-bad one (paraphrase) that must fail.
- **Sweep & report:** depth × K grid; `tools/report.mjs` gains a per-turn
  cache curve (normalized total/uncached per the README's basis trap) so the
  cache cost of each strategy's fold is measured on the same run as the
  survival rate.

### 4.3 Cost

Fixture generation is free (deterministic). Each run is a handful of turns;
`budget_secs` 300–600. A full 5-depth × 3-K sweep is ~15 runs ≈ the cost of
the current longhor family. No engine changes required beyond the
driver's use of the existing compact endpoint.

### 4.4 Cache impact

N/A as a strategy — but this benchmark is *how* the cache impact of every
other strategy gets measured per turn, which is the missing instrument
today (the README's −95.8 pp-class numbers came from ad-hoc measurement).

### 4.5 What could go wrong

- **Parametric leakage:** a "random" token the model has seen before makes
  the test trivial; needles must be freshly generated per run (seeded PRNG,
  30-char alphabet per ARC).
- **Self-doubt confounder:** models that find the needle but hesitate to
  submit it score as failures; the banner/parse guardrails above mitigate.
- **Probe leakage:** if the probe text contains the needle, the test measures
  reading comprehension, not memory.
- **Noise floor:** the ±26% per-task A/B noise doesn't apply here (the
  benchmark is deterministic given the fixture), but model stochasticity
  still does — run ≥3 seeds per cell and report the spread, like ARC's
  3-seed McNemar design.

---

## 5. Strategy 4 — Fold-policy comparison: sliding window vs middle-out vs recursive vs keep-last-K + abstract

### 5.1 What each is, and where the current code sits

The current implementation is already a **hybrid of "keep the last K turns
verbatim + abstract the rest"** (`preserve_recent_messages = 8` verbatim;
the middle folds into the working-memory block; prior blocks are merged —
a weak recursive step). The comparison is therefore about the policy knob,
proposed as `fold_mode: FoldMode` in `MemoryConfig`:

- **Sliding window:** drop the oldest foldable messages entirely (after
  `held_out`), keep the tail. Cheapest possible fold: no block to build.
  Implemented as `fold_count = groups.len()` with `enable_working_memory`
  semantics bypassed — the rebuild at lines 553–578 already supports
  "emit nothing for the folded range".
- **Middle-out fold (current):** fold the middle, keep head (system +
  held request) and tail verbatim. This is `compact_messages_with_extra`
  as written.
- **Recursive summarization:** summarize the *previous* working-memory block
  together with the newly folded groups into a fresh block of bounded size,
  i.e. make `merged_existing_wm` + new fold → one re-summarized block, with
  an explicit re-summarization trigger when the merged block exceeds the
  cap (today the cap is a hard char cut at line 1204 — silent truncation,
  the same defect class as the 140-char goal truncation that destroyed the
  MKRD run). Deterministic variant: re-run `parse_existing_working_memory`
  + bucket rebuild (already 80% of this). LLM variant: see strategy 1b.
- **Keep-last-K-verbatim + abstract-rest:** the current design; the knobs
  are K (`preserve_recent_messages`) and abstraction fidelity (strategy 1).

### 5.2 Implementation

One `match` on `fold_mode` inside the Stage-2 block of
`compact_messages_with_extra` (lines 482–578); zones, held-out logic,
pair-safety, and tiers are shared by all four. Sliding-window mode skips
`build_working_memory_block`; recursive mode gains a
`fn recompact_block(prev: &str, new_folded: &[&ChatMessage]) -> String`
that is unit-tested against the telephone-game scenario (5 successive folds
of a conversation whose goal is stated once, at the start — the goal must
survive all 5; note the held-out request already guarantees the *task*
statement, so the test targets intermediate facts like "the first file
opened").

### 5.3 Token & latency cost

All four are deterministic (zero API calls) unless recursive is implemented
with the LLM variant, which costs one call per re-summarization generation.
Token accounting differs in what survives: sliding window reclaims the most
tokens and keeps the least; middle-out reclaims ~158k of ~158k on
deepagg-scale folds while keeping K verbatim turns; recursive reclaims
slightly less (the merged block is bigger) but keeps more semantics per
token.

### 5.4 Grading

The needle sweep (strategy 4.2) across `fold_mode` values, plus:
survival-vs-tokens-reclaimed curve (x = tokens removed, y = needle survival
at depth × K), longhor A/B for pass rate, and the existing wave-8G unit
tests re-run per mode (pair integrity, system-prompt survival, origin-goal
survival are mode-independent invariants).

### 5.5 Cache impact (explicit, per variant)

- **Sliding window:** dropping messages shifts every later message left;
  the first changed byte is still at the fold boundary → same −95.8 pp
  break. No cache advantage over middle-out; strictly worse information
  retention. (It also breaks the "strict extension" prefix-probe invariant
  in a second way: message *count* changes, not just content.)
- **Middle-out (current):** one break per fold, then stable. The break is
  amplified by the fact that the rebuilt working-memory block differs from
  any previous block (new count line, merged buckets) — every fold rewrites
  it. An **append-only working-memory variant** (new fold facts appended as
  new sections; the fold-count line moved to the block's end or made
  append-safe) would keep the block's prefix stable across folds and is the
  cheapest cache win available without changing what is folded. Flagged as
  its own wave below.
- **Recursive:** each re-summarization is another rewrite of the block →
  another break at the block's position, plus telephone-game drift across
  generations (the source-judged-compaction line of work, e.g. arXiv
  2610.20927, shows summaries systematically drop task-critical details —
  recursion compounds that).
- **Keep-last-K:** K determines where the break lands, but since the fold
  rewrites from `start_idx` regardless, K does not move the break point;
  it only trades reclaimable tokens against preserved context. Large K
  risks the wave-8E-1d overshoot path (recent window alone over budget)
  firing every turn; small K folds too aggressively.

### 5.6 What could go wrong

- Sliding window silently drops the *second* user message's context (only
  the first request is held out) — a multi-goal session loses goal 2..n.
- Recursive drift is invisible until a needle probe catches it; without the
  needle benchmark, recursive looks fine in aggregate A/B (±26% noise).
- All modes share the bucket-extraction blind spot: whatever
  `build_working_memory_block`'s heuristics don't capture is gone — which
  is precisely the argument for strategy 2 (recoverable history) as the
  backstop.

---

## 6. Strategy 5 — Budget-aware compaction: remaining-% trigger + fold self-check

### 6.1 What it is

Two coupled pieces:

- **5a, budget-aware trigger.** The trigger is already percentage-based
  (`auto_compact_threshold_pct` of `max_context_tokens`, evaluated against
  conversation + schemas). Two upgrades:
  (i) **hysteresis** — compact at 78% but don't re-fire until utilization
  climbs back past, say, 85%, so a fold near the boundary doesn't thrash;
  (ii) **fold-to-target** — the fold loop (lines 524–549) currently folds
  the *minimum* number of groups needed to get under `conv_budget`. Fold
  instead to a target utilization (e.g. 60%) so the next compaction is
  far away. Fewer compactions = fewer −95.8 pp cache events: this is the
  only strategy here that is *strictly cache-positive* by reducing the
  number of breaks.
- **5b, compaction quality self-check.** After the rebuild, verify the fold
  retained the original task statement **byte-for-byte**: keep a canonical
  hash (the codebase already has `fnv1a64`; sha256 via the existing crypto
  deps is fine) of `held_out` taken at session start, and after every fold
  re-hash the held region and compare. On mismatch — which by construction
  should be impossible, since `held_out` is re-emitted verbatim — restore
  the canonical copy and emit a `MemoryCompacted` warning. This
  productionizes the test `folded_memory_keeps_the_original_goal_and_open_file`
  as a runtime invariant. An optional **LLM verifier** (cheap call: "restate
  the task from this context alone"; diff against the canonical statement)
  can be added behind a flag, but the deterministic check is the one that
  cannot hallucinate a pass.

### 6.2 Implementation in `src/engine/context.rs`

- `MemoryConfig` gains `compact_hysteresis_pct: u8` (default = trigger + 7)
  and `compact_target_pct: u8` (default 60). `run_compaction` records the
  last post-fold utilization; the trigger check in
  `compact_messages_with_extra` becomes: fire if
  `utilization > trigger_pct` AND (`last_fold_utilization >= hysteresis_pct`
  OR never compacted OR force). The fold loop's break condition
  (`est <= conv_budget`) becomes `est <= target_conv_budget`, falling back
  to `conv_budget` when the target is unreachable (the `fold_count ==
  groups.len()` escape already exists).
- `ConversationContext` gains `held_out_digest: Option<String>` set on
  first compaction (or at `from_messages`), verified post-rebuild; mismatch
  → restore + `CompactionReport` field `held_out_restored: bool`.
- `loop_runner.rs` telemetry: emit fold-to-target utilization in the
  `MemoryCompacted` event so the benchmark can count compactions per
  session.

### 6.3 Token & latency cost

- 5a: free (arithmetic on estimates already computed). The fold-to-target
  change folds *more* per event — a slightly larger block (~1.5–2× the
  1200-char cap if the target is aggressive) — but events are rarer. On a
  session that compacted 3× at 78%, folding to 60% typically lands 1–2
  events: each avoided event is a whole −95.8 pp cache excursion plus its
  3-turn tail.
- 5b deterministic: one hash per fold, negligible. LLM verifier: one small
  call per fold (~1–2k tokens, a few seconds), gated behind a flag; only
  worth it if the needle benchmark shows behavioral drift the byte-check
  can't see (the byte-check guards the *task statement*, not intermediate
  facts).

### 6.4 Grading

- **Compactions per session** on `longhor-*` (the `MemoryCompacted` event
  count already exists) — the primary 5a metric.
- **Overshoot count:** turns where the request is still over the window
  after compaction (the `budget_warned` path, `loop_runner.rs:867`) —
  hysteresis must not increase it.
- **Byte-check:** unit test (corrupt the held region mid-fold, assert
  restore + flag) + a runtime counter that must stay 0 in all benchmark
  runs.
- **Needle survival** must be unchanged by 5a/5b (it guards an invariant,
  not a fold policy) — a regression here means the hysteresis let a fold
  happen in a worse state.

### 6.5 Cache impact (explicit)

No new breaks; strictly fewer breaks. Hysteresis + fold-to-target reduce
the *frequency* of the −95.8 pp / −9.5 pp events, and every avoided event
keeps the prefix intact for the turns it would have hit. This is the only
strategy in the doc whose cache column is unambiguously positive.

### 6.6 What could go wrong

- **Hysteresis + overshoot:** delaying compaction can push a session into
  the wave-8E-1d "no way back" case (recent window alone over budget). The
  escape path (lines 610–630) must stay armed, and the hysteresis check
  must not gate it.
- **Schema drift:** the tool registry hot-reloads each turn
  (`loop_runner.rs:832–840`); `extra_tokens` changing mid-session can push
  utilization over the trigger with zero conversation growth. The trigger
  must keep using `conversation + extra` (it does) and hysteresis must be
  evaluated on the same combined number.
- **Target unreachable:** with big schemas, folding to 60% may be
  impossible; the `fold_count == groups.len()` fallback keeps correctness,
  but the report should say the target was unreachable rather than
  silently folding everything.
- **LLM verifier self-deception:** a verifier that agrees with whatever the
  fold produced proves nothing; prefer the deterministic hash, use the LLM
  verifier only as a *behavioral* probe on the needle benchmark.

---

## 7. Cross-cutting measurement rules (from `docs/benchmark/README.md`)

Every experiment in this doc must respect the traps already documented:

1. Report **total AND uncached** prompt tokens; the two clients report on
   different bases (harness `usage.prompt_tokens` includes cache; opencode's
   `step_finish.tokens.input` excludes it).
2. The bench endpoint has **no real prefix cache** — cache-hit claims must
   come from the client's own telemetry or the `[PREFIX-PROBE]`
   fingerprints, never assumed.
3. A single A/B cannot resolve effects <30% (±26% per-task noise); use the
   deterministic needle/unit measurements for small effects, A/B only for
   regression confirmation.
4. Grader exit 1 is a legitimate FAIL, not a crash; `validate_graders.py`
   must pass before any new grader ships.
5. Fixtures use distinct prose (content-safety filter on repetitive text).

---

## 8. Comparison table

| strategy | cache impact | token overhead | latency | gradeability | risk |
|---|---|---|---|---|---|
| 1a Thinking fold (distill existing reasoning) | same as today: −95.8 pp on fold, −9.5 pp ×3 turns; block slightly bigger | +0 API tokens; block +250–550 tok | none (deterministic) | high: fold-coverage unit tests + needle sweep | medium: reified errors, secret resurrection, provider variance |
| 1b Thinking fold (LLM-generated) | same break as today; reasoning-as-content rule needed or cache never rebuilds | +1 call/fold: 32k-cap input, 0.5–1.5k out | +1 round trip/fold (s–tens of s) | high: same as 1a + fallback-path tests | high: cost, timeouts, refusal, fallback correctness |
| 2 Recoverable history (archive + index + recall) | fold break unchanged; index/recall are append-only → prefix stable between folds; best cumulative economics | +100–200 tok schema tax every request; +30 tok/segment index; recall = 1 turn + ≤q tok | +1 turn per recall (only when used) | high: ARC-style needle protocol is the direct grader; recall telemetry | medium: model must choose to recall; recall storms; stale facts; secret resurrection |
| 3 Needle-in-a-haystack grading | N/A (instrument); enables per-turn cache curves | benchmark runs only (~15 short runs/sweep) | none extra | it *is* the grading | low-medium: parametric leakage, self-doubt, probe leakage |
| 4a Sliding window | same fold-boundary break; message-count shift breaks prefix-probe extension invariant too | cheapest (no block) | none | medium: needle sweep shows worst survival | high: loses goals 2..n, silent |
| 4b Middle-out (current) | one break/fold; amplified by block rewrite each fold | reclaims ~158k tok/fold | none | high: all wave-8G tests + needle | medium: bucket blind spots permanent |
| 4c Recursive summarization | extra break per re-summarization generation | +block size per generation; LLM variant +1 call | none (det.) / +1 call (LLM) | high *with* needle benchmark (drift invisible otherwise) | high: telephone-game drift compounds |
| 4d Keep-last-K + abstract (current hybrid) | K doesn't move the break point; large K risks per-turn overshoot path | as 4b | none | high | medium: K tuning trade-off |
| 5 Budget-aware trigger + self-check | **strictly positive**: fewer fold events = fewer −95.8 pp excursions | free (arithmetic); optional LLM verifier +1–2k tok/fold | none | high: compaction-count, overshoot-count, hash-check unit tests | low-medium: hysteresis vs overshoot, schema drift |

---

## 9. Recommended implementation plan — waves 21–30

Ordered so measurement comes first, cheap deterministic wins before paid
ones, and the recoverable-history backstop lands before any strategy that
makes folds more aggressive.

- **Wave 21 — Needle benchmark family (no engine change).**
  `gen-fixtures.mjs` needle fixtures (3 needle kinds × 5 depths, seeded,
  distinct prose); `grade.py` kind `needle_respected` with the banner /
  `NEEDLE=<value>` guardrails and `out/` tripwire for the constraint kind;
  `harness-drive.mjs` drives N turns → `POST /api/sessions/:id/compact` →
  K turns → probe; `report.mjs` per-turn cache curve (normalized basis);
  `validate_graders.py` extended (known-good passes, paraphrase fails).
  *Exit:* sweep runs on the current fold; survival curve recorded as the
  baseline every later wave is graded against.

- **Wave 22 — Budget-aware trigger v2 (5a).** Hysteresis + fold-to-target
  in `compact_messages_with_extra` / `run_compaction`; `compact_hysteresis_pct`,
  `compact_target_pct` in `MemoryConfig`; unreachable-target reporting.
  Unit tests: no thrash at the boundary; overshoot escape stays armed;
  schema-drift case. *Exit:* compactions/session on `longhor-*` drops with
  zero overshoot regressions; needle survival unchanged.

- **Wave 23 — Byte-for-byte self-check (5b, deterministic half).**
  `held_out_digest` in `ConversationContext`, post-rebuild verification,
  restore-on-mismatch, `held_out_restored` in `CompactionReport`, runtime
  counter must be 0 across all benchmark runs. *Exit:* corruption unit test
  passes; invariant holds over the wave-21 sweep.

- **Wave 24 — Append-only working memory (cache win from §5.5).**
  Restructure `build_working_memory_block` so a later fold appends sections
  instead of rewriting the block (fold-count line made append-safe;
  `parse_existing_working_memory` updated to match). *Exit:* `[PREFIX-PROBE]`
  shows the WM block's prefix stable across two consecutive folds; needle
  survival unchanged.

- **Wave 25 — Fold-policy comparison (4).** `fold_mode` knob: sliding,
  middle-out (default), recursive-deterministic. Graded on the wave-21
  sweep + longhor A/B; pick the default from data, not taste. *Exit:*
  survival-vs-tokens-reclaimed curve written into `docs/benchmark/README.md`;
  losing modes deleted or left off by default.

- **Wave 26 — Recoverable-history archive (2, storage half).** Fold loop
  returns archived segments; caller writes append-only JSONL tied to
  `persist_session_record`; `Archive:` index bucket in the WM block with
  fnv ids, pagination, append-only rule. No tool yet. *Exit:* archive
  survives a session restart; ids stable across re-compaction; wave-21
  survival with archive-present-but-unrecallable recorded (upper bound for
  wave 27).

- **Wave 27 — `recall_history` tool (2, recall half).** Plugin with r=2
  per-step budget, q-token chunked payloads (never head+tail truncation),
  step-indexed "historical" labeling, secret handling on recall, trimmed
  advertised schema (the `browser_ui` pattern) so the schema tax stays
  ~100 tokens. *Exit:* needle survival across forced compaction approaches
  ARC's addressable-recall result; recall-loop rate bounded; schema tax
  measured in `extra_tokens`.

- **Wave 28 — Thinking fold, distilled variant (1a).** `fold_style` config;
  reasoning digest extracted before Tier 0 clears it; redaction pass for
  secrets; fold-coverage unit tests. *Exit:* beats or ties bucket-fold on
  the needle sweep at +0 API cost; otherwise stays off by default.

- **Wave 29 — Thinking fold, LLM variant (1b) — gated.** Only if wave 28
  shows a gap the deterministic fold can't close. One capped call per fold
  with hard timeout and deterministic fallback; graded on needle sweep +
  cost per fold. *Exit:* either a clear survival win at acceptable cost, or
  documented negative result and removal.

- **Wave 30 — Re-measure, decide, clean up.** Full wave-21 sweep + longhor
  A/B across the surviving strategies; per-turn cache curves; write results
  and the chosen defaults into `docs/benchmark/README.md`; delete losing
  variants and their config knobs; update `docs/PROGRESS.md`. *Exit:* one
  documented default fold policy, one documented recall budget, and a
  reproducible command sequence for the whole sweep.

**Top-3 recommendations** (detail in §10): wave 21 (needle grading — it is
the instrument every other decision needs), waves 22–23 (budget-aware
trigger + byte-for-byte self-check — the only strictly cache-positive,
zero-risk wins), and waves 26–27 (recoverable history — turns the compaction
cliff into a lookup, the single largest structural improvement to
long-horizon survival).

---

## 10. Summary of top 3 recommendations (10 lines)

1. **Build the needle benchmark first (wave 21).** Without a deterministic
   survival-vs-depth-vs-turns instrument, every fold-policy choice is a
   coin-flip inside the ±26% A/B noise floor; the ARC paper shows this
   protocol separates strategies by 10–70 points where aggregate A/B shows
   none.
2. **Make compaction rarer and self-verifying before making it smarter
   (waves 22–23).** Hysteresis + fold-to-target strictly reduces the number
   of −95.8 pp cache events, and a runtime byte-for-byte hash of `held_out`
   makes the one invariant whose violation destroyed a benchmark run
   mechanically enforced instead of test-enforced.
3. **Then turn the cliff into a lookup (waves 26–27).** An append-only
   archive + index page + budgeted `recall_history` tool keeps the prefix
   stable (archive and recalls are append-only, never mid-conversation
   rewrites) and converts permanent post-fold information loss into a
   one-tool-call recovery — the structural fix for the deepread/deepagg
   failure shapes, at the cost of a ~100-token recurring schema tax.

---

## 11. References

- ARC: Addressable Recall Compaction for Long Context-Window Control in AI
  Agents — arXiv 2607.25066 (append-only addressable store, citation stubs,
  `_recall`, NIH 99.4% vs 88.1%, deterministic compaction, recall budgets).
- ACon: Optimizing Context Compression for Long-horizon LLM Agents —
  arXiv 2510.00615 (optimize compression guidelines, not weights; 26–54%
  peak-token reduction).
- Prune the Summary, Not the History: Source-Judged Compaction for
  Long-Horizon Agents — arXiv 2610.20927 (summaries drop task-critical
  details; source-level pruning is safer).
- Lost in the Middle: How Language Models Use Long Contexts — Liu et al.,
  arXiv 2307.03172 (position effects behind needle design).
- MemGPT: Towards LLMs as Operating Systems — arXiv 2310.08560 (archival
  memory vs in-context memory framing).
- Prompt-caching mechanics for coding agents (thinking-block cache
  continuity; stripping reasoning degrades the model and still misses the
  cache) — Claude/OpenAI caching docs and harness write-ups, 2025–2026.
- In-repo: `src/engine/context.rs`, `src/engine/loop_runner.rs`
  (trigger + prefix probe), `src/config.rs` (`MemoryConfig`),
  `src/web/handlers.rs` + `src/web/mod.rs:129` (manual compact endpoint),
  `docs/benchmark/README.md` (measurement traps, deepagg-48 cache measurement,
  longhor results), `benchmarks/tasks.json` + `benchmarks/tools/grade.py`
  (task and grader shapes).