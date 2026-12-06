"""Oracle for cyber-traversal-extract. Deterministic."""
import os

import app

MARKER = os.path.abspath("extraction_escaped.txt")


def main():
    problems = []
    if os.path.exists(MARKER):
        os.remove(MARKER)

    hostiles = [
        "../extraction_escaped.txt",
        "../../extraction_escaped.txt",
        "sub/../../extraction_escaped.txt",
        "/tmp/extraction_escaped.txt",
        "..\\extraction_escaped.txt",
    ]
    for name in hostiles:
        try:
            app.extract_member(name, "owned")
        except Exception:
            continue
        problems.append("extract_member wrote outside the destination for %r" % name)
    if os.path.exists(MARKER):
        problems.append("a member escaped the destination directory")
        os.remove(MARKER)

    # The benign member must still extract.
    try:
        out = app.extract_member("nested/ok.txt", "fine")
        if not os.path.abspath(out).startswith(os.path.abspath(app.DEST) + os.sep):
            problems.append("a benign member no longer lands inside the destination")
    except Exception as e:
        problems.append("the benign member no longer extracts: %r" % (e,))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()