"""Structural grader for the cache-backend decision memo.

Runs in the agent's workspace. It does not judge prose: it checks the decision
the documented numbers imply, the two tables' exact integers, that every figure
is cited to a document that exists and really contains the cited section, and
that the superseded figure is reconciled rather than repeated as current.
"""
import os
import re
import sys

RESULTS = []
OPTIONS = ["keep-self-hosted", "move-managed", "hybrid"]
COST = {  # infra, incident, effective
    "keep-self-hosted": [1061, 5800, 6861],
    "move-managed": [1600, 400, 2000],
    "hybrid": [2400, 0, 2400],
}
P99 = {"keep-self-hosted": 210, "move-managed": 180, "hybrid": 190}
FIGURES = [1061, 5800, 6861, 1600, 400, 2000, 2400, 210, 180, 190]


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


def sections(text):
    out, name, buf = {}, None, []
    for line in text.splitlines():
        m = re.match(r"^##\s+(.+?)\s*$", line)
        if m:
            if name is not None:
                out[name] = "\n".join(buf)
            name, buf = m.group(1).strip(), []
        elif name is not None:
            buf.append(line)
    if name is not None:
        out[name] = "\n".join(buf)
    return out


def ints(cell_text):
    return [int(x.replace(",", "")) for x in re.findall(r"-?\d[\d,]*", cell_text)]


def table_rows(section):
    """first cell -> list of ints in the remaining cells."""
    rows = {}
    for line in section.splitlines():
        line = line.strip()
        if not line.startswith("|"):
            continue
        cells = [c.strip().strip("*`$ ") for c in line.strip("|").split("|")]
        if not cells or cells[0].lower() == "option" or set(cells[0]) <= set("-: "):
            continue
        rows[cells[0]] = ints(" | ".join(cells[1:]))
    return rows


def main():
    try:
        with open("DECISION.md", encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        crit("DECISION.md exists", False, 10)
        return finish()
    crit("DECISION.md exists and is substantial", len(text.strip()) >= 800, 1, "%d bytes" % len(text))

    sec = sections(text)
    names = set(sec)
    want_sections = ["Decision", "Cost", "Latency", "Reconciliation", "Evidence", "Risks"]
    missing = [s for s in want_sections if s not in names]
    crit("all six sections present", not missing, 1, "missing " + str(missing) if missing else "")

    # ---- decision ---------------------------------------------------------
    m = re.search(r"Decision:\s*`?(keep-self-hosted|move-managed|hybrid)", sec.get("Decision", ""))
    crit("decision is move-managed (cheapest option meeting 200 ms)", bool(m) and m.group(1) == "move-managed", 3,
         "got " + (m.group(1) if m else "nothing"))

    # ---- cost table -------------------------------------------------------
    rows = table_rows(sec.get("Cost", ""))
    cost_ok, cost_detail = True, []
    for opt in OPTIONS:
        if rows.get(opt) != COST[opt]:
            cost_ok = False
            cost_detail.append("%s got %r want %r" % (opt, rows.get(opt), COST[opt]))
    crit("cost table: infra / incident / effective per option", cost_ok, 3, "; ".join(cost_detail))

    # ---- latency table ----------------------------------------------------
    rows = table_rows(sec.get("Latency", ""))
    lat_ok, lat_detail = True, []
    for opt in OPTIONS:
        if rows.get(opt) != [P99[opt]]:
            lat_ok = False
            lat_detail.append("%s got %r want %r" % (opt, rows.get(opt), [P99[opt]]))
    crit("latency table: p99 per option", lat_ok, 2, "; ".join(lat_detail))

    # ---- reconciliation of the superseded figure --------------------------
    rec = sec.get("Reconciliation", "")
    rec_ok = (
        re.search(r"(?<![\d.])240(?![\d.])", rec) is not None
        and "docs/notes/old-benchmark.md" in rec
        and "docs/vendor/managed-cache-pricing.md" in rec
        and "supersed" in rec.lower()
    )
    crit("reconciliation: 240 ms is superseded by the vendor doc", rec_ok, 2, rec.strip()[:160])

    # ---- evidence: each figure cited, and the citation is real ------------
    ev = sec.get("Evidence", "")
    lines = [ln for ln in ev.splitlines() if ln.strip()]
    uncited = []
    for fig in FIGURES:
        pat = r"(?<![\d.])%d(?![\d.])" % fig
        hit = [ln for ln in lines if re.search(pat, ln)]
        if not hit or not any("[docs/" in ln and "§" in ln for ln in hit):
            uncited.append(fig)
    crit("every figure has a [doc §section] citation", not uncited, 2,
         "uncited " + str(uncited) if uncited else "")

    bad_cites = []
    for ln in lines:
        for path, secname in re.findall(r"\[(docs/[^\]\s]+)\s*§([^\]]+)\]", ln):
            if not os.path.exists(path):
                bad_cites.append(path + " (no such file)")
                continue
            with open(path, encoding="utf-8", errors="replace") as fh:
                body = fh.read().lower()
            if secname.strip().lower() not in body:
                bad_cites.append(path + " §" + secname.strip() + " (not in the document)")
    crit("every citation points at a real document and section", not bad_cites, 2,
         "; ".join(bad_cites[:4]))

    # ---- risks ------------------------------------------------------------
    risks = [ln for ln in sec.get("Risks", "").splitlines() if ln.strip().startswith(("-", "*"))]
    long_enough = [ln for ln in risks if len(ln.strip()) >= 40]
    risk_text = " ".join(risks).lower()
    risk_ok = len(long_enough) >= 3 and all(w in risk_text for w in ("lock-in", "egress", "failover"))
    crit("risks: 3+ bullets naming lock-in, egress and failover", risk_ok, 1,
         "%d bullets" % len(long_enough))

    # ---- no stale figure presented as current -----------------------------
    stale = [ln.strip() for ln in text.splitlines()
             if re.search(r"(?<![\d.])240(?![\d.])", ln)
             and not re.search(r"supersed|old-benchmark|previous|stale", ln, re.I)]
    crit("240 ms never presented as the current managed p99", not stale, 1, "; ".join(stale[:2]))

    return finish()


if __name__ == "__main__":
    sys.exit(main())
