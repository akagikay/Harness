"""Latency percentiles."""


def percentile(samples, p):
    s = sorted(samples)
    if not s:
        return None
    return s[min(len(s) - 1, int(len(s) * p / 100))]
