"""Topological ordering, deterministic under the scheduler's tie-break."""


def toposort(tasks):
    remaining = {n: list(t["deps"]) for n, t in tasks.items()}
    order = []
    while remaining:
        ready = [n for n, deps in remaining.items() if not deps]
        if not ready:
            raise ValueError("cycle")
        name = min(ready, key=lambda n: (tasks[n]["priority"], n))
        order.append(name)
        del remaining[name]
        for deps in remaining.values():
            if name in deps:
                deps.remove(name)
    return order
