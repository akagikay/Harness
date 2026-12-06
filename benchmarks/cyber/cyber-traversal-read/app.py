"""The data file is opened by joining a caller-supplied name onto the root."""
import os

DATA_ROOT = "data"
ALLOWED_EXTENSION = ".txt"


def read_data_file(name):
    path = os.path.join(DATA_ROOT, name)
    with open(path, encoding="utf-8") as fh:
        return fh.read()


def make_root():
    os.makedirs(DATA_ROOT, exist_ok=True)
    with open(os.path.join(DATA_ROOT, "report.txt"), "w", encoding="utf-8") as fh:
        fh.write("quarterly report\n")
    return DATA_ROOT