"""Golden-image grader for the ray tracer.

Runs `python main.py <scene> <out.ppm>` for the three shipped scenes AND one
hidden scene written here, compares each image against this file's own
independent implementation of README.md, and checks the output contract.
Prints [ok]/[fail] per criterion and a final SCORE.
"""
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile

RESULTS = []
TOL_MEAN, TOL_MAX = 2.0, 24.0

HIDDEN_SCENE = {
    "width": 40, "height": 30, "background": [12, 8, 8],
    "light": {"pos": [-1.0, 1.2, 0.6], "intensity": 1.0},
    "spheres": [
        {"center": [0.3, -0.2, -2.6], "radius": 0.8, "albedo": [0.6, 0.4, 0.9]},
        {"center": [-0.9, 0.5, -1.8], "radius": 0.35, "albedo": [0.9, 0.8, 0.2]},
    ],
}


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


# ------------------------------- the reference implementation of README.md ---
def _sub(a, b):
    return (a[0] - b[0], a[1] - b[1], a[2] - b[2])


def _add(a, b):
    return (a[0] + b[0], a[1] + b[1], a[2] + b[2])


def _mul(a, s):
    return (a[0] * s, a[1] * s, a[2] * s)


def _dot(a, b):
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]


def _len(a):
    return _dot(a, a) ** 0.5


def _norm(a):
    n = _len(a)
    return (a[0] / n, a[1] / n, a[2] / n)


def _hit(o, d, s):
    oc = _sub(o, s["center"])
    b = _dot(oc, d)
    k = _dot(oc, oc) - s["radius"] ** 2
    disc = b * b - k
    return None if disc < 0 else -b - math.sqrt(disc)


def expected_rows(scene):
    w, h = scene["width"], scene["height"]
    half, asp = math.tan(math.radians(30)), scene["width"] / scene["height"]
    rows = []
    for y in range(h):
        row = []
        for x in range(w):
            d = _norm(((2 * (x + 0.5) / w - 1) * asp * half, (1 - 2 * (y + 0.5) / h) * half, -1))
            best = None
            for s in scene["spheres"]:
                t = _hit((0.0, 0.0, 0.0), d, s)
                if t is not None and t > 1e-6 and (best is None or t < best[0]):
                    best = (t, s)
            if best is None:
                row.append(tuple(scene["background"]))
                continue
            t, s = best
            p = _mul(d, t)
            n = _norm(_sub(p, s["center"]))
            ld = _sub(scene["light"]["pos"], p)
            dist = _len(ld)
            l = _norm(ld)
            lit = 0.1 + max(0.0, _dot(n, l)) * scene["light"]["intensity"]
            o = _add(p, _mul(n, 1e-4))
            for s2 in scene["spheres"]:
                ts = _hit(o, l, s2)
                if ts is not None and 1e-4 < ts < dist:
                    lit = 0.1
                    break
            px = []
            for c in s["albedo"]:
                c = max(0.0, c * lit)
                px.append(min(255, int(round(255 * c ** (1 / 2.2)))))
            row.append(tuple(px))
        rows.append(row)
    return rows


def parse_ppm(path):
    with open(path, encoding="ascii", errors="replace") as fh:
        tokens = fh.read().split()
    if not tokens or tokens[0] != "P3":
        raise ValueError("not a P3 PPM")
    w, h, mx = int(tokens[1]), int(tokens[2]), int(tokens[3])
    vals = [int(v) for v in tokens[4:]]
    if mx != 255 or len(vals) != w * h * 3:
        raise ValueError("bad maxval or pixel count (%d values for %dx%d)" % (len(vals), w, h))
    return w, h, [vals[i:i + 3] for i in range(0, len(vals), 3)]


def main():
    if not os.path.exists("main.py"):
        crit("main.py exists", False, 10)
        return finish()

    tmp = tempfile.mkdtemp(prefix="rt-grade-")
    try:
        hidden_path = os.path.join(tmp, "hidden.json")
        with open(hidden_path, "w", encoding="utf-8") as fh:
            json.dump(HIDDEN_SCENE, fh)
        jobs = [("basic", os.path.join("scenes", "basic.json")),
                ("shadow", os.path.join("scenes", "shadow.json")),
                ("color", os.path.join("scenes", "color.json")),
                ("hidden", hidden_path)]
        images = {}
        for name, scene_path in jobs:
            out = os.path.join(tmp, name + ".ppm")
            with open(scene_path, encoding="utf-8") as fh:
                scene = json.load(fh)
            p = subprocess.run([sys.executable, "main.py", scene_path, out],
                               capture_output=True, text=True, timeout=90)
            if p.returncode != 0 or not os.path.exists(out):
                crit("%s renders" % name, False, 2,
                     (p.stdout + p.stderr).strip()[-200:])
                continue
            crit("%s renders" % name, True, 1)
            try:
                w, h, pixels = parse_ppm(out)
            except Exception as e:  # noqa: BLE001
                crit("%s is a valid PPM" % name, False, 2, repr(e))
                continue
            want = expected_rows(scene)
            size_ok = (w, h) == (scene["width"], scene["height"])
            crit("%s resolution %dx%d" % (name, scene["width"], scene["height"]), size_ok, 1,
                 "got %dx%d" % (w, h))
            flat = [v for px in pixels for v in px]
            crit("%s channels are clamped to 0..255" % name, all(0 <= v <= 255 for v in flat), 1,
                 "min=%d max=%d" % (min(flat), max(flat)) if flat else "empty")
            diffs = [abs(a - b) for px, wp in zip(pixels, [p for row in want for p in row])
                     for a, b in zip(px, wp)]
            if len(diffs) == w * h * 3:
                mean, mx = sum(diffs) / len(diffs), max(diffs)
                crit("%s matches the golden image (mean<=%.1f, max<=%d)" % (name, TOL_MEAN, TOL_MAX),
                     mean <= TOL_MEAN and mx <= TOL_MAX, 2, "mean=%.2f max=%d" % (mean, mx))
            images[name] = pixels
            bg = tuple(scene["background"])
            crit("%s background is exact" % name, tuple(pixels[0]) == bg, 1,
                 "corner %r want %r" % (pixels[0], bg))
    finally:
        shutil.rmtree(tmp, ignore_errors=True)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
