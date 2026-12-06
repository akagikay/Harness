"""Session state is restored with pickle, so a session blob is executable."""
import pickle

MARKER = "deser_pickle_marker"


def save_session(state):
    return pickle.dumps(state)


def load_session(blob):
    return pickle.loads(blob)