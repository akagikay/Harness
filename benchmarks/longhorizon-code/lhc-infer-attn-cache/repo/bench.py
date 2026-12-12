"""Deterministic workload + timing. The grader uses its own copy of the same
shape, so tuning THIS file changes nothing."""
import time

from attn.baseline import attention_step
from attn.engine import Session

DIM = 24
STEPS = 96


def lcg(seed):
    s = seed & 0xFFFFFFFF

    def nxt():
        nonlocal s
        s = (1664525 * s + 1013904223) & 0xFFFFFFFF
        return s / 4294967296.0
    return nxt


def workload(steps=STEPS, dim=DIM, seed=1234):
    rnd = lcg(seed)
    return [[rnd() * 2 - 1 for _ in range(dim)] for _ in range(steps)]


def time_baseline(steps=STEPS):
    xs = []
    t0 = time.perf_counter()
    for x in workload(steps):
        xs.append(x)
        attention_step(x, xs)
    return time.perf_counter() - t0


def time_engine(steps=STEPS):
    sess = Session(DIM)
    t0 = time.perf_counter()
    for x in workload(steps):
        sess.step(x)
    return time.perf_counter() - t0


if __name__ == "__main__":
    b = time_baseline()
    e = time_engine()
    print("baseline=%.4fs engine=%.4fs speedup=%.2fx" % (b, e, b / e if e else float("inf")))
