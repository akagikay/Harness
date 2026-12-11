# DeepSWE benchmark setup

[DeepSWE](https://github.com/datacurve-ai/deep-swe) (Datacurve, Apache-2.0) is a
113-task benchmark across 91 repositories in TypeScript, Go, Python, JavaScript
and Rust. Tasks are Harbor-format: `task.toml`, `instruction.md`, a Docker
environment, a `tests/` verifier that runs in a **separate container** and
reports `reward.json` / `ctrf.json`. No ground-truth leaks to the agent; the
verifier only sees the agent's patch. It is the benchmark the open-weight
leaderboard uses, and it is the closest public analogue to "hard, realistic
software tasks that models were not trained on".

## State of this workspace (2026-12-11)

| Step | Status |
|---|---|
| Docker daemon | Running (Docker Desktop, v29.x) |
| `deep-swe` clone | `C:\Users\Akagikay\Desktop\deep-swe` (NOT vendored into this repo) |
| `pier` runner | `0.3.1` installed via `uv tool install datacurve-pier` |
| Oracle (no-model) smoke run | **Passes** — task `abs-module-cache-flags`, reward 1.0, F2P 1.0 (logs in `target/pier-smoke3.log`, artifacts under `target/pier-jobs/`) |
| OpenCode agent on the endpoint | Not run yet (needs API key + model id; see below) |
| Our harness as a Pier agent | Not built yet (see "Our harness" below) |

### The CRLF trap (read first)

This repo clone must be checked out with LF endings. Git's
`core.autocrlf=true` rewrites every line ending and every `tests/test.sh`
then fails inside the container with `cannot execute: required file not
found` (the shebang becomes `#!/bin/bash\r`). `git config --global
core.autocrlf false` fixes it; re-clone if you see it.

## Model endpoint

The endpoint serves a single model today (`GET /v1/models` returns
`qwen4-35b-a3b`, a Qwen4 35B A3B MoE):

```
base_url = https://api.schizodev.com/v1
api_key  = $SCHZODEV_KEY          # never commit; read from environment
model    = qwen4-35b-a3b
```

## Running (when enabled)

From the `deep-swe` directory. Everything below spends real API tokens; the
user must opt in to the run.

Baseline (reference solution, free, no model):

```powershell
p --version   # 0.3.1+
p run -p tasks/abs-module-cache-flags --agent oracle --job-name oracle-smoke -y --jobs-dir target\pier-jobs
```

OpenCode baseline on the shared endpoint (API cost applies):

```powershell
$env:OPENAI_BASE_URL = "https://api.schizodev.com/v1"
$env:OPENAI_API_KEY  = $env:SCHZODEV_KEY
p run -p tasks -n 10 --sample-seed 0 `
  --agent opencode --model openai/qwen4-35b-a3b `
  --job-name oc-smoke-10 -y --jobs-dir target\pier-jobs
```

(pass `--agent opencode` additional kwargs with `--ak ...` if a specific
opencode version is required)

### Subsetting

`--n-tasks N` + `--sample-seed 0` gives a reproducible random subset;
`--include-task-name` / `--exclude-task-name` filter explicitly. Full runs
are 113 tasks; every trial boots a fresh container and a verifier container,
so wall time and cost add up. Always smoke-run with `--agent oracle` first —
it catches broken environments for free.

## Our harness

To put Harness on the same footing we need either:

1. **A Pier custom agent** (`--agent-import-path module:Class`) that launches
   the harness headlessly inside the task container and parses a trajectory,
   or
2. **A headless one-shot mode** in `harness` itself (e.g. `harness run
   --prompt-file …`) that exits non-zero/zero and prints a machine-readable
   result. This is the more reusable change and also useful for CI and
   `harness-client` scripting.

Until then the benchmark lane is demonstrated with OpenCode + oracle only.
When (2) lands, the adapter becomes a thin shell: build the Linux binary,
copy it into the container, run it, archive the logs.

## Costs & caveats

- Each task = one isolated Linux container + verifier container, ~2 vCPU /
  8 GB / 20 GB disk requested per task.
- Images are pulled from `public.ecr.aws` (task-pinned `docker_image`);
  the full 113-task image set is many GB of download.
- Verifier is `no-network`; the agent runs with agent network per task.toml.
- `jobs/` is gitignored; artifacts stay in `target/` locally.
- DeepSWE scores are only comparable on the same model + subset + seed.
