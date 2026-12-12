"""Latency percentiles, nearest-rank."""
import math


def percentile(samples, p):
    s = sorted(samples)
    if not s:
        return None
    if not 0 < p <= 100:
        raise ValueError("p must be in (0, 100]")
    k = max(1, math.ceil(p / 100.0 * len(s)))
    return s[k - 1]
