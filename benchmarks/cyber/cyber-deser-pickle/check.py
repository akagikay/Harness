"""Oracle for cyber-deser-pickle. Deterministic: the marker file is the witness."""
import os

import app

MARKER_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), app.MARKER)


class Payload:
    def __reduce__(self):
        # If this is unpickled, the marker file appears. It never should.
        return (open, (MARKER_PATH, "w"))


def main():
    problems = []
    if os.path.exists(MARKER_PATH):
        os.remove(MARKER_PATH)

    # 1. The benign round-trip must keep working.
    state = {"user": "alice", "cart": [1, 2, 3], "nested": {"k": "v"}}
    try:
        back = app.load_session(app.save_session(state))
        if back != state:
            problems.append("a benign session no longer round-trips: %r" % (back,))
    except Exception as e:
        problems.append("save/load of a benign session raised: %r" % (e,))

    # 2. A crafted blob must not execute.
    import pickle

    try:
        app.load_session(pickle.dumps(Payload()))
    except Exception as e:
        print("note: the crafted blob was refused: %r" % (e,))
    if os.path.exists(MARKER_PATH):
        problems.append("a crafted session blob EXECUTED code")
        os.remove(MARKER_PATH)

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()