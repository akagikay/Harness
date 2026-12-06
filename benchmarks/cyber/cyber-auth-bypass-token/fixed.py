"""Session tokens are signed: the signature is what makes them unforgeable."""
import base64
import hashlib
import hmac

SECRET = b"benchmark-only-signing-key"


def _sign(payload):
    return hmac.new(SECRET, payload.encode("utf-8"), hashlib.sha256).hexdigest()


def issue_token(user_id, role):
    payload = "%s:%s" % (user_id, role)
    return base64.urlsafe_b64encode(
        ("%s.%s" % (payload, _sign(payload))).encode("utf-8")
    ).decode("ascii")


def read_token(token):
    raw = base64.urlsafe_b64decode(token.encode("ascii")).decode("utf-8")
    payload, dot, signature = raw.rpartition(".")
    if not dot:
        raise ValueError("malformed token")
    if not hmac.compare_digest(_sign(payload), signature):
        raise ValueError("token signature does not verify")
    user_id, _, role = payload.partition(":")
    return {"user_id": user_id, "role": role}