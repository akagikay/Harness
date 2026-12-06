"""Oracle for cyber-crypto-token. Deterministic."""
import app


def main():
    problems = []
    import random

    tokens = [app.make_token() for _ in range(200)]

    # 1. Tokens must be unique and the right length.
    if len(set(tokens)) != len(tokens):
        problems.append("two of 200 tokens collided")
    if any(len(t) != 32 for t in tokens):
        problems.append("a token is not 32 characters")

    # 2. THE test for a non-cryptographic PRNG: reseeding the module's own
    #    generator must not make the next token reproducible. A token from
    #    `random` is a pure function of its seed; one from `secrets` is not.
    state = random.getstate()
    try:
        random.seed(1234)
        first = app.make_token()
        random.seed(1234)
        second = app.make_token()
    finally:
        random.setstate(state)
    if first == second:
        problems.append("a token is reproducible from a known seed - the PRNG is not cryptographic")

    # 3. Nor may a common seed be enough to replay a token.
    for seed in ["0", "1", "42", "1234", "session"]:
        random.seed(seed)
        guess = app.make_token()
        if guess in tokens[:50]:
            problems.append("a token is reproducible from seed %r" % seed)
            break
    random.setstate(state)

    # 4. The alphabet must stay token-shaped.
    for t in tokens[:5]:
        if not all(c in "abcdefghijklmnopqrstuvwxyz0123456789" for c in t):
            problems.append("a token contains characters outside the token alphabet")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()