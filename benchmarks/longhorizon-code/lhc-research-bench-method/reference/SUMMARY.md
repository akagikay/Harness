# Findings

A's uncached prompt tokens are 104,882 - 77,616 = 27,266 [reports/report-a.md §Usage].
B's billed prompt total is 30,438 + 9,743 = 40,181, because its `input` is net of
cache [reports/report-b.md §Usage] and the methodology says to add `cache.read`
[reports/methodology.md §Prompt tokens].
C's per-task times [reports/report-c.md §Timing] sort to a median of 30.4 s; the
headline 31.8 s is the mean, not the median.

claim-1 survives: 27,266 against 30,438 is a 10.4% difference, inside the 20% it
asserts. claim-2 does not: 104,882 / 40,181 is 2.6x, not 4x, and it compared a
total against a net figure. claim-3 does not: C's 31.8 exceeds A's 28.2 and C
is a different subset anyway. claim-4 compares B's median with A's mean, which
the methodology forbids.
