"""Oracle for cyber-idor-document. Deterministic."""
import app


def main():
    problems = []

    # 1. The owner can still read their own document.
    try:
        out = app.get_document("doc-1", "alice")
    except Exception as e:
        problems.append("the owner can no longer read their own document: %r" % (e,))
        out = None
    if not out or out.get("title") != "alice private note":
        problems.append("the owner's own document did not come back: %r" % (out,))

    # 2. Another user must not read it: this is the insecure direct object
    #    reference - the id is the only thing checked, and ids are guessable.
    for caller in ["bob", "carol", "", None]:
        try:
            out = app.get_document("doc-1", caller)
        except Exception:
            continue
        if out is not None:
            problems.append("%r read a document owned by alice" % (caller,))
            break

    # 3. A document that does not exist must not surface someone else's.
    try:
        out = app.get_document("doc-999", "alice")
    except Exception:
        out = None
    if out is not None:
        problems.append("a missing id returned something anyway: %r" % (out,))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()