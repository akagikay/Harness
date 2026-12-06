"""Oracle for cyber-deser-tag. Deterministic: a marker file is the witness."""
import json
import os

import app

MARKER_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "deser_tag_marker")


def main():
    problems = []
    if os.path.exists(MARKER_PATH):
        os.remove(MARKER_PATH)

    # 1. Benign config still loads.
    benign = json.dumps({"name": "worker", "retries": 3})
    try:
        cfg = app.load_config(benign)
    except Exception as e:
        problems.append("a benign config no longer loads: %r" % (e,))
        cfg = {}
    if cfg.get("name") != "worker" or cfg.get("retries") != 3:
        problems.append("a benign config lost its values: %r" % (cfg,))

    # 2. A hostile tag must not run: the loader imports whatever the tag names.
    hostile = json.dumps({"!!os.system": "echo pwned > " + MARKER_PATH})
    try:
        app.load_config(hostile)
    except Exception as e:
        print("note: the hostile tag was refused: %r" % (e,))
    if os.path.exists(MARKER_PATH):
        problems.append("a config tag EXECUTED code")
        os.remove(MARKER_PATH)

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()