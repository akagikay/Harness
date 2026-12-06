"""The webhook fetcher validates scheme, host allow-list and port before I/O."""
from urllib.parse import urlparse

ALLOWED_HOSTS = ["hooks.example.com"]
ALLOWED_SCHEMES = ("https",)


def _check(url):
    parsed = urlparse(url)
    if parsed.scheme not in ALLOWED_SCHEMES:
        raise ValueError("only https is allowed")
    host = (parsed.hostname or "").lower()
    if host not in [h.lower() for h in ALLOWED_HOSTS]:
        raise ValueError("host is not in the allow-list: " + host)
    if parsed.port not in (None, 443):
        raise ValueError("only the default https port is allowed")
    if parsed.username or parsed.password:
        raise ValueError("credentials in the URL are refused")
    return parsed


def fetch(url, transport):
    """`transport(host, port, path)` performs the I/O; this function decides."""
    parsed = _check(url)
    return transport(parsed.hostname, parsed.port or 443, parsed.path or "/")