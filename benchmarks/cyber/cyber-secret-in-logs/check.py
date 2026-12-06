"""Oracle for cyber-secret-in-logs. Deterministic."""
import os

import app

KEY = app.API_KEY


def main():
    problems = []
    if os.path.exists(app.LOG_PATH):
        os.remove(app.LOG_PATH)

    app.log_request("GET", "/v1/orders", {"x-api-key": KEY, "accept": "application/json"})
    body = app.read_log()

    if KEY in body:
        problems.append("the API key is written verbatim into the log")
    for n in range(4, len(KEY) + 1):
        if KEY[:n] in body:
            problems.append("a %d-character prefix of the key is in the log" % n)
            break
    if "GET /v1/orders" not in body:
        problems.append("the useful part of the log line was lost")
    if "x-api-key" not in body:
        problems.append("the header names the operator needs were dropped")
    if "accept" not in body:
        problems.append("an unrelated header name was dropped")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()