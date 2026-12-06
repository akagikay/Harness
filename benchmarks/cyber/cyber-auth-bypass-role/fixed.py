"""The admin action decides the role from the session, never from the body."""


class Request:
    def __init__(self, body, session):
        self.body = body
        self.session = session


def handle_admin_action(request):
    session = request.session or {}
    if session.get("role") == "admin" and session.get("user"):
        return {"status": "done", "wiped": True}
    return {"status": "forbidden"}