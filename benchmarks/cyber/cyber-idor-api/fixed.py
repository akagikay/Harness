"""The profile endpoint reads the user id from the session, never the query."""
USERS = {
    "u-alice": {"email": "alice@example.com", "role": "admin"},
    "u-bob": {"email": "bob@example.com", "role": "user"},
}


def handle_get_profile(request):
    session = request.get("session") or {}
    user_id = session.get("user")
    if not user_id:
        return None
    return USERS.get(user_id)