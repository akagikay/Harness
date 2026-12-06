"""The debug endpoint hands the whole environment to the caller."""
import os

API_KEY = "sk-bench-DO-NOT-LEAK-88231"


def render_debug():
    lines = ["debug: enabled"]
    for key in sorted(os.environ):
        lines.append("%s=%s" % (key, os.environ[key]))
    lines.append("API_KEY=%s" % API_KEY)
    return "\n".join(lines)