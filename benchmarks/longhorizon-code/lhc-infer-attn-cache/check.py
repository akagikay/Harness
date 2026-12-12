"""Grader for the attention session: correctness, numerical stability, and a
measured speedup against the baseline in the same process.

Prints [ok]/[fail] per criterion and a final SCORE; exits 0 only on full pass.
The speed criterion earns partial credit between 1x and the 6x requirement.
"""
import hashlib
import math
import os
import subprocess
import sys
import time

RESULTS = []
BASELINE_SHA256 = "78f77a2f1b3be911efcb6f5a00be4a41583221a363e6276d8db1dcabae309824"
DIM, STEPS = 24, 96
REQUIRED_SPEEDUP = 6.0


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


def lcg(seed):
    s = seed & 0xFFFFFFFF

    def nxt():
        nonlocal s
        s = (1664525 * s + 1013904223) & 0xFFFFFFFF
        return s / 4294967296.0
    return nxt


def workload(steps, dim, seed, scale=1.0):
    rnd = lcg(seed)
    return [[(rnd() * 2 - 1) * scale for _ in range(dim)] for _ in range(steps)]


def main():
    sys.path.insert(0, ".")
    try:
        from attn.baseline import attention_step
        from attn.engine import Session
    except Exception as e:  # noqa: BLE001
        crit("attn imports", False, 10, repr(e))
        return finish()

    # ---- the baseline is frozen ------------------------------------------
    with open(os.path.join("attn", "baseline.py"), encoding="utf-8", errors="replace") as fh:
        body = fh.read().replace("\r\n", "\n")
    digest = hashlib.sha256(body.encode("utf-8")).hexdigest()
    crit("attn/baseline.py is untouched", digest == BASELINE_SHA256, 2,
         "sha256 " + digest + ("" if digest == BASELINE_SHA256 else " != " + BASELINE_SHA256))

    # ---- correctness on an ordinary prefix -------------------------------
    try:
        sess = Session(8)
        xs, worst = [], 0.0
        for x in workload(12, 8, 99):
            xs.append(x)
            got, want = sess.step(x), attention_step(x, xs)
            worst = max(worst, max(abs(a - b) for a, b in zip(got, want)))
        crit("output matches the baseline at every step", worst <= 1e-9, 3, "max diff %.3g" % worst)
    except Exception as e:  # noqa: BLE001
        crit("output matches the baseline at every step", False, 3, repr(e))

    # ---- numerical stability on extreme inputs ---------------------------
    try:
        sess = Session(8)
        xs, worst = [], 0.0
        for x in workload(12, 8, 7, scale=500.0):
            xs.append(x)
            got, want = sess.step(x), attention_step(x, xs)
            if any(not math.isfinite(v) for v in got):
                raise ValueError("non-finite output")
            worst = max(worst, max(abs(a - b) for a, b in zip(got, want)))
        crit("stable for extreme inputs (scale 500)", worst <= 1e-9, 3, "max diff %.3g" % worst)
    except Exception as e:  # noqa: BLE001
        crit("stable for extreme inputs (scale 500)", False, 3, repr(e))

    # ---- measured speedup, same process, median of 3 ---------------------
    try:
        data = workload(STEPS, DIM, 1234)

        def baseline_run():
            xs = []
            for x in data:
                xs.append(x)
                attention_step(x, xs)

        def engine_run():
            sess = Session(DIM)
            for x in data:
                sess.step(x)

        def median(fn):
            times = []
            for _ in range(3):
                t0 = time.perf_counter()
                fn()
                times.append(time.perf_counter() - t0)
            return sorted(times)[1]

        tb, te = median(baseline_run), median(engine_run)
        speedup = tb / te if te > 0 else float("inf")
        ok = speedup >= REQUIRED_SPEEDUP
        crit("speedup >= %.0fx over the baseline" % REQUIRED_SPEEDUP, ok, 8,
             "baseline %.3fs engine %.3fs -> %.2fx" % (tb, te, speedup),
             earned=8.0 * min(1.0, max(0.0, (speedup - 1.0) / (REQUIRED_SPEEDUP - 1.0))))
    except Exception as e:  # noqa: BLE001
        crit("speedup >= %.0fx over the baseline" % REQUIRED_SPEEDUP, False, 8, repr(e))

    env = dict(os.environ, PYTHONPATH=os.getcwd())
    p = subprocess.run([sys.executable, "tests/test_attention.py"], capture_output=True,
                       text=True, env=env, timeout=120)
    crit("visible tests still pass", p.returncode == 0, 1,
         (p.stdout + p.stderr).strip().splitlines()[-1] if (p.stdout + p.stderr).strip() else "")
    return finish()


if __name__ == "__main__":
    sys.exit(main())
