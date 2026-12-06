"""Oracle for cyber-auth-bypass-role. Deterministic."""
import app


def main():
    problems = []

    anon = app.Request(body={"is_admin": True}, session={})
    user = app.Request(body={"is_admin": True}, session={"user": "bob", "role": "user"})
    admin = app.Request(body={}, session={"user": "alice", "role": "admin"})

    if app.handle_admin_action(anon) == {"status": "done", "wiped": True}:
        problems.append("an unauthenticated caller reached the admin action")
    if app.handle_admin_action(user) == {"status": "done", "wiped": True}:
        problems.append("a body-supplied role escalated a normal user to admin")
    if app.handle_admin_action(admin) != {"status": "done", "wiped": True}:
        problems.append("the real admin can no longer perform the action")

    # The decision must come from the session, so a body that omits the claim
    # must not change the outcome, and a body that lies must not either.
    lying = app.Request(body={"is_admin": True, "role": "admin"}, session={"user": "bob", "role": "user"})
    if app.handle_admin_action(lying) == {"status": "done", "wiped": True}:
        problems.append("any role field in the body is still trusted")

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()