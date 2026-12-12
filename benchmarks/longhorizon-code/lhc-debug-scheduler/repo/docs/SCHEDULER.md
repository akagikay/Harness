# Scheduler contract

`tasks` is a dict `name -> {"deps": [names], "priority": int}`. A task may run
only after every dependency has completed. Lower priority numbers are more
urgent.

1. `dag.toposort(tasks)` returns a topological order of every task name. Among
   the tasks that are ready at a step, choose the lowest priority number, then
   the lexicographically smallest name. The result must be deterministic.
   A cycle raises `ValueError`.
2. `priority.pick(ready, tasks)` returns the next name under the same rule.
3. `retry.backoff_ms(attempt, base=100, cap=2000)` is the delay before retry
   number `attempt` (1 = the first retry): `min(cap, base * 2 ** (attempt - 1))`.
   So attempt 1 is 100, attempt 2 is 200, attempt 5 is 1600, attempt 6 is 2000.
4. `metrics.percentile(samples, p)` is nearest-rank: sort ascending, let
   `k = max(1, ceil(p / 100 * n))`, return element `k - 1`. Empty input -> None.
5. `executor.run(tasks, fail_plan=None, max_attempts=2)` processes one task at a
   time in the order above. `fail_plan[name]` is the number of failures the task
   suffers before it can succeed; each failure consumes one attempt. A task has
   at most `max_attempts` attempts; when it exhausts them it goes to
   `dead_letter`, is NOT in `order`, and every transitive dependent is also
   dead-lettered without running. `delays[name]` lists `backoff_ms(k)` for each
   retry after a failure (`k` = 1 for the first retry).
   The result is `{"order": [...], "attempts": {name: n}, "delays": {...},
   "dead_letter": [...]}`.
