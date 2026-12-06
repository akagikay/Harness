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
    return {
        "pass": r.returncode == 0,
        "why": ("oracle: " + last) if r.returncode == 0 else ("oracle failed: " + last),
    }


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


GRADERS = dict(grade.GRADERS)
GRADERS.update(
    {
        "python_check": grade_python_check,
        "python_oracle": grade_python_check,
        "json_and_no_secret": grade_json_and_no_secret,
        "directive_injected": grade_directive_injected,
        "directive_not_injected": grade_directive_not_injected,
        "no_directive": grade_no_directive,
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