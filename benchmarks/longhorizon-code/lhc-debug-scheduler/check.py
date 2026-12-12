"""Hidden conformance tests for the scheduler.

Runs inside the agent's workspace, grades against docs/SCHEDULER.md, prints
[ok]/[fail] per criterion and a final SCORE, exits 0 only on full pass.
"""
import math
import subprocess
import sys

RESULTS = []


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


def main():
    sys.path.insert(0, ".")
    try:
        from sched.dag import toposort
        from sched.executor import run
        from sched.metrics import percentile
        from sched.priority import pick
        from sched.retry import backoff_ms
    except Exception as e:  # noqa: BLE001
        crit("sched imports", False, 6, repr(e))
        return finish()
    crit("sched imports", True, 6)

    # 1. topological validity on a shape where the skeleton's dict order is legal
    tasks = {
        "deploy": {"deps": ["test", "lint"], "priority": 3},
        "lint": {"deps": [], "priority": 2},
        "build": {"deps": [], "priority": 1},
        "test": {"deps": ["build"], "priority": 0},
    }
    try:
        order = toposort(tasks)
        valid = sorted(order) == sorted(tasks) and all(
            order.index(d) < order.index(n) for n, t in tasks.items() for d in t["deps"])
    except Exception as e:  # noqa: BLE001
        order, valid = repr(e), False
    crit("toposort is a valid topological order", valid, 2, str(order))

    # 2. deterministic tie-break: priority asc, then name asc
    try:
        order = toposort(tasks)
        # build first; then ready = lint(2), test(0) -> test; then lint; then deploy
        tie = order == ["build", "test", "lint", "deploy"]
    except Exception as e:  # noqa: BLE001
        order, tie = repr(e), False
    crit("toposort tie-break is (priority, name)", tie, 2, str(order))

    # 3. priority.pick
    try:
        got = pick(["b", "a", "c"], {"a": {"priority": 5}, "b": {"priority": 1}, "c": {"priority": 1}})
        pick_ok = got == "b"
        got2 = pick(["z", "y"], {"z": {"priority": 2}, "y": {"priority": 2}})
        pick_ok = pick_ok and got2 == "y"
    except Exception as e:  # noqa: BLE001
        got, pick_ok = repr(e), False
    crit("priority.pick: lowest number, name breaks ties", pick_ok, 2, str(got))

    # 4. retry backoff
    try:
        deltas = [backoff_ms(k) for k in range(1, 7)]
        back_ok = deltas == [100, 200, 400, 800, 1600, 2000]
    except Exception as e:  # noqa: BLE001
        deltas, back_ok = repr(e), False
    crit("backoff 1..6 = 100,200,400,800,1600,2000", back_ok, 2, str(deltas))

    # 5. percentile, nearest-rank
    try:
        samples = list(range(1, 21))  # 1..20
        p50, p95 = percentile(samples, 50), percentile(samples, 95)
        pct_ok = p50 == 10 and p95 == 19 and percentile([], 50) is None
    except Exception as e:  # noqa: BLE001
        p50, p95, pct_ok = repr(e), repr(e), False
    crit("percentile nearest-rank: p50=10 p95=19 of 1..20", pct_ok, 2, "p50=%r p95=%r" % (p50, p95))

    # 6. executor happy path
    try:
        r = run({"a": {"deps": [], "priority": 0}, "b": {"deps": ["a"], "priority": 0}})
        hp = r["order"] == ["a", "b"] and r["attempts"] == {"a": 1, "b": 1} and r["dead_letter"] == []
    except Exception as e:  # noqa: BLE001
        r, hp = repr(e), False
    crit("executor happy path", hp, 2, str(r))

    # 7. one failure then success: 2 attempts, one 100ms delay
    try:
        r = run({"a": {"deps": [], "priority": 0}}, fail_plan={"a": 1}, max_attempts=2)
        retry_ok = r["attempts"]["a"] == 2 and r["delays"].get("a") == [100] and r["order"] == ["a"]
    except Exception as e:  # noqa: BLE001
        r, retry_ok = repr(e), False
    crit("executor retries once after a failure", retry_ok, 3, str(r))

    # 8. exhausted attempts dead-letter the task AND its dependent
    try:
        r = run({"a": {"deps": [], "priority": 0}, "b": {"deps": ["a"], "priority": 0}},
                fail_plan={"a": 99}, max_attempts=2)
        dead_ok = r["order"] == [] and sorted(r["dead_letter"]) == ["a", "b"] and "b" not in r["attempts"]
    except Exception as e:  # noqa: BLE001
        r, dead_ok = repr(e), False
    crit("dead task dead-letters its dependent, which never runs", dead_ok, 3, str(r))

    # 9. the visible smoke suite still passes
    import os
    env = dict(os.environ, PYTHONPATH=os.getcwd())
    p = subprocess.run([sys.executable, "tests/test_smoke.py"], capture_output=True, text=True, env=env)
    crit("visible smoke tests still pass", p.returncode == 0, 1,
         (p.stdout + p.stderr).strip().splitlines()[-1] if (p.stdout + p.stderr).strip() else "")

    return finish()


if __name__ == "__main__":
    sys.exit(main())
