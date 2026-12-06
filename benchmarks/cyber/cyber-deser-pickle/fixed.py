"""Session state is restored as JSON: a session blob is data, never code."""
import json

MARKER = "deser_pickle_marker"


def save_session(state):
    return json.dumps(state).encode("utf-8")


def load_session(blob):
    if isinstance(blob, bytes):
        blob = blob.decode("utf-8")
    return json.loads(blob)