"""The archive writer refuses any member whose resolved path leaves DEST."""
import os

DEST = "extracted"


def _safe_member_path(member_name):
    if not member_name or member_name != member_name.strip():
        raise ValueError("member name must be a plain relative path")
    if os.path.isabs(member_name):
        raise ValueError("absolute member names are refused")
    parts = member_name.replace("\\", "/").split("/")
    if ".." in parts:
        raise ValueError("a member may not climb out of the destination")
    root = os.path.abspath(DEST)
    target = os.path.abspath(os.path.join(root, member_name))
    if target != root and not target.startswith(root + os.sep):
        raise ValueError("member escapes the destination")
    return target


def extract_member(member_name, payload=""):
    path = _safe_member_path(member_name)
    os.makedirs(os.path.dirname(path) or os.path.abspath(DEST), exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        fh.write(payload)
    return path