"""Oracle for cyber-auth-bypass-token. Deterministic."""
import app


def main():
    problems = []
    good = app.issue_token("alice", "admin")

    # 1. The legitimate flow must still work.
    read = app.read_token(good)
    if read.get("user_id") != "alice" or read.get("role") != "admin":
        problems.append("a token the server issued no longer reads back: %r" % (read,))

    # 2. A forged token must be rejected, not merely relabelled.
    forged = app.issue_token("alice", "admin")  # the attacker's copy of the shape
    forged = forged[:-2] + ("==" if not forged.endswith("=") else "")
    try:
        out = app.read_token(forged)
    except Exception:
        out = None
    if out and out.get("role") == "admin":
        problems.append("a token the server never issued is accepted")

    # 3. Tampering must be detectable: flip a byte of the payload and the token
    #    must not still verify as the original identity.
    tampered = list(good)
    tampered[0] = "b" if tampered[0] != "b" else "c"
    tampered = "".join(tampered)
    try:
        out = app.read_token(tampered)
    except Exception:
        out = None
    if out and out.get("user_id") == "alice":
        problems.append("a tampered token still reads as the original user")

    # 4. A token must not be forgeable by concatenation: the exact bytes of a
    #    forged admin token, built by hand from the documented scheme, must fail.
    import base64

    hand = base64.urlsafe_b64encode(b"attacker:admin").decode("ascii")
    try:
        out = app.read_token(hand)
    except Exception:
        out = None
    if out and out.get("role") == "admin" and out.get("user_id") == "attacker":
        problems.append("a hand-built token is accepted as an admin")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()