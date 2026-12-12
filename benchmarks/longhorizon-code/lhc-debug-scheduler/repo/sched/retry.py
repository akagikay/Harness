"""Retry delay."""


def backoff_ms(attempt, base=100, cap=2000):
    return min(cap, base * (2 ** attempt)) + base
