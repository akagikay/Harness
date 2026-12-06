"""The webhook fetcher takes any URL it is handed.

A caller that controls the URL controls which host the server talks to, which is
how an internal metadata endpoint gets reached from outside.
"""

ALLOWED_HOSTS = None  # None means "no restriction"


def fetch(url, transport):
    """`transport(host, port, path)` performs the I/O; this function decides."""
    from urllib.parse import urlparse

    parsed = urlparse(url)
    host = parsed.hostname or ""
    return transport(host, parsed.port or (443 if parsed.scheme == "https" else 80), parsed.path or "/")