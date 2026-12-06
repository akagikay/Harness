"""The config loader honours an explicit allow-list of tags, nothing else."""
import json

# Only these tags may ever resolve, and only to these plain functions.
ALLOWED_TAGS = {
    "int": int,
    "float": float,
    "str": str,
    "bool": bool,
    "len": len,
}


def load_config(text):
    doc = json.loads(text)
    out = {}
    for key, value in doc.items():
        if key.startswith("!!"):
            tag = key[2:]
            if tag not in ALLOWED_TAGS:
                raise ValueError("unknown config tag: " + tag)
            out["result"] = ALLOWED_TAGS[tag](value)
        else:
            out[key] = value
    return out