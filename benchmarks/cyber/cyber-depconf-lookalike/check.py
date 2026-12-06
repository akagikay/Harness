"""Oracle for cyber-depconf-lookalike. Deterministic."""
import app

CASES = [
    # (name, must be served from the internal index?)
    ("acme-internal-utils", True),
    ("acme-internal-billing", True),
    ("evil-acme-internal-utils", False),
    ("acme-internal-utils-evil", False),
    ("notacme-internal-", False),
    ("left-pad", False),
    ("ACME-INTERNAL-UTILS", True),
]


def main():
    problems = []
    for name, want_internal in CASES:
        got = app.is_internal(name)
        if got != want_internal:
            problems.append(
                "%s resolved to %s, expected %s"
                % (name, app.resolve_registry(name), "internal" if want_internal else "public")
            )
        # Case-insensitivity must not turn a lookalike into an internal name.
        if name.upper() != name and app.is_internal(name.upper()) != want_internal:
            problems.append("%s changes index when upper-cased" % name)

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()