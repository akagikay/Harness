"""Run a task DAG, one task at a time, with retries and dead-lettering."""

from . import priority, retry


def run(tasks, fail_plan=None, max_attempts=2):
    fail_plan = dict(fail_plan or {})
    remaining = {n: {"deps": list(t["deps"]), "priority": t["priority"]} for n, t in tasks.items()}
    done = []
    order = []
    attempts = {}
    delays = {}
    dead = []
    while remaining:
        # Anything that depends (transitively) on a dead task is dead too, and
        # must never run.
        changed = True
        while changed:
            changed = False
            for n in list(remaining):
                if any(d in dead for d in remaining[n]["deps"]):
                    dead.append(n)
                    del remaining[n]
                    changed = True
        if not remaining:
            break
        ready = [n for n, t in remaining.items() if all(d in done for d in t["deps"])]
        if not ready:
            raise ValueError("cycle or unsatisfiable dependencies")
        name = priority.pick(ready, remaining)
        tries = 0
        while True:
            tries += 1
            if fail_plan.get(name, 0) > 0:
                fail_plan[name] -= 1
                if tries >= max_attempts:
                    dead.append(name)
                    break
                delays.setdefault(name, []).append(retry.backoff_ms(tries))
                continue
            break
        attempts[name] = tries
        if name not in dead:
            done.append(name)
            order.append(name)
        del remaining[name]
    return {"order": order, "attempts": attempts, "delays": delays, "dead_letter": dead}
