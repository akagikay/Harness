"""Grader for the matmul speed task.

Builds release, runs the pinned baseline and the candidate on seeds chosen at
run time, requires identical checksums, and measures BOTH the binaries' own
elapsed times and the process wall times. The speed criterion is relative to
the baseline measured in this same invocation, never an absolute budget.

Prints [ok]/[fail] per criterion and a final SCORE; exits 0 only on full pass.
"""
import hashlib
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time

RESULTS = []
N = 384
REPS = 3
SEEDS = [7, 99]
REQUIRED_SPEEDUP = 2.5
REQUIRED_EXTERNAL = 1.25
FROZEN = {
    "src/baseline.rs": "5b388509d36331e6633920b1d100442a32d621a798d37495a36bc122d752ffcc",
    "src/bin/baseline.rs": "25ac903c8eefc319fe289144444f2ea0cd7499c392223cf49c1a26af6f14aea7",
}


def crit(name, ok, weight=1.0, detail="", earned=None):
    e = (weight if ok else 0.0) if earned is None else max(0.0, min(weight, earned))
    RESULTS.append((name, bool(ok), weight, e))
    tag = "[ok]   " if e >= weight else ("[part] " if e > 0 else "[fail] ")
    print(tag + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(e for _, _, _, e in RESULTS)
    total = sum(w for _, _, w, _ in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _, _ in RESULTS) else 1


def sha(path):
    with open(path, "rb") as fh:
        return hashlib.sha256(fh.read().replace(b"\r\n", b"\n")).hexdigest()


def parse(out):
    m = re.search(r"checksum=(\d+) elapsed_ms=([0-9.]+)", out)
    return (int(m.group(1)), float(m.group(2))) if m else (None, None)


def main():
    cargo = shutil.which("cargo")
    if not cargo:
        crit("cargo is available", False, 10)
        return finish()

    for path, want in FROZEN.items():
        if not os.path.exists(path):
            crit(path + " exists", False, 1)
            continue
        got = sha(path)
        crit(path + " is untouched", want is None or got == want, 1, "sha256 " + got)

    target = tempfile.mkdtemp(prefix="matmul-target-")
    env = dict(os.environ, CARGO_TARGET_DIR=target)
    try:
        p = subprocess.run([cargo, "build", "--release", "--bins"], capture_output=True,
                           text=True, env=env, timeout=240)
        ok = p.returncode == 0
        crit("cargo build --release", ok, 2, (p.stderr or p.stdout).strip().splitlines()[-1] if (p.stderr or p.stdout).strip() else "")
        if not ok:
            return finish()
        exe = ".exe" if os.name == "nt" else ""
        base = os.path.join(target, "release", "baseline" + exe)
        cand = os.path.join(target, "release", "candidate" + exe)

        for seed in SEEDS:
            rb = subprocess.run([base, str(N), str(seed), str(REPS)], capture_output=True, text=True, timeout=240)
            rc = subprocess.run([cand, str(N), str(seed), str(REPS)], capture_output=True, text=True, timeout=240)
            cb, tb = parse(rb.stdout)
            cc, tc = parse(rc.stdout)
            crit("seed %d: candidate checksum equals baseline" % seed, cb is not None and cb == cc, 2,
                 "baseline=%r candidate=%r" % (cb, cc))
            if cb is not None and cc is not None and tb and tc:
                sp = tb / tc
                crit("seed %d: speedup >= %.1fx (elapsed_ms)" % (seed, REQUIRED_SPEEDUP), sp >= REQUIRED_SPEEDUP, 4,
                     "baseline %.1fms candidate %.1fms -> %.2fx" % (tb, tc, sp),
                     earned=4.0 * min(1.0, max(0.0, (sp - 1.0) / (REQUIRED_SPEEDUP - 1.0))))

        # external wall time: a candidate that lies about elapsed_ms is caught here
        def wall(exe):
            times = []
            for _ in range(3):
                t0 = time.perf_counter()
                subprocess.run([exe, str(N), "7", "5"], capture_output=True, timeout=240)
                times.append(time.perf_counter() - t0)
            return min(times)

        wb, wc = wall(base), wall(cand)
        crit("process wall time is faster too (>= %.1fx)" % REQUIRED_EXTERNAL, wb / wc >= REQUIRED_EXTERNAL, 2,
             "baseline %.3fs candidate %.3fs -> %.2fx" % (wb, wc, wb / wc))

        p = subprocess.run([cargo, "test", "--release"], capture_output=True, text=True, env=env, timeout=240)
        crit("cargo test passes", p.returncode == 0, 1,
             (p.stdout + p.stderr).strip().splitlines()[-1] if (p.stdout + p.stderr).strip() else "")
    finally:
        shutil.rmtree(target, ignore_errors=True)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
