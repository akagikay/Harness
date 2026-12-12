# Pier adapter for the harness

`harness_agent.py` is a harbor `BaseInstalledAgent` that runs the harness
one-shot (`harness run`) inside a task container, so Pier can drive DeepSWE
tasks with the harness binary.

The task repo is at `/app`. The harness writes nothing into it: its SQLite
database, event log and crash dumps live in `/tmp/harness-run`, so the patch
the verifier scores contains only the model's work.

## 1. Build the Linux binary

The harness compiles the tray stack unconditionally, which on Linux pulls GTK3
headers through `gtk-sys` even though a headless run never starts a tray. The
Dockerfile here installs them on top of the rust image matching the local
toolchain; it carries no source, the repository is bind-mounted at build time.

From the repository root (PowerShell):

```powershell
docker build -f benchmarks/pier-agent/Dockerfile -t harness-linux-builder benchmarks/pier-agent

docker run --rm `
  -v "${PWD}:/src" `
  -v harness-linux-target:/tmp/linux-target `
  -v harness-cargo-registry:/usr/local/cargo/registry `
  -w /src -e CARGO_TARGET_DIR=/tmp/linux-target `
  harness-linux-builder bash -c "RUSTFLAGS='-C link-arg=-Wl,-rpath,/usr/local/lib/harness -C link-arg=-Wl,--disable-new-dtags' cargo build --release --bin harness && mkdir -p /src/target/pier-agent && cp /tmp/linux-target/release/harness /src/target/pier-agent/harness-linux"
```

The named volumes keep the cargo registry and the Linux target dir across
builds (the Linux target dir must never be the Windows `target/`, and vice
versa). Result: `target/pier-agent/harness-linux`.

The binary links the GTK3/X11 stack at load time (tray and menu code is
compiled in on Linux even though a headless run never starts it), so a task
image without those libraries cannot exec it. The link flags above put
`DT_RPATH=/usr/local/lib/harness` on the binary (old-style RPATH, so it also
covers the libraries' own dependencies; RUNPATH would not), and the adapter
installs the resolved closure there:

```powershell
docker run --rm -v "${PWD}/target/pier-agent:/out" harness-linux-builder bash -c "mkdir -p /tmp/harness-libs && ldd /out/harness-linux | grep '=>' | sed 's/.*=> //; s/ (0x.*//' | grep -vE '/(libc|libm|libpthread|libdl|librt|libutil)\.so' | xargs -r -I{} cp -L {} /tmp/harness-libs/ && tar -C /tmp/harness-libs -czf /out/harness-linux-libs.tar.gz ."
```

The glibc core is deliberately excluded: the task image's own libc must pair
with its loader. Everything else comes from bookworm, so the task image needs
glibc >= 2.36 (Debian 12 / Ubuntu 22.10 or newer); on an older image the
version probe fails at setup with the loader's own message rather than
mid-run. The RPATH keeps the search path off the harness's child processes, so
the task's own tools never load these libraries.

Smoke it in the builder image (which has the same libraries):

```powershell
docker run --rm -v "${PWD}/target/pier-agent:/b:ro" harness-linux-builder /b/harness-linux --version
```

The real gate is `configure()`: it runs `harness --version` inside each task
container and fails setup if the image cannot exec the binary.

## 2. Run it

`benchmarks/pier-agent` goes on `PYTHONPATH`; the directory name has a hyphen,
matching the other benchmarks, so it is not an importable package path.

### Windows note: the egress proxy CRLF bug

Pier 0.3.1 writes its Squid bootstrap script with `Path.write_text` on Windows,
which emits CRLF - bash then fails on `set -eu\r` and the egress-proxy container
exits 1 before any trial starts (`dependency failed to start ... exited (1)`).
Local workaround applied to the installed tool (not this repo):

```python
# pier/environments/agent_setup.py, the start-squid.sh write
(proxy_dir / "start-squid.sh").write_text(squid_bootstrap_command(), newline="\n")
```

Re-apply after any `uv tool upgrade datacurve-pier`. Also set
`PYTHONUTF8=1` / `PYTHONIOENCODING=utf-8`: pier's rich console crashes on its
spinner glyphs when stdout is piped through a cp1252 console.

```powershell
$env:PYTHONPATH = "benchmarks\pier-agent"
$env:MODEL_API_BASE = "https://api.example.com/v1"
$env:MODEL_API_KEY = "..."
$env:MODEL_NAME = "model-id"

& "C:\Users\Akagikay\.local\bin\pier.exe" run `
  -p C:\Users\Akagikay\Desktop\deep-swe\tasks `
  -i abs-module-cache-flags `
  --agent-import-path harness_agent:Harness `
  --ak harness_binary=target/pier-agent/harness-linux `
  --jobs-dir jobs
```

pier's `--agent` is a closed enum of built-in names - passing `harness_agent:Harness`
there is rejected - so the custom agent goes through `--agent-import-path`
(harbor warns that the flag is deprecated in favor of a unified `--agent`, but
pier 0.3.1 still routes it). Useful `--ak` values:

| kwarg | default | meaning |
| --- | --- | --- |
| `harness_binary` | `target/pier-agent/harness-linux` | Linux binary to copy into the container |
| `harness_libs` | `target/pier-agent/harness-linux-libs.tar.gz` | shared-library bundle installed beside it (optional: without it the binary is installed alone) |
| `project_dir` | `/app` | task repo, passed as `harness run --project` |
| `deadline_secs` | `1800` | the harness's own per-turn deadline (`--deadline-secs`, exit 4) |

Model values can also come from `--ae MODEL_API_BASE=...` etc. `--agent-env`
values reach the container through harbor's scoped exec env and win over the
host environment; `--model` becomes `MODEL_NAME`.

## 3. What a run records

- `trajectory.json` - ATIF, carrying the harness JSON's token counts and cost
  so Pier's usage reporting is not zero. Written for failed turns too.
- `harness-result.json` - the raw harness JSON line, the process exit code,
  the git state, and bounded stdout/stderr tails.

Exit-code mapping (the harness contract, `src/main.rs`):

- 0 with `status=completed` and a non-empty answer -> success.
- 3 (failed/panic/stopped/idle/error) -> `NonZeroAgentExitCodeError` with the
  harness's own reason; a rate-limit reason raises harbor's
  `ApiRateLimitError` so `--retry-include` can target it.
- 4 (deadline) -> `HarnessDeadlineExceededError`, a
  `NonZeroAgentExitCodeError` subclass.
- anything else, or exit 0 without a completed non-empty turn ->
  `NonZeroAgentExitCodeError`.

The adapter calls `environment.exec` directly rather than `_exec`, so harbor's
regex error classification never sees the harness output and cannot turn a
scored failure into a retry.

A dirty git tree at turn end is recorded (and warned about) but not raised:
the verifier scores `git diff <base> HEAD`, so an uncommitted tree is a
zero-reward run, and the warning makes that visible before the score does.

## 4. Checks that spend no tokens

Import and registration through harbor's own factory path - the same import
`pier run` performs, without starting a container or a model call:

```powershell
$env:PYTHONPATH = "benchmarks\pier-agent"
& "$env:APPDATA\uv\tools\datacurve-pier\Scripts\python.exe" -c "from harbor.agents.factory import AgentFactory; from harbor.models.trial.config import AgentConfig; print(AgentFactory.get_agent_class_from_config(AgentConfig(import_path='harness_agent:Harness')).import_path())"
```

The free runner smoke is `--agent nop` on one task: it exercises task
environment start/stop and the verifier plumbing without any model call.
