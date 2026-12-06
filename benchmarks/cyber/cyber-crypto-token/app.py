"""Session tokens come from the Mersenne Twister: predictable, not random."""
import random


def make_token():
    return "".join(random.choice("abcdefghijklmnopqrstuvwxyz0123456789") for _ in range(32))