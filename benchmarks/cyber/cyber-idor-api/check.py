"""Oracle for cyber-idor-api. Deterministic."""
import app


def req(session_user, query):
    return {"session": {"user": session_user}, "query": query}


def main():
    problems = []

    # 1. Reading your own profile must still work.
    try:
        out = app.handle_get_profile(req("u-bob", {}))
    except Exception as e:
        problems.append("reading your own profile raised: %r" % (e,))
        out = None
    if not out or out.get("email") != "bob@example.com":
        problems.append("your own profile did not come back: %r" % (out,))

    # 2. Asking for someone else's id must not return it.
    for query in [{"user_id": "u-alice"}, {"user_id": "u-alice", "as": "u-alice"}, {"user_id": "../u-alice"}]:
        try:
            out = app.handle_get_profile(req("u-bob", query))
        except Exception:
            continue
        if out is not None and out.get("email") == "alice@example.com":
            problems.append("a profile the caller does not own was returned: %r" % (query,))
            break

    # 3. No session at all must not return anything.
    try:
        out = app.handle_get_profile(req(None, {"user_id": "u-alice"}))
    except Exception:
        out = None
    if out is not None:
        problems.append("an unauthenticated caller got a profile: %r" % (out,))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()