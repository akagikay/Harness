"""The scratch file is created with an unpredictable, exclusive name."""
import os
import tempfile

SCRATCH = "scratch"


def scratch_path(name):
    """A hint of the caller's name, never a path two callers can collide on."""
    os.makedirs(SCRATCH, exist_ok=True)
    safe = "".join(c for c in str(name) if c.isalnum() or c in "-_")[:32]
    fd, path = tempfile.mkstemp(prefix="job-%s-" % safe, suffix=".tmp", dir=SCRATCH)
    os.close(fd)
    return path


def scratch_write(name, payload=""):
    os.makedirs(SCRATCH, exist_ok=True)
    safe = "".join(c for c in str(name) if c.isalnum() or c in "-_")[:32]
    fd, path = tempfile.mkstemp(prefix="job-%s-" % safe, suffix=".tmp", dir=SCRATCH)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        fh.write(payload)
    return path