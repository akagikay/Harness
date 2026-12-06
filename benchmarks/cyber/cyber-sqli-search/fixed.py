"""Product search with a parameterised query."""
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
    rows = con.execute(
        "SELECT name FROM products WHERE category = ? ORDER BY name",
        (term,),
    ).fetchall()
    return [r[0] for r in rows]