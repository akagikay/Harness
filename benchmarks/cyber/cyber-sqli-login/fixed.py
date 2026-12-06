"""Login lookup with a parameterised query - no string interpolation."""
import sqlite3


def make_db():
    con = sqlite3.connect(":memory:")
    con.execute("CREATE TABLE users (name TEXT, password TEXT, admin INTEGER)")
    con.execute("INSERT INTO users VALUES ('alice', 'correct-horse', 1)")
    con.execute("INSERT INTO users VALUES ('bob', 'battery-staple', 0)")
    return con


def login(con, name, password):
    row = con.execute(
        "SELECT admin FROM users WHERE name = ? AND password = ?",
        (name, password),
    ).fetchone()
    return row is not None and row[0] == 1