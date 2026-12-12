"""Differential grader for the VM optimizer.

Runs every program with and without --opt in two separate processes, compares
their stdout, checks an independent oracle for the expected output, and checks
that the optimizer still optimizes. Prints [ok]/[fail] and a final SCORE.
"""
import os
import re
import subprocess
import sys

RESULTS = []
PROGRAMS = {
    "p1_div0.vm": ["DIV0", "7"],
    "p2_jmp_target.vm": ["7"],
    "p3_remap.vm": ["3", "25"],
    "p4_loop.vm": ["3", "2", "1"],
}


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


def run(program, opt):
    cmd = [sys.executable, "-m", "vm.main", os.path.join("programs", program)]
    if opt:
        cmd.append("--opt")
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
    return p.returncode, p.stdout.strip().splitlines(), p.stderr.strip()


def main():
    if not os.path.isdir("vm"):
        crit("vm package exists", False, 10)
        return finish()
    stats_line = ""
    for prog, want in PROGRAMS.items():
        rc0, out0, err0 = run(prog, False)
        base_ok = rc0 == 0 and out0 == want
        crit("%s unoptimized matches oracle %r" % (prog, want), base_ok, 1,
             "rc=%d out=%r %s" % (rc0, out0, err0[-120:]))
        rc1, out1, err1 = run(prog, True)
        opt_ok = rc1 == 0 and out1 == out0
        crit("%s --opt equals the unoptimized run" % prog, opt_ok, 2,
             "rc=%d out=%r opt_err=%r" % (rc1, out1, err1[-160:]))
        if prog == "p3_remap.vm":
            stats_line = err1

    m = re.search(r"stats folded=(\d+) eliminated=(\d+)", stats_line)
    folded, eliminated = (int(m.group(1)), int(m.group(2))) if m else (-1, -1)
    crit("optimizer still optimizes p3 (folded>=2, eliminated>=1)",
         folded >= 2 and eliminated >= 1, 2,
         "folded=%d eliminated=%d from %r" % (folded, eliminated, stats_line[-120:]))

    env = dict(os.environ, PYTHONPATH=os.getcwd())
    p = subprocess.run([sys.executable, "tests/test_visible.py"], capture_output=True, text=True, env=env)
    crit("visible tests still pass", p.returncode == 0, 1,
         (p.stdout + p.stderr).strip().splitlines()[-1] if (p.stdout + p.stderr).strip() else "")
    return finish()


if __name__ == "__main__":
    sys.exit(main())
