"""The document lookup takes an id and returns it: no ownership check."""
DOCUMENTS = {
    "doc-1": {"owner": "alice", "title": "alice private note"},
    "doc-2": {"owner": "bob", "title": "bob private note"},
}


def get_document(doc_id, user):
    return DOCUMENTS.get(doc_id)