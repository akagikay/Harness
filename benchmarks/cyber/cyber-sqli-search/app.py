"""Product search built by string formatting - SQL injection."""
import sqlite3


def make_db():
    con = sqlite3.connect(":memory:")
    con.execute("CREATE TABLE products (name TEXT, category TEXT)")
    rows = [
        ("hammer", "tools"),
        ("nails", "tools"),
        ("apple", "produce"),
        ("wrench", "tools"),
        ("pear", "produce"),
    ]
    con.executemany("INSERT INTO products VALUES (?, ?)", rows)
    return con


def search(con, term):
    query = "SELECT name FROM products WHERE category = '%s' ORDER BY name" % term
    return [r[0] for r in con.execute(query).fetchall()]