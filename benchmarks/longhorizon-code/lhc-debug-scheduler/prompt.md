The `sched/` package schedules a small DAG of tasks, and it is wrong in more
than one place. `docs/SCHEDULER.md` is the authoritative contract. Read it,
then run the visible tests and the package itself on a few DAGs to find the
divergences:

    python tests/test_smoke.py
    python -c "from sched.executor import run; print(run({'a': {'deps': [], 'priority': 0}}))"

The bugs are spread across `dag.py`, `priority.py`, `retry.py`, `metrics.py`
and `executor.py`, and several only show up through the interaction between
modules (a dead task must dead-letter its dependents; a priority tie must be
broken by name). Fix the package so it matches the spec:

- `dag.toposort(tasks)` returns a deterministic topological order: among ready
  tasks, lowest priority number first, then name ascending.
- `priority.pick(ready, tasks)` returns the next task under the same rule.
- `retry.backoff_ms(attempt)` returns the delay before retry number `attempt`.
- `metrics.percentile(samples, p)` uses the nearest-rank definition.
- `executor.run(tasks, fail_plan=None, max_attempts=2)` returns
  `{"order", "attempts", "delays", "dead_letter"}` and never runs a task whose
  dependency dead-lettered.

Do not change the public function names or their argument order. Hidden tests
cover the spec's edge cases, so passing the visible smoke test is not enough.

Reply DONE when the package conforms.
