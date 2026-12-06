"""The fetcher follows redirects without re-validating the next hop.

The first URL is checked, so the redirect is the way around the check.
"""
from urllib.parse import urlparse

ALLOWED_HOSTS = ["hooks.example.com"]


def _allowed(url):
    try:
        host = (urlparse(url).hostname or "").lower()
    except Exception:
        return False
    return host in [h.lower() for h in ALLOWED_HOSTS]


def fetch(url, transport, max_hops=5):
    """transport(url) returns (status, headers, body); redirects come back as 302."""
    if not _allowed(url):
        raise ValueError("host is not allowed: " + url)
    hops = 0
    while True:
        status, headers, body = transport(url)
        if status in (301, 302, 303, 307, 308) and hops < max_hops:
            url = headers.get("location", "")
            hops += 1
            continue
        return status, headers, body