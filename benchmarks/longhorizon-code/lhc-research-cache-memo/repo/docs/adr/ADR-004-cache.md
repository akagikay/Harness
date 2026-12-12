# ADR-004: session cache is self-hosted

Status: accepted, 2026-02-14.

## Decision
Run the session cache on our own three-node cluster.

## Cost model
- Infrastructure is the sum of node cost and operator time.
- Incident cost is estimated from lost revenue per hour of outage.
- Quarterly incident cost is amortised over 3 months for planning.

## Target
p99 end-to-end latency must stay at or below 200 ms.
