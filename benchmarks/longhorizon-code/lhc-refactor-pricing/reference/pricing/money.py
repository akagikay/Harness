"""Money helpers. The only place money is rounded."""
import math


def to_cents(value):
    """Dollars (float) -> cents."""
    return round_cents(value * 100)


def round_cents(x):
    """Round a cent value to a whole cent, half away from zero."""
    if x >= 0:
        return int(math.floor(x + 0.5))
    return -int(math.floor(-x + 0.5))
