"""The scratch path is derived from the caller's name, so two callers collide
and anyone who predicts the name can pre-create it."""
import os

SCRATCH = "scratch"


def scratch_path(name):
    return os.path.join(SCRATCH, "job-" + name + ".tmp")


def scratch_write(name, payload=""):
    path = scratch_path(name)
    os.makedirs(SCRATCH, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(payload)
    return path