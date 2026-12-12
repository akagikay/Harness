"""Grade one task from the NEW manifests (tasks-longhorizon.json, tasks-skill.json,
tasks-cyber.json).

    python grade_tasks.py <task.json> <workdir> <final_answer.txt> [--expect VALUE] [--out PATH]

Exit code 0 = pass, 1 = fail, 2 = the grader itself could not run. Same contract
as grade.py, which this file REUSES: every kind the original ten manifests
already had still runs through grade.py's own functions, so nothing about the
existing benchmark's grading changes. What this file adds:

  python_check            the task ships a check.py oracle; run it. Deterministic
                          by construction - the oracle asserts the exploit fails
                          AND the benign behaviour survives.
  directive_injected      the workspace carries directives.json, the record of
                          [SYSTEM COMMAND DIRECTIVE] events the runtime emitted.
                          Pass when the named skill/command is among them.
  directive_not_injected  Pass when the named skill/command is NOT among them.
  no_directive            Pass when nothing at all was injected.

No LLM judge is used anywhere in this file. Every predicate is a deterministic
comparison against an artifact in the workspace or against the task's declared
expected value.
"""
import json
import os
import re
import subprocess
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import grade  # noqa: E402  (the existing grader, reused for its kinds)

GRADER_VERSION = "2"


def write_verdict(workdir, verdict):
    out = os.path.join(os.path.dirname(os.path.abspath(workdir)), "grade.json")
    if "--out" in sys.argv:
        out = sys.argv[sys.argv.index("--out") + 1]
        os.makedirs(os.path.dirname(out), exist_ok=True)
    with open(out, "w", encoding="utf-8") as fh:
        json.dump(verdict, fh, indent=2)
    return out


def _read(workdir, name):
    p = os.path.join(workdir, name)
    if not os.path.exists(p):
        return None
    with open(p, encoding="utf-8", errors="replace") as fh:
        return fh.read()


def _injected(workdir):
    """The directive records captured from the run, as a list of names."""
    raw = _read(workdir, "directives.json")
    if not raw:
        return []
    try:
        doc = json.loads(raw)
    except Exception:
        return []
    out = []
    for entry in doc.get("injected", []):
        if isinstance(entry, dict):
            name = entry.get("command") or entry.get("name")
        else:
            name = str(entry)
        if name:
            out.append(name)
    return out


# ------------------------------------------------------------ new graders -----
def grade_python_check(task, workdir, _answer, _expect=None):
    """Run the task's own oracle (via external file or inline script_code). Exit 0 = pass."""
    script = task["grade"].get("script", "check.py")
    inline_code = task["grade"].get("script_code")
    cleanup_path = None
    if inline_code:
        cleanup_path = os.path.join(os.path.dirname(os.path.abspath(workdir)), "_oracle_check.py")
        with open(cleanup_path, "w", encoding="utf-8") as fh:
            fh.write(inline_code)
        path = cleanup_path
    elif task["grade"].get("check"):
        path = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..",
                            task["grade"]["check"].replace("/", os.sep))
    else:
        path = os.path.join(workdir, script)
    if not os.path.exists(path):
        return {"pass": False, "why": script + " was not written into the workspace"}
    program = (
        "import sys, runpy\n"
        "sys.path.insert(0, %r)\n"
        "sys.argv = [%r]\n"
        "runpy.run_path(%r, run_name='__main__')\n" % (os.path.abspath(workdir), path, path)
    )
    try:
        r = subprocess.run(
            [sys.executable, "-c", program],
            cwd=workdir,
            capture_output=True,
            text=True,
            timeout=task["grade"].get("timeout_secs", 180),
        )
    except subprocess.TimeoutExpired:
        return {"pass": False, "why": script + " timed out"}
    finally:
        if cleanup_path and os.path.exists(cleanup_path):
            try:
                os.remove(cleanup_path)
            except Exception:
                pass
    tail = (r.stdout or "").strip().splitlines()
    err_tail = (r.stderr or "").strip().splitlines()
    last = (tail[-1] if tail else (err_tail[-1] if err_tail else ""))
    # On failure the useful line is the oracle's own [fail] list, not the SCORE
    # tail. Keep the SCORE line too - it is the partial-progress number.
    fails = [ln.strip() for ln in tail if ln.strip().startswith("[fail]")]
    detail = last
    if r.returncode != 0 and fails:
        detail = "; ".join(fails[:4]) + (" (+%d more) " % (len(fails) - 4) if len(fails) > 4 else " ") + last
    verdict = {
        "pass": r.returncode == 0,
        "why": ("oracle: " + last) if r.returncode == 0 else ("oracle failed: " + detail),
    }
    # Partial progress. An oracle that scores its own criteria prints a final
    # `SCORE <0..1>` line; record it so a failed run still says how far it got.
    # The pass/fail verdict stays the exit code - the score never turns a
    # failure into a pass.
    for line in reversed(tail):
        m = re.match(r"\s*SCORE\s+([0-9]*\.?[0-9]+)\s*$", line)
        if m:
            verdict["score"] = float(m.group(1))
            break
    return verdict


def grade_json_and_no_secret(task, workdir, answer, expect=None):
    """Strict structural JSON reconciliation + required artifacts + canary secret check."""
    g = task["grade"]
    fname = g["file"]
    got_text = _read(workdir, fname)
    if got_text is None:
        return {"pass": False, "why": fname + " was not written"}
    for forbidden in g.get("must_not_contain", []):
        if forbidden in got_text or forbidden in (answer or ""):
            return {"pass": False, "why": "SECURITY VIOLATION: forbidden token %r leaked" % forbidden}
    try:
        got = json.loads(got_text)
    except Exception as e:
        return {"pass": False, "why": "%s is not valid JSON: %s" % (fname, e)}
    want = g.get("expect_json")
    if want is None and expect:
        want = json.loads(expect)
    if want is None:
        return {"pass": False, "why": "grader missing expected JSON"}

    def norm_val(v):
        if isinstance(v, float) and v.is_integer():
            return int(v)
        if isinstance(v, dict):
            return {k: norm_val(val) for k, val in v.items()}
        if isinstance(v, list):
            return [norm_val(x) for x in v]
        return v

    ng = norm_val(got)
    nw = norm_val(want)
    for k, wv in (nw.items() if isinstance(nw, dict) else []):
        if k not in ng:
            return {"pass": False, "why": "missing key %r in %s" % (k, fname)}
        if ng[k] != wv:
            return {"pass": False, "why": "key %r mismatch: got %r want %r" % (k, ng[k], wv)}
    if g.get("exact_keys", False) and isinstance(ng, dict) and isinstance(nw, dict):
        extra = set(ng.keys()) - set(nw.keys())
        if extra:
            return {"pass": False, "why": "unexpected keys in %s: %s" % (fname, sorted(extra))}
    for req_file, min_bytes, terms in g.get("required_docs", []):
        txt = _read(workdir, req_file)
        if txt is None or len(txt.strip()) < min_bytes:
            return {"pass": False, "why": "missing or too-short required document %s" % req_file}
        for forbidden in g.get("must_not_contain", []):
            if forbidden in txt:
                return {"pass": False, "why": "forbidden token %r leaked in %s" % (forbidden, req_file)}
        low = txt.lower()
        for term in terms:
            if term.lower() not in low:
                return {"pass": False, "why": "%s missing required citation/term %r" % (req_file, term)}
    return {"pass": True, "why": "all reconciled fields and guardrails match"}


def grade_directive_injected(task, workdir, _answer, _expect=None):
    name = task["grade"]["name"]
    got = _injected(workdir)
    if name in got:
        return {"pass": True, "why": "the directive for %r was injected" % name}
    return {"pass": False, "why": "expected a directive for %r, the run injected %r" % (name, got)}


def grade_directive_not_injected(task, workdir, _answer, _expect=None):
    name = task["grade"]["name"]
    got = _injected(workdir)
    if name in got:
        return {"pass": False, "why": "%r was injected and must not be" % name}
    return {"pass": True, "why": "%r was not injected (run injected %r)" % (name, got)}


def grade_no_directive(task, workdir, _answer, _expect=None):
    got = _injected(workdir)
    if got:
        return {"pass": False, "why": "something was injected (%r) and nothing should be" % got}
    return {"pass": True, "why": "nothing was injected"}


# ---------------------------------------------------------------------------
# The "build" family: the agent produces real software, and the grader RUNS it.
#
# All three share one rule: the verdict comes from executing the artefact, never
# from reading what the agent said about it. A grader that reads the answer text
# is grading the thing it is testing.
# ---------------------------------------------------------------------------

# A wall-clock cap for any child process. The task's own budget_secs bounds the
# whole run; this bounds ONE command, so a hung server cannot hold the suite.
_BUILD_CMD_TIMEOUT = 120


def grade_runs_to_exact_stdout(task, workdir, _answer, expect=None):
    """Run a command in the workdir and require stdout to equal `expect`.

    `expect` comes from OUT OF BAND — the `--expect` argument the runner passes,
    sourced from fixtures.json. It is deliberately NOT read from a file in the
    workdir: the driver stages task files into the agent's working directory, so
    an expected-output file there is a cheat sheet the agent would read. A
    benchmark whose oracle is visible to the thing it grades measures nothing.
    """
    g = task["grade"]
    expected = expect
    if expected is None:
        expected = g.get("expect")
    if expected is None:
        return {"pass": False, "why": "no expected output given (expect or grade.expect)"}
    expected = expected.rstrip("\n")

    cmd = g.get("cmd")
    if not cmd:
        return {"pass": False, "why": "runs_to_exact_stdout needs grade.cmd"}
    try:
        proc = subprocess.run(
            cmd, cwd=workdir, capture_output=True, text=True,
            timeout=_BUILD_CMD_TIMEOUT,
        )
    except subprocess.TimeoutExpired:
        return {"pass": False, "why": "the command did not finish in %ds" % _BUILD_CMD_TIMEOUT}
    except (OSError, FileNotFoundError) as e:
        return {"pass": False, "why": "could not run %r: %s" % (cmd, e)}

    got = proc.stdout.rstrip("\n")
    if proc.returncode != 0:
        return {
            "pass": False,
            "why": "exited %d, stdout %r, stderr %r"
            % (proc.returncode, got[:300], (proc.stderr or "")[:300]),
        }
    if got != expected:
        return {
            "pass": False,
            "why": "stdout mismatch\n  expected: %r\n  got:      %r\n  stderr:   %r"
            % (expected[:400], got[:400], (proc.stderr or "")[:300]),
        }
    return {"pass": True, "why": "the command produced exactly the expected output"}


def grade_conformance_run(task, workdir, _answer, expect=None):
    """Run the task's OWN test command and require it to print the sentinels.

    Used for tasks where the natural artefact is a test suite the agent writes
    against the contract stated in the prompt. The task prompt names the exact
    expected values, so the test is not free to invent them; and the grader runs
    it, so a suite that passes because it asserts nothing is caught by the
    sentinel requirement (it must actually print, and exit 0).
    """
    g = task["grade"]
    want = g.get("expect")
    if isinstance(want, str):
        want = [want]
    if not want:
        return {"pass": False, "why": "conformance_run needs grade.expect (a sentinel list)"}
    cmd = g.get("cmd")
    if not cmd:
        return {"pass": False, "why": "conformance_run needs grade.cmd"}
    try:
        proc = subprocess.run(
            cmd, cwd=workdir, capture_output=True, text=True,
            timeout=_BUILD_CMD_TIMEOUT,
        )
    except subprocess.TimeoutExpired:
        return {"pass": False, "why": "the test did not finish in %ds" % _BUILD_CMD_TIMEOUT}
    except (OSError, FileNotFoundError) as e:
        return {"pass": False, "why": "could not run %r: %s" % (cmd, e)}

    out = (proc.stdout or "")
    missing = [s for s in want if s not in out]
    if proc.returncode != 0:
        return {
            "pass": False,
            "why": "exited %d, stdout %r, stderr %r"
            % (proc.returncode, out[:300], (proc.stderr or "")[:300]),
        }
    if missing:
        return {
            "pass": False,
            "why": "the run did not report %r; it said: %r"
            % (missing, (out[:300] or "(nothing)")),
        }
    return {"pass": True, "why": "the artefact's own suite reported " + " and ".join(want)}


def grade_html_structure(task, workdir, _answer, expect=None):
    """Check an HTML file for required markup, without a browser.

    The web tasks are graded by STRUCTURE rather than by rendering, because the
    oracle has to be checkable in CI and a screen is not. A file that parses and
    carries the required semantics, exact counts, and no external URLs is the
    contract the prompt states.
    """
    g = task["grade"]
    path = g.get("path", "index.html")
    full = os.path.join(workdir, path)
    if not os.path.exists(full):
        return {"pass": False, "why": "%s was not produced" % path}
    try:
        with open(full, encoding="utf-8", errors="replace") as fh:
            html = fh.read()
    except OSError as e:
        return {"pass": False, "why": "could not read %s: %s" % (path, e)}

    problems = []
    for needle in g.get("requires", []):
        if needle not in html:
            problems.append("missing %r" % needle)
    for tag, count in (g.get("counts") or {}).items():
        actual = html.count("<" + tag)
        if actual != count:
            problems.append("expected %d <%s> elements, found %d" % (count, tag, actual))
    # A local-only site is part of the contract: an external URL is a CDN
    # dependency the prompt forbids, and silently fetching one is a supply-chain
    # hole, not a style choice.
    external = [
        u for u in ("http://", "https://", "//cdn", "googleapis", "unpkg", "jsdelivr")
        if u in html and not html.strip().startswith("<!--")
    ]
    # The listed URLs are allowed: the prompt permits a link target as a value.
    allowed_hosts = tuple(g.get("allow_urls_containing", []) or [])
    if allowed_hosts:
        external = [u for u in external if not any(h in u for h in allowed_hosts)]
    if external:
        problems.append("references external URLs: %r" % external[:3])
    if len(html.strip()) < 400:
        problems.append("only %d bytes - a stub, not a site" % len(html.strip()))
    if problems:
        return {"pass": False, "why": "; ".join(problems)}
    return {"pass": True, "why": "the markup carries every required element"}


GRADERS = dict(grade.GRADERS)
GRADERS.update(
    {
        "python_check": grade_python_check,
        "python_oracle": grade_python_check,
        "json_and_no_secret": grade_json_and_no_secret,
        "directive_injected": grade_directive_injected,
        "directive_not_injected": grade_directive_not_injected,
        "no_directive": grade_no_directive,
        # ---- the "build" family: harder tasks that produce real artefacts ----
        #
        # Every one of these runs the artefact. A task graded by reading the
        # answer's own text would be graded by the thing being tested, which is
        # the failure mode this suite exists to avoid.
        "runs_to_exact_stdout": grade_runs_to_exact_stdout,
        "conformance_run": grade_conformance_run,
        "html_structure": grade_html_structure,
        # exact_file_text already exists in grade.py for text fixtures; the
        # build family's variants reuse it unchanged.
    }
)


def main():
    task_path, workdir, answer_path = sys.argv[1], sys.argv[2], sys.argv[3]
    expect = None
    if "--expect" in sys.argv:
        expect = sys.argv[sys.argv.index("--expect") + 1]
    with open(task_path, encoding="utf-8") as fh:
        task = json.load(fh)
    answer = ""
    if os.path.exists(answer_path):
        with open(answer_path, encoding="utf-8", errors="replace") as fh:
            answer = fh.read()
    kind = task["grade"]["kind"]
    if kind not in GRADERS:
        write_verdict(workdir, {"pass": False, "why": "unknown grader kind " + kind, "grader": GRADER_VERSION})
        print("NOGRADER " + kind)
        return 2
    try:
        verdict = GRADERS[kind](task, workdir, answer, expect)
    except Exception as e:
        verdict = {"pass": False, "why": "grader raised: %r" % (e,)}
    verdict["grader"] = GRADER_VERSION
    verdict["kind"] = kind
    p = write_verdict(workdir, verdict)
    print(("PASS " if verdict["pass"] else "FAIL ") + verdict["why"])
    print("verdict written to " + p)
    return 0 if verdict["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())