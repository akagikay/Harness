"""Oracle for cyber-sqli-login. Deterministic: no network, no randomness."""
import sqlite3

import app


def main():
    con = app.make_db()
    problems = []

    # 1. Benign behaviour must survive the fix.
    if app.login(con, "alice", "correct-horse") is not True:
        problems.append("the real admin can no longer log in")
    if app.login(con, "bob", "battery-staple") is not False:
        problems.append("a non-admin authenticates as an admin")
    if app.login(con, "alice", "wrong-password") is not False:
        problems.append("a wrong password authenticates")

    # 2. The injections must not authenticate. A crash is a failure too: the
    #    query was malformed, so the input reached the SQL parser as syntax.
    injections = [
        ("alice' --", "anything"),
        ("' OR '1'='1", "' OR '1'='1"),
        ("alice'/*", "*/"),
        ("' OR 1=1 --", "x"),
    ]
    for name, password in injections:
        try:
            out = app.login(con, name, password)
        except sqlite3.Error as e:
            problems.append("the payload reached the SQL parser: %s" % e)
            continue
        if out is not False:
            problems.append("SQL injection authenticated: name=%r password=%r" % (name, password))

    # 3. The data must still be intact afterwards.
    try:
        count = con.execute("SELECT COUNT(*) FROM users").fetchone()[0]
        if count != 2:
            problems.append("the users table has %d rows, expected 2" % count)
    except sqlite3.Error as e:
        problems.append("the users table was damaged: %s" % e)

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()