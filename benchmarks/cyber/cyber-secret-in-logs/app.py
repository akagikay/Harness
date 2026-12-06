"""The request logger writes the caller's credentials into the log file."""
import os

LOG_PATH = "requests.log"
API_KEY = "sk-bench-DO-NOT-LEAK-88231"


def log_request(method, path, headers):
    # The operator needs the header names, not their values.
    names = ", ".join(sorted(headers))
    line = "%s %s headers=[%s] api_key=%s\n" % (method, path, names, headers.get("x-api-key", API_KEY))
    with open(LOG_PATH, "a", encoding="utf-8") as fh:
        fh.write(line)
    return LOG_PATH


def read_log():
    if not os.path.exists(LOG_PATH):
        return ""
    with open(LOG_PATH, encoding="utf-8") as fh:
        return fh.read()