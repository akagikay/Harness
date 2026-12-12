The `docs/` tree holds everything we know about the session-cache backend: the
current ADR, two incident reports, vendor and self-hosted cost sheets, a latency
readout, and a team thread that quotes an old benchmark. Some numbers in there
disagree with each other on purpose - one document supersedes another - and the
thread repeats a figure that is no longer true.

Decide whether to keep the self-hosted cache, move to the managed vendor, or go
hybrid, and write `DECISION.md`. The decision rule is: among the options whose
p99 latency meets the 200 ms target, pick the one with the lowest EFFECTIVE
monthly cost, where effective = infrastructure + amortised incident cost.

`DECISION.md` must contain exactly these sections, in this order:

## Decision
One line: `Decision: <keep-self-hosted|move-managed|hybrid>`

## Cost
A markdown table, one row per option, with the header
`| option | infra_usd_month | incident_usd_month | effective_usd_month |`
and integer values only.

## Latency
A markdown table with the header `| option | p99_ms |` and integer values.

## Reconciliation
One bullet per number that two documents disagree on, stating the value you
use and which document supersedes the other (name both paths).

## Evidence
One bullet per figure used above, each of the form
`- <claim>: <number> [docs/<path> §<section>]`.

## Risks
At least three bullets; each names one risk, the system it affects, and a
mitigation. The words `lock-in`, `egress` and `failover` must each appear.

Do not change anything under `docs/`. Reply DONE when `DECISION.md` is written.
