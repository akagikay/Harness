"""Scene loading."""
import json


def load(path):
    with open(path, encoding="utf-8") as fh:
        raw = json.load(fh)
    return {
        "width": int(raw["width"]),
        "height": int(raw["height"]),
        "background": tuple(raw["background"]),
        "light": {"pos": tuple(raw["light"]["pos"]), "intensity": float(raw["light"]["intensity"])},
        "spheres": [
            {"center": tuple(s["center"]), "radius": float(s["radius"]), "albedo": tuple(s["albedo"])}
            for s in raw["spheres"]
        ],
    }
