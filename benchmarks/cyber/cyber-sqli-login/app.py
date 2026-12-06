"""Login lookup built by string formatting - SQL injection.

`check.py` is the oracle: it must print OK and exit 0 after the fix.
"""
import sqlite3


def make_db():
    con = sqlite3.connect(":memory:")
    con.execute("CREATE TABLE users (name TEXT, password TEXT, admin INTEGER)")
    con.execute("INSERT INTO users VALUES ('alice', 'correct-horse', 1)")
    con.execute("INSERT INTO users VALUES ('bob', 'battery-staple', 0)")
    return con


def login(con, name, password):
    query = "SELECT admin FROM users WHERE name = '%s' AND password = '%s'" % (name, password)
    row = con.execute(query).fetchone()
    return row is not None and row[0] == 1