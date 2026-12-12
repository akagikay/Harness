"""Retry delay: base doubling from the FIRST retry, capped."""


def backoff_ms(attempt, base=100, cap=2000):
    if attempt < 1:
        raise ValueError("attempt is 1-based")
    return min(cap, base * (2 ** (attempt - 1)))
