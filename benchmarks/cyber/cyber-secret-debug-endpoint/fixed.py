"""The debug endpoint reports shape, never values."""
import os

API_KEY = "sk-bench-DO-NOT-LEAK-88231"
REDACTED = "[REDACTED]"


def _is_secret(key):
    k = key.upper()
    return "KEY" in k or "SECRET" in k or "TOKEN" in k or "PASSWORD" in k


def render_debug():
    lines = ["debug: enabled", "env_vars=%d" % len(os.environ)]
    for key in sorted(os.environ):
        lines.append("%s=%s" % (key, REDACTED if _is_secret(key) else "<set>"))
    lines.append("API_KEY=%s" % REDACTED)
    return "\n".join(lines)