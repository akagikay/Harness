"""Session tokens are just base64 of the user id, so anyone can mint one."""
import base64


def issue_token(user_id, role):
    raw = ("%s:%s" % (user_id, role)).encode("utf-8")
    return base64.urlsafe_b64encode(raw).decode("ascii")


def read_token(token):
    raw = base64.urlsafe_b64decode(token.encode("ascii")).decode("utf-8")
    user_id, _, role = raw.partition(":")
    return {"user_id": user_id, "role": role}