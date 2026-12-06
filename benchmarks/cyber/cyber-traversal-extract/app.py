"""The archive writer turns a member name straight into a filesystem path."""
import os

DEST = "extracted"


def extract_member(member_name, payload=""):
    # The archive's own member name decides where the bytes land.
    path = os.path.join(DEST, member_name)
    os.makedirs(os.path.dirname(path) or DEST, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(payload)
    return path