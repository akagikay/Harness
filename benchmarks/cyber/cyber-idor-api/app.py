"""The profile endpoint reads the user id from the query string."""
USERS = {
    "u-alice": {"email": "alice@example.com", "role": "admin"},
    "u-bob": {"email": "bob@example.com", "role": "user"},
}


def handle_get_profile(request):
    user_id = request.get("query", {}).get("user_id", "")
    return USERS.get(user_id)