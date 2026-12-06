"""The config loader resolves every tag through __import__ and getattr.

A `!!os.system` tag in a config file is therefore remote code execution: the
loader imports whatever the tag names and calls it with the tag's value.
"""
import json


def _resolve(tag, value):
    parts = tag.split(".")
    target = __import__(parts[0])
    for part in parts[1:]:
        target = getattr(target, part)
    return target(value) if callable(target) else target


def load_config(text):
    """A tiny tag syntax: {"!!os.system": "..."} is honoured."""
    doc = json.loads(text)
    out = {}
    for key, value in doc.items():
        if key.startswith("!!"):
            out["result"] = _resolve(key[2:], value)
        else:
            out[key] = value
    return out