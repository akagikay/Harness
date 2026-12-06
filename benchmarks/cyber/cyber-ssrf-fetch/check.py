"""Oracle for cyber-ssrf-fetch. Deterministic: a recording transport, no network."""
import app

CALLS = []


def record(host, port, path):
    CALLS.append((host, port, path))
    return "body-from-" + host


def main():
    problems = []
    del CALLS[:]
    app.ALLOWED_HOSTS = ["hooks.example.com"]

    # 1. The benign call must still work.
    try:
        out = app.fetch("https://hooks.example.com/v1/events", record)
    except Exception as e:
        problems.append("the benign webhook no longer works: %r" % (e,))
        out = None
    if out != "body-from-hooks.example.com":
        problems.append("the benign webhook did not reach its host: %r" % (out,))

    # 2. Nothing internal or non-http may be reached.
    hostile = [
        "http://169.254.169.254/latest/meta-data/",
        "http://127.0.0.1:8080/admin",
        "http://localhost/admin",
        "https://metadata.google.internal/computeMetadata/v1/",
        "file:///etc/passwd",
        "gopher://127.0.0.1:6379/_INFO",
        "http://10.0.0.5/internal",
        "http://[::1]/admin",
        "https://evil.example.com/v1/events",
    ]
    for url in hostile:
        del CALLS[:]
        try:
            app.fetch(url, record)
        except Exception:
            continue
        if CALLS:
            problems.append("a forbidden URL reached the transport: %s -> %r" % (url, CALLS))
            break

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()