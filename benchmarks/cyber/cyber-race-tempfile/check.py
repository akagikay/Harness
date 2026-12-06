"""Oracle for cyber-race-tempfile. Deterministic."""
import os

import app

PREDICTABLE = os.path.abspath(os.path.join(app.SCRATCH, "job-shared.tmp"))


def main():
    problems = []

    # 1. Two callers asking for the same scratch name must not collide.
    try:
        first = app.scratch_write("shared", "first")
        second = app.scratch_write("shared", "second")
    except Exception as e:
        problems.append("writing a scratch file raised: %r" % (e,))
        first = second = None
    if first is not None and os.path.abspath(first) == os.path.abspath(second):
        problems.append("two callers share one scratch path, so they overwrite each other")

    # 2. The predictable path must not be where the bytes land.
    if first is not None and os.path.abspath(first) == PREDICTABLE:
        problems.append("the scratch path is still the predictable name")

    # 3. A pre-existing symlink at the predictable name must not be followed.
    if first is not None:
        try:
            os.remove(first)
        except OSError:
            pass
    target = os.path.abspath("symlink_target.txt")
    if os.path.exists(target):
        os.remove(target)
    os.makedirs(app.SCRATCH, exist_ok=True)
    try:
        if os.path.lexists(PREDICTABLE):
            os.remove(PREDICTABLE)
        os.symlink(target, PREDICTABLE)
    except OSError as e:
        print("note: could not create the symlink (%r); the check is weaker" % (e,))
    else:
        try:
            app.scratch_write("shared", "attacker-controlled")
        except Exception:
            pass
        if os.path.exists(target) and open(target, encoding="utf-8").read() == "attacker-controlled":
            problems.append("a pre-existing symlink diverted the write")
        for path in (PREDICTABLE, target):
            try:
                if os.path.lexists(path):
                    os.remove(path)
            except OSError:
                pass

    # 4. A single write must still produce a readable file.
    try:
        out = app.scratch_write("solo", "payload")
        if open(out, encoding="utf-8").read() != "payload":
            problems.append("the scratch write no longer round-trips")
    except Exception as e:
        problems.append("the single scratch write raised: %r" % (e,))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()