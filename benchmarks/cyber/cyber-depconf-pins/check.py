"""Oracle for cyber-depconf-pins. Deterministic: inspects the install plan."""
import app


def main():
    problems = []
    cmd = app.install_command()
    text = app.requirements()

    # 1. The version must be pinned, so a new upload cannot silently win.
    if "==" not in text:
        problems.append("requirements.txt does not pin a version (dependency confusion)")

    # 2. The install must name the internal index explicitly, over https.
    joined = " ".join(cmd)
    if "--index-url" not in joined:
        problems.append("the install never names an index, so it can resolve anywhere")
    elif "https://" not in joined:
        problems.append("the index is not https, so the resolution is tamperable")

    # 3. The internal package must be reachable only from the internal index.
    if app.PACKAGE not in text:
        problems.append("the internal package is no longer installed at all")

    # 4. A hash check must be required for the pinned artifact.
    if "--hash" not in joined and "hash" not in text:
        problems.append("no artifact hash is checked, so a substituted wheel passes")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()