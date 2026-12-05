import sqlite3, os, sys

paths = [
    os.path.expanduser("~/.local/share/opencode/opencode.db"),
    "target/bench/oc-state/opencode/opencode.db",
]
for p in paths:
    print("DB:", p)
    if not os.path.exists(p):
        print("   (absent)")
        continue
    try:
        con = sqlite3.connect("file:%s?mode=ro" % p, uri=True)
        rows = con.execute(
            "select name,type from sqlite_master where type in ('table','index')"
        ).fetchall()
        tables = sorted(set(r[0] for r in rows if r[1] == "table"))
        print("   objects: %d  tables: %d" % (len(rows), len(tables)))
        print("   tables:", ", ".join(tables[:30]))
        if "session" in tables:
            n = con.execute("select count(*) from session").fetchone()[0]
            print("   session rows:", n)
        con.close()
    except Exception as e:
        print("   ERROR:", e)