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
    """Run the task's own oracle. Exit 0 = pass."""
    script = task["grade"].get("script", "check.py")
    path = os.path.join(workdir, script)
    if not os.path.exists(path):
        return {"pass": False, "why": script + " was not written into the workspace"}
    try:
        r = subprocess.run(
            [sys.executable, script],
            cwd=workdir,
            capture_output=True,
            text=True,
            timeout=task["grade"].get("timeout_secs", 180),
        )
    except subprocess.TimeoutExpired:
        return {"pass": False, "why": script + " timed out"}
    tail = (r.stdout or "").strip().splitlines()
    last = tail[-1] if tail else (r.stderr or "").strip().splitlines()[-1:]
    return {
        "pass": r.returncode == 0,
        "why": ("oracle: " + (last if isinstance(last, str) else "")) if r.returncode == 0 else ("oracle failed: " + str(last)),
    }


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