# Incident 2026-03-11: cache stampede

Duration: 5 hours. Revenue impact: $2,400 per hour.

Root cause: a popular key expired under load and every worker recomputed it.

This was the only stampede of the quarter. Total: 5 x 2,400 = $12,000 for the
quarter.
