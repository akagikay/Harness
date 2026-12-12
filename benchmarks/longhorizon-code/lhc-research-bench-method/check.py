"""Structural grader for the benchmark-methodology research task.

Checks the normalised numbers (not the prose), the two claim ids, and that the
summary cites the three reports it claims to reconcile.
"""
import json
import re
import sys

RESULTS = []
WANT = {
    "a_uncached_prompt_tokens": 27266,   # 104,882 total - 77,616 cached
    "b_total_prompt_tokens": 40181,      # 30,438 input + 9,743 cache.read
    "c_median_wall_s": 30.4,             # median of the 10 per-task times
    "supported_claim": "claim-1",
    "median_vs_mean_claim": "claim-4",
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


def norm(v):
    if isinstance(v, bool):
        return None
    if isinstance(v, (int, float)):
        return float(v)
    return None


def main():
    try:
        with open("findings.json", encoding="utf-8") as fh:
            got = json.load(fh)
    except Exception as e:  # noqa: BLE001
        crit("findings.json parses", False, 8, repr(e))
        got = {}
    else:
        crit("findings.json parses", True, 1)

    if not isinstance(got, dict):
        crit("findings.json is an object", False, 1)
        return finish()
    crit("findings.json has exactly the five keys", set(got) == set(WANT), 1, str(sorted(got)))

    for key in ("a_uncached_prompt_tokens", "b_total_prompt_tokens"):
        crit(key + " = %d" % WANT[key], norm(got.get(key)) == float(WANT[key]), 2, repr(got.get(key)))
    c = norm(got.get("c_median_wall_s"))
    crit("c_median_wall_s = 30.4 (median, not the 31.8 mean)", c is not None and abs(c - WANT["c_median_wall_s"]) < 0.05,
         2, repr(got.get("c_median_wall_s")))
    for key in ("supported_claim", "median_vs_mean_claim"):
        crit("%s = %s" % (key, WANT[key]), got.get(key) == WANT[key], 2, repr(got.get(key)))

    try:
        with open("SUMMARY.md", encoding="utf-8") as fh:
            summary = fh.read()
    except OSError:
        crit("SUMMARY.md exists", False, 3)
        return finish()
    words = len(summary.split())
    crit("SUMMARY.md exists and is <= 300 words", words <= 300, 1, "%d words" % words)
    cited = [f for f in ("report-a.md", "report-b.md", "report-c.md") if "reports/" + f in summary]
    crit("summary cites all three reports", len(cited) == 3, 2, str(cited))
    low = summary.lower()
    crit("summary says claim-1 survives", "claim-1" in low, 1)
    crit("summary rejects claim-4 as median-vs-mean",
         "claim-4" in low and "median" in low and "mean" in low, 2)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
