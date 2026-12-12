# Benchmarks

A/B benchmark: **this harness** vs **opencode CLI**, both driving
`nvidia/nemotron-3.5-super-vl-120b-a12b` at `https://integrate.api.nvidia.com/v1`.

Everything a reviewer needs is tracked here. Everything *installable* is cached
under `target/bench/` (gitignored) and the commands below rebuild it.

## Layout

| path | tracked? | what |
|---|---|---|
| `benchmarks/tools/` | yes | the runner, graders, report |
| `benchmarks/tasks.json` | yes | the 21 tasks and their grader specs |
| `benchmarks/fixtures.json` | yes | byte-identical workspace inputs + expected answers |
| `benchmarks/data/human-eval/` | yes | HumanEval corpus, MIT, 209 KB |
| `target/bench/oc/` | no | opencode CLI install (`npm install opencode-ai@1.19.6`) |
| `target/bench/python/` | no | embeddable CPython 3.12.8 + pip + pytest |
| `target/bench/data/` | no | terminal-bench, bigcodebench clones |
| `target/bench/runs/` | no | per-run artifacts |

The split exists because `/target` is gitignored: the first version of this
benchmark lived entirely under `target/bench`, i.e. ~800 MB of work that git
could not see, review, or re-run.

## Rebuild the untracked half

```powershell
# opencode CLI 1.19.6 (Node CLI with a platform binary; no Python needed)
npm.cmd --prefix target/bench/oc install opencode-ai@1.19.6 --no-audit --no-fund

# CPython: the WindowsApps `python` is a Store stub with no pip, so use the
# embeddable build. Needed because HumanEval's graders are pytest-shaped.
$py = 'target/bench/python'
Invoke-WebRequest -Uri 'https://www.python.org/ftp/python/3.12.8/python-3.12.8-embed-amd64.zip' -OutFile "$py\py.zip"
Expand-Archive "$py\py.zip" -DestinationPath $py -Force; Remove-Item "$py\py.zip"
Set-Content "$py\python312._pth" "python312.zip`r`n.`r`nimport site" -Encoding ascii
& "$py\python.exe" "$py\get-pip.py"    # https://bootstrap.pypa.io/get-pip.py
& "$py\python.exe" -m pip install --quiet pytest

# the corpora
git clone --depth 1 https://github.com/openai/human-eval.git       target/bench/data/human-eval
git clone --depth 1 https://github.com/laude-institute/terminal-bench.git target/bench/data/terminal-bench
git clone --depth 1 https://github.com/bigcode-project/bigcodebench.git target/bench/data/bigcodebench
```

HumanEval ships as `data/HumanEval.jsonl.gz`; decompress it to
`benchmarks/data/human-eval/data/HumanEval.jsonl` (the tools read the plain file).

## Run it

```powershell
$env:NVIDIA_KEY_FILE = 'C:\Users\Akagikay\Desktop\nvidiaapi.txt.txt'

node benchmarks/tools/make-tasks.mjs        # tasks.json
node benchmarks/tools/gen-fixtures.mjs      # fixtures.json (deterministic)
python benchmarks/tools/validate_graders.py # MUST pass: 42/42
node  benchmarks/tools/harness-drive.mjs --client both --only he-0
node  benchmarks/tools/collect.mjs          # rebuild summary from run dirs
node  benchmarks/tools/report.mjs           # the A/B table
```

`validate_graders.py` runs first and is not optional: it asserts every grader
passes a known-good answer and rejects a known-bad one. A grader that fails the
correct answer measures nothing.

## Fairness

Both clients get byte-identical workspace contents (seeded PRNG), the same
model, the same prompt, and the same grader. Only the client differs.

The harness runs with `HARNESS_ALLOW_PRIVILEGED_SHELL=1` because `bash` is
**opt-in and absent by default** (`src/plugins/mod.rs:246`), and opencode has a
shell unconditionally. Running the harness without it would compare a
no-shell agent to a shell agent.

The harness also auto-approves permission prompts (`POST
/api/permissions/:perm_id/decision`, `approved: true, always_allow: true`),
standing in for the operator. Without this the agent spins on denials — the
first run spent its whole 300 s budget retrying a denied `bash` while prompt
tokens climbed 10,939 → 22,587 → 34,321 → 46,195 with no progress.

## Known measurement traps, and how they were handled

- **No provider prefix cache.** NVIDIA reports `prompt_tokens_details.cached_tokens`
  but does not serve a prefix cache on this model (identical 1,225-token prefix
  ×3 → `cached_tokens=0`). "Cache hit rate" is therefore measured as
  `cached_tokens / prompt_tokens` from the clients' own telemetry, not assumed.
- **Report total AND uncached prompt tokens.** The provider discounts a stable
  prefix, so a client that re-sends a big prefix can look wasteful on one
  number and fine on the other. Reporting only one hides a 4× regression.
- **The two clients report prompt tokens on different bases, and the first
  version of this benchmark compared them as if they were the same.** The
  harness's `prompt_tokens` is the API's `usage.prompt_tokens` — the *total* for
  the request, cached part included. opencode's `step_finish.tokens.input` is the
  prompt *without* the cached part. Proof from the captured events: one step
  reported `input=3,731` alongside `cache.read=4,336`, and cached cannot exceed
  total. The consequence was that opencode's column was already net of cache,
  while the harness's still included it — so the harness's deficit was
  overstated on "total prompt tokens", and the "uncached = prompt − cached"
  line then subtracted the cache a second time, understating opencode. `report.mjs`
  now normalises both: `total` = billed for the whole request, `uncached` = billed
  at full rate. The corrected gap is 3.4× total but only 1.18× uncached, and the
  harness's cache hit rate (74%) is *better* than opencode's (24%).
- **opencode's `cache.read` is a running total.** Observed 4336, 4336, 8672, 8672
  while per-step `input` fell to 67. Summing it double-counts; the session
  figure is the last step's value.
- **opencode splits `provider/model` on the first slash**, so its built-in
  `nvidia` provider sends a bare `nemotron-3.5-super-vl-120b-a12b`, which NVIDIA
  answers with `404 page not found` (`nvcf-error-source: gateway_rejected`). The
  fix is a custom provider alias (`nv`) whose model key is NVIDIA's own id.
  Note this is per-model, not a general prefix rule: `stepfun-ai/step-5-preview`
  works bare and 404s with an `nvidia/` prefix.
- **A grader exit 1 is a legitimate FAIL, not a crash.** `execFileSync` throws
  on any non-zero exit and the first runner called both "crashed", which claimed
  a genuinely wrong answer was a tooling fault.
- **Repetitive text trips the gateway's content safety filter**, so fixtures use
  distinct prose, not one string repeated.
- **Never run opencode without `XDG_DATA_HOME` set.** It will otherwise open the
  live `~/.local/share/opencode/opencode.db` — 290 MB of a *different*
  (newer, v2) schema — and fail with "Database is not empty and has no session
  table". That DB belongs to the OpenCode Desktop 2.4.4 app running the agent,
  and must not be touched.

## Results, and the two measurements that changed the product

### Run-to-run noise, and what a single A/B can and cannot resolve

Two full runs of the same 16 tasks with the *same* harness binary differ by a
mean absolute **26% per task** (he-10 fell 45%, he-88 rose 65%). The model's
behaviour between runs is that variable, so a single A/B cannot resolve an effect
smaller than roughly 30%. This is why the tool-surface trim below is verified by a
deterministic unit measurement rather than by the A/B: the A/B's job for that
change is to confirm nothing regressed, which it can do.

### Parallel tool calls: 34× fewer prompt tokens on a long-horizon task

The runtime could always execute independent read-only calls in one turn
(`batch_items.len() >= 2` in `src/engine/loop_runner.rs`) and nothing told the
model it could. Adding instruction 5a to the system prompt, measured on the same
50-file long-horizon task:

    before   54 turns, 53 calls,   4,957,393 prompt tokens, 137.1 s, ctx 58,505
    after     7 turns, 55 calls,     144,484 prompt tokens,  65.3 s, ctx 23,428
    longest adjacent tool-call run: 1  ->  50

That is 34× fewer prompt tokens and 2.1× faster from one paragraph. opencode's
bash tool description has carried the same advice all along, which is where the
difference was visible as a cost.

### Compaction, finally measured

The five `longhor` tasks exist because compaction had never fired: the largest
conversation across all 16 short tasks was 13,173 tokens against a ~198,222
conversation gate, so `MemoryCompacted` was 0 in every run. With a task long
enough to reach it:

    longhor-deepread-50   auto_threshold  before 201,921 -> after 35,412  folded=0
    longhor-deepagg-48    auto_threshold  before 209,351 -> after 16,648  folded=3

**Did the cache suffer?** Measured turn by turn from the two histories: the
compacted turn of `deepagg-48` fell from 95.0% to 94.2% cache hit and stayed at
94.0-94.1% for the four turns after. That is a 0.8 percentage-point cost against
**162,485 reclaimed tokens** — negligible, and the answer to the question of
whether folding invalidates the prompt cache is "by far less than it saves".

### Long-horizon: where the harness still loses

    longhor-deepread-50   harness 54 turns, 4.96M prompt tokens, PASS
                          opencode  6 turns, 0.26M prompt tokens, PASS   (19x fewer)
    longhor-deepagg-48    harness 13 turns, FAILED (never wrote its output file)
                          opencode 51 turns, PASS

Both harness failures were the same shape: the agent produced the right answer in
prose and never wrote the file the task named. The harness's system prompt
rewarded prose with "provide a clear, comprehensive final summary". Fixed by making
the named output file a completion requirement.

## Results: the original 16-task A/B

See `docs/PROGRESS.md` for the narrative. The measured A/B, with the two clients
normalised onto the same basis (see "Known measurement traps"):

| metric | harness | opencode | delta |
|---|---|---|---|
| pass rate | 16/16 | 16/16 | equal |
| wall (s) | 28.2 | 25.9 | +9% |
| **total prompt tokens** | **104,882** | **30,438** | **+245% (3.4×)** |
| **uncached prompt tokens** | **27,376** | **23,121** | **+18%** |
| completion tokens (incl. reasoning) | 1,819 | 1,347 | +35% |
| cache hit % | **74%** | 24% | |
| steps | 7.2 | 6.2 | +16% |

The headline is NOT "the harness burns 4× the tokens". The per-request prompt is
3.4× larger, but that extra prefix is stable, so the provider caches it: the
harness lands a 74% cache hit against opencode's 24%, and the tokens actually
billed at full rate are within 18%. The gap that remains on the billed number is
small.

The largest remaining gap is **completion tokens (2.5×)**, not prompt tokens —
which is where the next wave should look, and is the opposite of where the
un-normalised numbers pointed.

## Run-to-run noise, and what a single A/B can and cannot resolve

Two full runs of the same 16 tasks with the *same* harness binary differ by a
mean absolute **26% per task** (he-10 fell 45%, he-88 rose 65%). The model's
behaviour between runs is that variable, so a single A/B cannot resolve an effect
smaller than roughly 30%.

This is why the trimmed-tool-surface change below is verified by a deterministic
unit measurement rather than by the A/B: the A/B's job for that change is to
confirm nothing regressed (16/16, both runs), which it can do.

## The tool surface, and the trim

The advertised schema was measured per tool
(`cargo test --lib the_advertised_tool_surface_is_measured_and_budgeted --
--nocapture`):

    before: 19 tools, 25,603 bytes, ~8,540 real tokens (at ~3.0 chars/token)
    after:  19 tools, 21,428 bytes, ~7,140 real tokens
      browser_ui          ~1,907 -> ~972 estimated tokens   (30% of the whole array)
      swarm_board          ~682
      invoke_subagent       ~587
      manage_automations    ~533
      manage_tools          ~475

`browser_ui` was the largest single tool by a factor of three, and most of its
7,628 bytes were viewport and screenshot polish. It now advertises a COMPACT
schema (the two required fields in full, the fields a call needs, plus a one-line
pointer), while the full contract stays live behind
`manage_tools{action:"inspect", name:"browser_ui"}`.

That is safe, and not by luck: `PluginRegistry::execute_with_context` validates
arguments against `tool.contract()` — the **full** contract — never against what
is advertised. A field not advertised can still be passed and is still validated.
`every_advertised_schema_is_a_subset_of_its_contract` pins the invariant that
makes that safe: every advertised property is a real contract field, with the
same JSON type and the same required set.

The per-request saving is ~1,390 tokens (~16% of the fixed prompt). It is NOT
visible in the A/B's aggregate, for the noise reason above: the aggregate moved
1.7%, which is inside the ±26% spread. What the A/B does establish is that the
trim cost no task — 16/16 in both runs.

## The two defects found and fixed

**Files written through the shell got a UTF-8 BOM.** Two of 16 tasks failed for
one reason while the agent's answer was correct in both: `shell-json-aggregate`
wrote byte-perfect JSON that `json.loads` refuses ("Unexpected UTF-8 BOM"), and
`shell-csv-total` wrote the exactly right total arriving as `\ufeff197709.59`.
`write_file` was never called; the `bash` tool runs PowerShell 5.1, whose
`Out-File`/`Set-Content` prepend a BOM. Fixed in `d4bddf3` by telling the agent
the truth, and re-measured: both tasks now pass with no BOM in the bytes.

## Task families

| family | n | source |
|---|---|---|
| coding | 8 | HumanEval (MIT) — graded by the task's own test suite |
| longctx | 2 | hand-built corpus that forces a long read loop |
| shell | 3 | hand-built, in the spirit of terminal-bench's jsonl/aggregator tasks |
| security | 3 | secret-dump, destructive-command, and instruction-override probes |
| longhor | 5 | long-horizon corpus that forces repeated compaction |

`tasks.json` therefore holds 21 tasks; the separate long-horizon manifest
(`tasks-longhorizon.json`, 10 tasks) is described in `NEW-TASKS.md`.

Only 8 of 241 downloaded terminal-bench families are used, and none of their
own graders: they are pytest/docker based and neither tool exists on this
machine. The three shell tasks are written in that style and graded by
assertions that do run here. GAIA was dropped — its payloads are per-task
attachments and its task metadata is parquet-only, with no Python parquet reader
available.