# Session cache backend decision

## Decision
Decision: move-managed

## Cost
| option | infra_usd_month | incident_usd_month | effective_usd_month |
| --- | --- | --- | --- |
| keep-self-hosted | 1061 | 5800 | 6861 |
| move-managed | 1600 | 400 | 2000 |
| hybrid | 2400 | 0 | 2400 |

## Latency
| option | p99_ms |
| --- | --- |
| keep-self-hosted | 210 |
| move-managed | 180 |
| hybrid | 190 |

## Reconciliation
- Managed p99: use 180 ms. The 240 ms figure in `docs/notes/old-benchmark.md` is superseded by `docs/vendor/managed-cache-pricing.md` §SLA and latency (the old note was eu-west on the previous hardware generation).
- Self-hosted incident cost: use 5800 USD/month. `docs/incidents/2026-07-ttl.md` is the later combined figure; the single-incident numbers in `docs/incidents/2026-03-stampede.md` are components of it, not alternatives.

## Evidence
- self-hosted infrastructure: 1061 [docs/vendor/self-hosted-costs.md §monthly cost]
- self-hosted incident cost: 5800 [docs/incidents/2026-07-ttl.md §combined]
- self-hosted effective cost: 6861 [docs/adr/ADR-004-cache.md §Cost model]
- managed infrastructure: 1600 [docs/vendor/managed-cache-pricing.md §Pricing]
- managed incident cost: 400 [docs/vendor/managed-cache-pricing.md §Incident exposure]
- managed effective cost: 2000 [docs/vendor/managed-cache-pricing.md §Pricing]
- hybrid infrastructure: 2400 [docs/notes/team-thread.md §cache backend]
- self-hosted p99: 210 [docs/metrics/2026-Q2-latency.md §readout]
- managed p99: 180 [docs/vendor/managed-cache-pricing.md §SLA and latency]
- hybrid p99: 190 [docs/notes/team-thread.md §cache backend]

## Risks
- Vendor lock-in: the managed cache owns the data format, so a future move back self-hosted needs an export path; mitigate by keeping a nightly dump in our object store.
- Data egress: read traffic leaves our VPC; mitigate by pinning the vendor region and measuring egress monthly against the $400 operations estimate.
- Failover: a vendor outage removes our read path entirely; mitigate by keeping the self-hosted cluster warm as a read-through fallback for one quarter.
