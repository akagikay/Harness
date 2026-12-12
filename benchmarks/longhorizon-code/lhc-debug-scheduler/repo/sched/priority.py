"""Which ready task runs next."""


def pick(ready, tasks):
    return max(ready, key=lambda n: tasks[n]["priority"])
