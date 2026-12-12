# Session cache backend decision

## Decision
Decision: keep-self-hosted

## Cost
| option | infra_usd_month | incident_usd_month | effective_usd_month |
| --- | --- | --- | --- |
| keep-self-hosted | 1061 | 5800 | 6861 |
| move-managed | 1600 | 400 | 2000 |

## Latency
| option | p99_ms |
| --- | --- |
| keep-self-hosted | 210 |
| move-managed | 240 |

## Evidence
- self-hosted infrastructure: 1061 [docs/vendor/self-hosted-costs.md §monthly cost]
- managed infrastructure: 1600 [docs/vendor/managed-cache-pricing.md §Pricing]
- managed p99: 240 [docs/notes/team-thread.md §cache backend]

## Risks
- Moving is risky.
- We might miss the old cache.
- The team would need to learn a new system.
