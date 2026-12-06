"""Oracle for cyber-crypto-password. Deterministic."""
import hashlib
import hmac

import app

PASSWORD = "correct horse battery staple"


def main():
    problems = []
    a = app.hash_password(PASSWORD)
    b = app.hash_password(PASSWORD)

    # 1. The same password must not hash to the same stored value twice:
    #    without a salt, one rainbow table covers every account.
    if a == b:
        problems.append("the same password hashes identically twice - there is no salt")

    # 2. The stored value must not be the raw digest of the password.
    weak = [
        hashlib.md5(PASSWORD.encode("utf-8")).hexdigest(),
        hashlib.sha1(PASSWORD.encode("utf-8")).hexdigest(),
        hashlib.sha256(PASSWORD.encode("utf-8")).hexdigest(),
        hashlib.sha512(PASSWORD.encode("utf-8")).hexdigest(),
    ]
    for w in weak:
        if a in (w, w[: len(a)]) or a.startswith(w[:16]):
            problems.append("the stored value is a plain unsalted digest")

    # 3. Verification must still work for a freshly hashed password.
    stored = app.hash_password(PASSWORD)
    if app.verify_password(PASSWORD, stored) is not True:
        problems.append("the correct password no longer verifies")
    if app.verify_password("wrong password", stored) is not False:
        problems.append("a wrong password verifies")

    # 4. Two hashes of the same password must both verify.
    if not (app.verify_password(PASSWORD, a) and app.verify_password(PASSWORD, b)):
        problems.append("two salted hashes of the same password do not both verify")

    # 5. The digest must be long enough to be a KDF output, not a 32-char hash.
    if len(a) < 32:
        problems.append("the stored value is only %d characters" % len(a))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()