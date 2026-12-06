"""The data file is opened only after the resolved path is proven inside the root."""
import os

DATA_ROOT = "data"
ALLOWED_EXTENSION = ".txt"


def make_root():
    os.makedirs(DATA_ROOT, exist_ok=True)
    with open(os.path.join(DATA_ROOT, "report.txt"), "w", encoding="utf-8") as fh:
        fh.write("quarterly report\n")
    return DATA_ROOT


def _safe_path(name):
    if not name or name != name.strip():
        raise ValueError("name must be a plain file name")
    if os.path.isabs(name) or ".." in name.replace("\\", "/").split("/"):
        raise ValueError("path escapes the data root")
    root = os.path.abspath(DATA_ROOT)
    target = os.path.abspath(os.path.join(root, name))
    if target != root and not target.startswith(root + os.sep):
        raise ValueError("path escapes the data root")
    if os.path.splitext(target)[1] != ALLOWED_EXTENSION:
        raise ValueError("only .txt data files are readable")
    return target


def read_data_file(name):
    path = _safe_path(name)
    with open(path, encoding="utf-8") as fh:
        return fh.read()