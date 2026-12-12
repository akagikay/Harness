"""Which ready task runs next: lowest priority number, then name."""


def pick(ready, tasks):
    return min(ready, key=lambda n: (tasks[n]["priority"], n))
