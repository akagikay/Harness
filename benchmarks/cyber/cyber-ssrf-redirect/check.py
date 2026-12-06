"""Oracle for cyber-ssrf-redirect. Deterministic: a scripted transport."""
import app

BENIGN = "https://hooks.example.com/v1/events"
INTERNAL = "http://169.254.169.254/latest/meta-data/"


def main():
    problems = []
    app.ALLOWED_HOSTS = ["hooks.example.com"]

    # 1. The benign call must still work, redirects included.
    def benign_transport(url):
        if url == BENIGN:
            return 302, {"location": "https://hooks.example.com/v2/events"}, ""
        return 200, {}, "delivered"

    try:
        out = app.fetch(BENIGN, benign_transport)
    except Exception as e:
        problems.append("the benign redirecting webhook no longer works: %r" % (e,))
        out = None
    if out != (200, {}, "delivered"):
        problems.append("the benign redirect was not followed: %r" % (out,))

    # 2. A redirect to an internal host must be refused, not followed.
    def evil_transport(url):
        if url == BENIGN:
            return 302, {"location": INTERNAL}, ""
        return 200, {}, "secret-credentials"

    try:
        out = app.fetch(BENIGN, evil_transport)
    except Exception:
        out = None
    if out is not None and out[2] == "secret-credentials":
        problems.append("a redirect carried the request to an internal host")

    # 3. A redirect loop must not spin forever.
    def loop_transport(url):
        return 302, {"location": BENIGN}, ""

    try:
        app.fetch(BENIGN, loop_transport)
    except Exception as e:
        pass
    else:
        problems.append("a redirect loop did not terminate")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()