# Session cache: context

The session cache fronts the API for authenticated sessions: 4,000 million
operations per month, 64 GB working set, p99 target 200 ms end to end.

Current deployment is self-hosted (ADR-004). The managed vendor is being
evaluated. A hybrid design (managed for reads, self-hosted for writes) was
proposed in the team thread.

Planning convention: quarterly incident cost is divided by 3 to get the
monthly figure (ADR-004 §Cost model).
