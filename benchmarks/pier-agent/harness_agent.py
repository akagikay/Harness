"""Pier/harbor adapter for the harness binary.

The harness exposes its whole headless contract through ``harness run``
(``oneshot`` in src/main.rs): one prompt file in, exactly one JSON line out,
and exit 0 only for a completed turn with a non-empty answer (3 for a failed
turn, 4 for the deadline, 2 for bad usage). This adapter is the harbor side of
that contract:

- ``install()`` copies one Linux binary into the task container. Nothing from
  this repository is mounted there, so the task's scored diff cannot pick up
  harness state or benchmark material.
- ``run()`` executes ``harness run`` through ``environment.exec`` directly,
  NOT through ``BaseInstalledAgent._exec``. ``_exec`` classifies any non-zero
  exit by regexing stdout+stderr against ``ERROR_PATTERNS``; that would turn
  our structured exit 3/4 into a guessed exception (and could mark a scored
  failure as retryable). We parse the JSON line ourselves and raise a typed
  failure that carries the harness's own reason.
- ``populate_context_post_run()`` writes the ATIF ``trajectory.json`` the
  runner reads for token usage - including for a failed turn, so a failure is
  never recorded as an empty success.

Usage and the binary build live in README.md beside this file.
"""

from __future__ import annotations

import json
import os
import re
import shlex
import tempfile
import uuid
from pathlib import Path
from typing import Any, override

from pier.agents.installed.base import BaseInstalledAgent, NonZeroAgentExitCodeError, with_prompt_template
from pier.environments.base import BaseEnvironment
from pier.models.agent.context import AgentContext
from pier.models.trajectories import Agent, FinalMetrics, Metrics, Step, Trajectory
from pier.utils.trajectory_utils import format_trajectory_json

# Pier owns the runtime classes (its TrialResult validates against pier's own
# AgentInfo and its execution calls pier's install_spec/network_allowlist), so
# the adapter subclasses PIER's BaseInstalledAgent. Importing harbor's copy
# compiles but produces objects pydantic rejects at trial creation.


# benchmarks/pier-agent/harness_agent.py -> repository root.
_REPO_ROOT = Path(__file__).resolve().parents[2]
_DEFAULT_BINARY = _REPO_ROOT / "target" / "pier-agent" / "harness-linux"
_DEFAULT_LIB_BUNDLE = _REPO_ROOT / "target" / "pier-agent" / "harness-linux-libs.tar.gz"

# The binary links the GTK3/X11 stack (tray and menu code is compiled in on
# Linux even though a headless run never starts it), so a task image without
# those shared libraries cannot exec it at all. The bundle from the same
# builder image is installed here, and the binary is linked with
# DT_RPATH=/usr/local/lib/harness (README step 1) so only it - not the tools it
# spawns - searches this directory.
_REMOTE_BINARY = "/usr/local/bin/harness"
_REMOTE_LIB_DIR = "/usr/local/lib/harness"
# Scratch space for the prompt, the database and crash dumps. Deliberately
# outside the task repo: `harness run` writes its SQLite database (and any
# crash dump) beside --db, and a database inside /app would land in the diff
# the verifier scores.
_RUN_DIR = "/tmp/harness-run"

# Bound for the version probe and the post-run git inspection; both are local
# commands with nothing to wait on.
_PROBE_TIMEOUT_SEC = 60

# ATIF messages are logs, not model input; the full answer can be megabytes.
_MAX_MESSAGE_CHARS = 20_000
_MAX_TAIL_CHARS = 8_000


class HarnessDeadlineExceededError(NonZeroAgentExitCodeError):
    """``harness run`` hit its own deadline (exit 4); nothing is scoreable.

    Distinct from a failed turn so a retry policy can target it by name
    (``--retry-include HarnessDeadlineExceededError``) without also retrying
    deterministic failures.
    """


class Harness(BaseInstalledAgent):
    """Run the harness one-shot inside a harbor task container."""

    # Pier marks ATIF support with this class attribute; its agent base has no
    # `capabilities` object (that is harbor's shape).
    SUPPORTS_ATIF: bool = True

    def install_spec(self):
        """No build-time install: the release binary is uploaded at setup.

        Pier's own agent base offers this hook for agents installed while the
        image is built; the harness is a single static-ish binary copied in by
        `install()`, so there is nothing to build here.
        """
        return None

    def network_allowlist(self):
        """Allow exactly the model endpoint's host from inside the task container.

        The task runs the agent with `no-network`; Pier turns that into a policy
        proxy whose allowlist is this method's answer (pier/agents/base.py).
        The harness needs one host - the model API it calls - and nothing else,
        so a task image can never reach more than the endpoint it is scoring
        against.
        """
        from urllib.parse import urlparse

        from pier.models.agent.network import NetworkAllowlist

        base = self._first_env(
            "MODEL_API_BASE", "OPENAI_BASE_URL", "OPENAI_API_BASE"
        )
        host = urlparse(base or "").hostname
        return NetworkAllowlist(domains=[host] if host else [])

    def _first_env(self, *keys: str) -> str | None:
        """The first non-empty env value among ``keys``.

        Pier's own ``_get_env`` takes exactly one key; this keeps the
        fallback chain in one place for the model endpoint.
        """
        for key in keys:
            value = self._get_env(key)
            if value:
                return value
        return None

    # Copying a large release binary over the docker API plus the version
    # probe is the only setup work; 360s is tight on a cold daemon, 600 is not
    # generous.
    DEFAULT_SETUP_TIMEOUT_SEC = 600.0

    def __init__(
        self,
        *args: Any,
        harness_binary: str | os.PathLike[str] | None = None,
        harness_libs: str | os.PathLike[str] | None = None,
        project_dir: str = "/app",
        deadline_secs: int = 1800,
        base_url: str | None = None,
        **kwargs: Any,
    ) -> None:
        super().__init__(*args, **kwargs)
        self._harness_binary = (
            Path(harness_binary) if harness_binary else _DEFAULT_BINARY
        )
        self._harness_libs = Path(harness_libs) if harness_libs else _DEFAULT_LIB_BUNDLE
        self._project_dir = project_dir
        self._deadline_secs = int(deadline_secs)
        # Pier's base agent has no _base_url field; keep the endpoint the
        # operator passed (--base-url) so both the run env and the network
        # allowlist resolve it the same way.
        self._base_url = base_url
        self._instruction = ""
        self._report: dict[str, Any] | None = None
        self._exec_result: Any = None
        self._git_state: dict[str, Any] = {}

    @staticmethod
    @override
    def name() -> str:
        return "harness"

    @override
    def get_version_command(self) -> str | None:
        # Detected after setup so trial results record the actual binary.
        return f"{_REMOTE_BINARY} --version"

    # ------------------------------------------------------------------
    # setup: copy the binary in, then prove it starts
    # ------------------------------------------------------------------

    @override
    async def install(self, environment: BaseEnvironment) -> None:
        binary = self._harness_binary
        if not binary.is_file():
            raise RuntimeError(
                f"harness binary not found at {binary}; build it first "
                "(benchmarks/pier-agent/README.md, step 1)"
            )
        libs = self._harness_libs
        if libs.is_file():
            await self._install_with_runtime_libs(environment, binary, libs)
            return
        if libs is not None:
            self.logger.warning(
                "runtime library bundle %s not found; installing the binary "
                "alone - the version probe will name anything the task image "
                "is missing",
                libs,
            )
        await self.exec_as_root(
            environment,
            command="mkdir -p /usr/local/bin",
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )
        await environment.upload_file(binary, _REMOTE_BINARY)
        await self.exec_as_root(
            environment,
            command=f"chmod 0755 {shlex.quote(_REMOTE_BINARY)}",
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )

    async def _install_with_runtime_libs(
        self,
        environment: BaseEnvironment,
        binary: Path,
        libs: Path,
    ) -> None:
        """Install the binary plus the shared libraries it links.

        The libraries are the resolved closure from the builder image, minus
        the glibc core (libc/libm/pthread/dl/rt/util), which must stay the
        task image's own: shipping one glibc beside the loader would mix two.
        The binary finds them through its DT_RPATH, so child processes (the
        harness's own bash tool) never inherit a search path that would
        shadow the task's libraries.
        """
        remote_tar = "/tmp/harness-linux-libs.tar.gz"
        await self.exec_as_root(
            environment,
            command=(
                f"mkdir -p {_REMOTE_LIB_DIR} /usr/local/bin && "
                f"rm -rf {_REMOTE_LIB_DIR}/*"
            ),
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )
        await environment.upload_file(libs, remote_tar)
        await self.exec_as_root(
            environment,
            command=(
                f"tar -xzf {remote_tar} -C {_REMOTE_LIB_DIR} && rm -f {remote_tar}"
            ),
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )
        await environment.upload_file(binary, _REMOTE_BINARY)
        await self.exec_as_root(
            environment,
            command=f"chmod 0755 {shlex.quote(_REMOTE_BINARY)}",
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )

    @override
    async def configure(self, environment: BaseEnvironment) -> None:
        # The binary is built on bookworm (glibc 2.36); a task image with an
        # older glibc cannot exec it. Probe here so that failure names itself
        # during setup instead of surfacing as a mysterious non-zero exit from
        # the run, where it would look like a model failure.
        await self.exec_as_agent(
            environment,
            command=f"{shlex.quote(_REMOTE_BINARY)} --version",
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )

    # ------------------------------------------------------------------
    # run: one harness turn, parsed and classified honestly
    # ------------------------------------------------------------------

    def _model_env(self) -> dict[str, str]:
        """The model endpoint the harness reads (src/config.rs).

        Harbor resolves no MODEL_CONNECTION for this adapter, so the values
        come from the sources an operator actually has: ``--base-url`` wins,
        then ``--env``/``--agent-env`` values, then the host environment. The
        model name is pier's ``--model`` when given. Anything set via
        ``--agent-env`` also reaches the container through harbor's scoped
        exec env; setting it here keeps the command self-contained when that
        scope is absent (e.g. a direct call in a test).
        """
        env: dict[str, str] = {}
        base_url = self._first_env(
            "MODEL_API_BASE", "OPENAI_BASE_URL", "OPENAI_API_BASE"
        )
        api_key = self._first_env("MODEL_API_KEY", "OPENAI_API_KEY")
        model = self.model_name or self._get_env("MODEL_NAME")
        if base_url:
            env["MODEL_API_BASE"] = base_url
        if api_key:
            env["MODEL_API_KEY"] = api_key
        if model:
            env["MODEL_NAME"] = model
        return env

    @override
    @with_prompt_template
    async def run(
        self,
        instruction: str,
        environment: BaseEnvironment,
        context: AgentContext,
    ) -> None:
        self._instruction = instruction
        instruction_path = f"{_RUN_DIR}/instruction.md"
        await self.exec_as_agent(
            environment,
            command=f"mkdir -p {_RUN_DIR}",
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )
        # Pier's environment has upload_file, not harbor's text writer: stage
        # the instruction locally and ship the file.
        local_instruction = (
            Path(tempfile.mkdtemp(prefix="harness-instruction-")) / "instruction.md"
        )
        local_instruction.write_text(instruction, encoding="utf-8")
        await environment.upload_file(local_instruction, instruction_path)

        command = " ".join(
            shlex.quote(part)
            for part in (
                _REMOTE_BINARY,
                "run",
                "--prompt-file",
                instruction_path,
                "--project",
                self._project_dir,
                # Explicit: safe is the default and a headless bash call would
                # sit in the 120s permission timeout with nobody to answer.
                "--permissions",
                "autonomous",
                "--db",
                f"{_RUN_DIR}/harness.db",
                "--deadline-secs",
                str(self._deadline_secs),
            )
        )
        # The harness's own deadline is the scoring bound and exits 4 first;
        # this outer timeout only backstops a process that stops making
        # progress without noticing its clock (a hung child, not a slow turn),
        # so it is the deadline plus a margin, never shorter.
        timeout_sec = self._deadline_secs + 120
        result = await environment.exec(
            command=command,
            cwd=self._project_dir,
            # The egress-proxy env (HTTP(S)_PROXY with the policy token) is
            # merged only by agent_process_env; without it the task's
            # no-network policy has no route to the model endpoint.
            env=environment.agent_process_env(self._model_env()),
            timeout_sec=timeout_sec,
        )
        self._exec_result = result
        self._report = _last_json_object(result.stdout)
        self._classify(result)
        await self._record_git_state(environment)

    def _classify(self, result: Any) -> None:
        report = self._report or {}
        code = result.return_code
        status = report.get("status") or "missing"
        answer = report.get("answer") or ""
        reason = _failure_reason(result.stderr, self._report)

        if code == 0:
            # Exit 0 is the harness's promise of a completed, non-empty turn.
            # Re-check it: if that contract regresses, this adapter must fail
            # loudly rather than record an empty success.
            if (
                status != "completed"
                or report.get("exit_code") not in (0, None)
                or not answer.strip()
            ):
                raise NonZeroAgentExitCodeError(
                    "harness exited 0 without a completed non-empty turn "
                    f"(status={status!r}): {reason}"
                )
            return

        detail = f"harness run failed (exit {code}, status={status!r}): {reason}"
        if code == 4:
            raise HarnessDeadlineExceededError(detail)
        if re.search(r"rate.?limit|too many requests", reason, re.IGNORECASE):
            # Pier 0.3 has no dedicated rate-limit exception; keep the words in
            # the message so `--retry-include` can target it. The reason is
            # harness-authored (its stderr), never model text.
            raise NonZeroAgentExitCodeError("rate limit: " + detail)
        raise NonZeroAgentExitCodeError(detail)

    async def _record_git_state(self, environment: BaseEnvironment) -> None:
        """Record whether the turn left the task repo committed.

        The verifier scores ``git diff <base> HEAD`` only, so an uncommitted
        tree is a zero-reward run however good the work was. This is not an
        agent failure - the model may commit in a later step - but it must be
        visible in the logs instead of discovered after a paid run.
        """
        result = await environment.exec(
            command=(
                f"git -C {shlex.quote(self._project_dir)} status --porcelain "
                "| head -50; echo __HARNESS_HEAD__; "
                f"git -C {shlex.quote(self._project_dir)} log -1 --format=%H"
            ),
            timeout_sec=_PROBE_TIMEOUT_SEC,
        )
        if result.return_code != 0:
            self._git_state = {"error": _bounded(result.stderr, 500)}
            return
        status, _, head = (result.stdout or "").partition("__HARNESS_HEAD__")
        dirty = [line for line in status.splitlines() if line.strip()]
        self._git_state = {
            "dirty_files": len(dirty),
            "dirty_sample": dirty[:20],
            "head": head.strip(),
        }
        if dirty:
            self.logger.warning(
                "harness left %d uncommitted path(s) in %s; the verifier "
                "scores git diff base HEAD, so this run may score 0",
                len(dirty),
                self._project_dir,
            )

    # ------------------------------------------------------------------
    # post-run: context and the ATIF trajectory
    # ------------------------------------------------------------------

    @override
    def populate_context_post_run(self, context: AgentContext) -> None:
        report = self._report or {}
        tokens = report.get("tokens") or {}
        prompt_tokens = _as_int(tokens.get("prompt_tokens"))
        completion_tokens = _as_int(tokens.get("completion_tokens"))
        cached_tokens = _as_int(tokens.get("cached_tokens"))
        cost = tokens.get("estimated_cost_usd")
        cost_usd = float(cost) if isinstance(cost, (int, float)) else None

        context.n_input_tokens = prompt_tokens
        context.n_output_tokens = completion_tokens
        context.n_cache_tokens = cached_tokens
        context.cost_usd = cost_usd

        if self._report is None and self._exec_result is None:
            return
        self.logs_dir.mkdir(parents=True, exist_ok=True)
        self._write_result_file()
        self._write_trajectory(
            prompt_tokens=prompt_tokens,
            completion_tokens=completion_tokens,
            cached_tokens=cached_tokens,
            cost_usd=cost_usd,
        )

    def _write_result_file(self) -> None:
        """Keep the raw contract beside the trajectory for a post-mortem."""
        result = self._exec_result
        payload = {
            "exit_code": getattr(result, "return_code", None),
            "report": self._report,
            "git": self._git_state,
            "stdout_tail": _bounded(getattr(result, "stdout", None), _MAX_TAIL_CHARS),
            "stderr_tail": _bounded(getattr(result, "stderr", None), _MAX_TAIL_CHARS),
        }
        try:
            (self.logs_dir / "harness-result.json").write_text(
                json.dumps(payload, indent=2)
            )
        except OSError as exc:
            self.logger.debug("Failed to write harness-result.json: %s", exc)

    def _write_trajectory(
        self,
        *,
        prompt_tokens: int | None,
        completion_tokens: int | None,
        cached_tokens: int | None,
        cost_usd: float | None,
    ) -> None:
        report = self._report or {}
        status = report.get("status") or "missing"
        answer = (report.get("answer") or "").strip()
        completed = (
            status == "completed"
            and bool(answer)
            and getattr(self._exec_result, "return_code", None) == 0
        )

        if completed:
            agent_message = answer
        else:
            agent_message = (
                f"[harness turn did not complete: status={status}] "
                + _failure_reason(
                    getattr(self._exec_result, "stderr", None), self._report
                )
            )

        notes = (
            f"harness status={status} steps={report.get('steps')} "
            f"duration_secs={report.get('duration_secs')}"
        )
        if self._git_state:
            notes += " git=" + json.dumps(self._git_state, sort_keys=True)

        trajectory = Trajectory(
            session_id=report.get("session_id") or str(uuid.uuid4()),
            agent=Agent(
                name="harness",
                version=self.version() or "unknown",
                # Without a name here compute_model_usage skips every step and
                # the leaderboard reports zero spend, even though the harness
                # JSON carries the real token counts.
                model_name=self.model_name or self._get_env("MODEL_NAME"),
            ),
            steps=[
                Step(
                    step_id=1,
                    source="user",
                    message=_bounded(self._instruction, _MAX_MESSAGE_CHARS) or "",
                ),
                Step(
                    step_id=2,
                    source="agent",
                    message=_bounded(agent_message, _MAX_MESSAGE_CHARS) or "",
                    metrics=Metrics(
                        prompt_tokens=prompt_tokens,
                        completion_tokens=completion_tokens,
                        cached_tokens=cached_tokens,
                        cost_usd=cost_usd,
                    ),
                ),
            ],
            notes=notes,
            final_metrics=FinalMetrics(
                total_prompt_tokens=prompt_tokens,
                total_completion_tokens=completion_tokens,
                total_cached_tokens=cached_tokens,
                total_cost_usd=cost_usd,
                total_steps=2,
            ),
        )
        path = self.logs_dir / "trajectory.json"
        try:
            path.write_text(format_trajectory_json(trajectory.to_json_dict()))
            self.logger.debug("Wrote harness trajectory to %s", path)
        except OSError as exc:
            self.logger.debug("Failed to write trajectory file %s: %s", path, exc)


def _last_json_object(stdout: str | None) -> dict[str, Any] | None:
    """The last JSON object on stdout that looks like the harness report.

    ``harness run`` prints exactly one line, but a wrapper or a future banner
    must not make the parser read the wrong one; scanning from the end keeps
    the final report authoritative.
    """
    for line in reversed((stdout or "").splitlines()):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            value = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(value, dict) and ("status" in value or "exit_code" in value):
            return value
    return None


def _failure_reason(stderr: str | None, report: dict[str, Any] | None) -> str:
    """The harness's own last word on a failure, in bounded form.

    ``harness run`` writes its reason to stderr (``[harness run] session ...
    ended as 'failed': ...``); the JSON report carries the status and whatever
    answer was produced. Prefer stderr, fall back to the report, and never
    return an empty string that would erase the reason.
    """
    lines = [line.strip() for line in (stderr or "").splitlines() if line.strip()]
    if lines:
        return _bounded(lines[-1], 2000)
    if report is not None:
        status = report.get("status")
        answer = (report.get("answer") or "").strip()
        if answer:
            return _bounded(f"status={status}: {answer}", 2000)
        return f"status={status} with no answer"
    return "no JSON report and no stderr"


def _bounded(text: str | None, limit: int) -> str:
    if not text:
        return ""
    if len(text) <= limit:
        return text
    head, tail = limit // 4, limit - limit // 4
    return f"{text[:head]} ... [{len(text) - limit} chars truncated] ... {text[-tail:]}"


def _as_int(value: Any) -> int | None:
    if isinstance(value, bool) or not isinstance(value, int):
        return None
    return value
