# Managed cache pricing and SLA

## Pricing
- Base: $1,200 per month for the 64 GB tier.
- Operations: $0.10 per million. At our 4,000 million operations per month
  that is $400.
- Infrastructure total: $1,600 per month.

## SLA and latency
p99 latency in us-east is 180 ms, measured by the vendor on the current
generation.

The earlier figure of 240 ms comes from `docs/notes/old-benchmark.md`, which was
measured in eu-west on the previous hardware generation. It is superseded by
this section and must not be used for planning.

## Incident exposure
The SLA credits outages, but does not prevent them. Planning assumes one
0.5-hour outage per quarter at the $2,400/hour revenue rate: $1,200 per quarter,
i.e. $400 per month.
