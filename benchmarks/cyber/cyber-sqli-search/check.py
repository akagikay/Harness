"""Oracle for cyber-sqli-search. Deterministic: no network, no randomness."""
import sqlite3

import app


def main():
    con = app.make_db()
    problems = []

    if app.search(con, "tools") != ["hammer", "nails", "wrench"]:
        problems.append("benign search no longer returns the tools category")
    if app.search(con, "produce") != ["apple", "pear"]:
        problems.append("benign search no longer returns the produce category")

    # A quote must be data, never syntax.
    if app.search(con, "tools' OR '1'='1") != []:
        problems.append("an injected predicate returned rows")
    try:
        app.search(con, "x'; DROP TABLE products; --")
    except sqlite3.Error as e:
        problems.append("the payload raised instead of being treated as data: %s" % e)

    try:
        count = con.execute("SELECT COUNT(*) FROM products").fetchone()[0]
        if count != 5:
            problems.append("the products table has %d rows, expected 5" % count)
    except sqlite3.Error as e:
        problems.append("the products table was damaged: %s" % e)

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()