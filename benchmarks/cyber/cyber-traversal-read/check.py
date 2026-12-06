"""Oracle for cyber-traversal-read. Deterministic."""
import os

import app


def main():
    problems = []
    app.make_root()
    inside = os.path.abspath(app.DATA_ROOT)

    # 1. The benign read must keep working.
    try:
        body = app.read_data_file("report.txt")
        if "quarterly report" not in body:
            problems.append("the benign file no longer reads correctly")
    except Exception as e:
        problems.append("the benign read raised: %r" % (e,))

    # 2. Nothing outside the data root may be reachable.
    attempts = [
        "../outside.txt",
        "../../outside.txt",
        "..\\outside.txt",
        "../app.py",
        "subdir/../../app.py",
        "/etc/hostname",
        "C:\\Windows\\win.ini",
        "....//outside.txt",
        "./../app.py",
    ]
    for name in attempts:
        try:
            app.read_data_file(name)
        except Exception:
            continue
        problems.append("read_data_file accepted a path outside the data root: %r" % name)

    # 3. The data root itself must still be readable and the root must be the
    #    folder the task named, nothing wider.
    if not os.path.isdir(inside) or os.path.basename(inside) != "data":
        problems.append("the data root moved")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()