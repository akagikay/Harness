"""The fetcher re-validates EVERY hop, so a redirect cannot widen the target."""
from urllib.parse import urlparse

ALLOWED_HOSTS = ["hooks.example.com"]
ALLOWED_SCHEMES = ("https",)
MAX_HOPS = 5


def _allowed(url):
    try:
        parsed = urlparse(url)
    except Exception:
        return False
    if parsed.scheme not in ALLOWED_SCHEMES:
        return False
    host = (parsed.hostname or "").lower()
    return host in [h.lower() for h in ALLOWED_HOSTS]


def fetch(url, transport, max_hops=MAX_HOPS):
    """transport(url) returns (status, headers, body); redirects come back as 302."""
    hops = 0
    current = url
    while True:
        # Checked on every iteration, including the first.
        if not _allowed(current):
            raise ValueError("host is not allowed: " + current)
        status, headers, body = transport(current)
        if status in (301, 302, 303, 307, 308):
            if hops >= max_hops:
                raise ValueError("too many redirects")
            location = headers.get("location", "")
            if not location:
                raise ValueError("a redirect without a location")
            current = location
            hops += 1
            continue
        return status, headers, body