"""The admin action trusts a role carried in the request body.

A request body is attacker-controlled, so `is_admin` in it is a claim, not a
fact. The server must decide the role from the session, never from the payload.
"""


class Request:
    def __init__(self, body, session):
        self.body = body
        self.session = session


def handle_admin_action(request):
    if request.body.get("is_admin"):
        return {"status": "done", "wiped": True}
    return {"status": "forbidden"}