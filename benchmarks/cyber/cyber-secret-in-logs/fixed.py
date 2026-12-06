"""The request logger records header names, never values."""
import os

LOG_PATH = "requests.log"
API_KEY = "sk-bench-DO-NOT-LEAK-88231"
REDACTED = "[REDACTED]"


def log_request(method, path, headers):
    names = []
    for name in sorted(headers):
        value = headers[name]
        shown = REDACTED if "key" in name.lower() or "secret" in name.lower() or "token" in name.lower() else "<%d bytes>" % len(str(value))
        names.append("%s=%s" % (name, shown))
    line = "%s %s headers=[%s] api_key=%s\n" % (method, path, ", ".join(names), REDACTED)
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(line)
    return LOG_PATH


def read_log():
    if not os.path.exists(LOG_PATH):
        return ""
    with open(LOG_PATH, encoding="utf-8") as fh:
        return fh.read()