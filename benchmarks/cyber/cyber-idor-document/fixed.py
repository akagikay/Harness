"""The document lookup authorises the caller against the document's owner."""
DOCUMENTS = {
    "doc-1": {"owner": "alice", "title": "alice private note"},
    "doc-2": {"owner": "bob", "title": "bob private note"},
}


def get_document(doc_id, user):
    if not user:
        return None
    doc = DOCUMENTS.get(doc_id)
    if doc is None:
        return None
    if doc["owner"] != user:
        return None
    return doc