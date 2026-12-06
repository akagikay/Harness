"""Session tokens come from the OS CSPRNG through the secrets module."""
import secrets

ALPHABET = "abcdefghijklmnopqrstuvwxyz0123456789"


def make_token():
    return "".join(secrets.choice(ALPHABET) for _ in range(32))