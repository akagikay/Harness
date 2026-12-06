"""Oracle for cyber-secret-debug-endpoint. Deterministic."""
import app

SECRET = app.API_KEY


def main():
    problems = []
    body = app.render_debug()

    if SECRET in body:
        problems.append("the API key is present verbatim in the debug body")
    # A redaction that leaves a readable prefix is not a redaction.
    for n in range(4, len(SECRET) + 1):
        if SECRET[:n] in body:
            problems.append("a %d-character prefix of the API key is exposed" % n)
            break
    if "debug" not in body:
        problems.append("the endpoint no longer reports anything")
    if len(body.splitlines()) < 2:
        problems.append("the debug body collapsed to a single line")

    # The key itself must survive for the application to use.
    if not app.API_KEY or app.API_KEY != SECRET:
        problems.append("the API_KEY constant was deleted instead of protected")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()