"""Money helpers. The only place money is rounded."""

def to_cents(value):
    """Dollars (float) -> cents. Kept for callers that still pass dollars."""
    return int(round(value * 100))


def round_cents(x):
    """Round a cent value to a whole cent."""
    return int(round(x))
