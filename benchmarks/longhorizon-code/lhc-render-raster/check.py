"""Golden-image grader for the software rasterizer.

Runs the binary on the three shipped scenes and one hidden scene, re-renders
each with this file's own implementation of README.md, and compares both the
image (with tolerance) and the reported rendered/culled counts (exactly).
"""
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile

RESULTS = []
TOL_MEAN, TOL_MAX = 0.5, 4.0
BG = (12, 18, 24)

HIDDEN = """size 40 32
tri -0.9 0.9 0.6  0.9 0.9 0.6  0.0 -0.9 0.6  200 60 60
tri -0.7 0.4 0.1  0.8 0.2 0.1  -0.2 -0.6 0.1  60 200 60
tri -0.2 0.2 0.9  0.5 0.7 0.9  0.1 -0.5 0.9  60 60 200
tri 0.0 0.0 0.05  -0.3 0.4 0.05  0.3 0.4 0.05  200 200 60
tri 0.5 0.7 0.3  0.2 0.1 0.3  0.8 -0.2 0.3  200 60 200
"""


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


# ------------------------------- reference implementation of README.md ------
def parse_scene(text):
    w = h = 0
    tris = []
    for raw in text.splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        if parts[0] == "size":
            w, h = int(parts[1]), int(parts[2])
        elif parts[0] == "tri":
            nums = [float(x) for x in parts[1:10]]
            color = tuple(int(x) for x in parts[10:13])
            tris.append(([(nums[0], nums[1], nums[2]), (nums[3], nums[4], nums[5]),
                          (nums[6], nums[7], nums[8])], color))
    return w, h, tris


def project(w, h, x, y):
    return ((x + 1.0) * 0.5 * (w - 1.0), (1.0 - y) * 0.5 * (h - 1.0))


def edge(a, b, p):
    return (b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0])


def reference(text):
    w, h, tris = parse_scene(text)
    img = [BG] * (w * h)
    depth = [1.0] * (w * h)
    rendered = culled = 0
    for vs, color in tris:
        p = [project(w, h, x, y) for x, y, _ in vs]
        a2 = (p[1][0] - p[0][0]) * (p[2][1] - p[0][1]) - (p[2][0] - p[0][0]) * (p[1][1] - p[0][1])
        if a2 <= 0.0:
            culled += 1
            continue
        rendered += 1
        z = (vs[0][2] + vs[1][2] + vs[2][2]) / 3.0
        xs = [q[0] for q in p]
        ys = [q[1] for q in p]
        x0, x1 = max(0, math.floor(min(xs)) - 1), min(w, math.ceil(max(xs)) + 1)
        y0, y1 = max(0, math.floor(min(ys)) - 1), min(h, math.ceil(max(ys)) + 1)
        for py in range(y0, y1):
            for px in range(x0, x1):
                q = (px + 0.5, py + 0.5)
                if edge(p[0], p[1], q) < 0 or edge(p[1], p[2], q) < 0 or edge(p[2], p[0], q) < 0:
                    continue
                idx = py * w + px
                if z < depth[idx]:
                    depth[idx] = z
                    img[idx] = color
    return w, h, img, rendered, culled


def parse_ppm(path):
    with open(path, encoding="ascii", errors="replace") as fh:
        tokens = fh.read().split()
    if not tokens or tokens[0] != "P3":
        raise ValueError("not a P3 PPM")
    w, h, mx = int(tokens[1]), int(tokens[2]), int(tokens[3])
    vals = [int(v) for v in tokens[4:]]
    if mx != 255 or len(vals) != w * h * 3:
        raise ValueError("bad maxval or pixel count")
    return w, h, [tuple(vals[i:i + 3]) for i in range(0, len(vals), 3)]


def main():
    cargo = shutil.which("cargo")
    if not cargo:
        crit("cargo is available", False, 10)
        return finish()
    target = tempfile.mkdtemp(prefix="raster-target-")
    tmp = tempfile.mkdtemp(prefix="raster-out-")
    env = dict(os.environ, CARGO_TARGET_DIR=target)
    try:
        p = subprocess.run([cargo, "build", "--release"], capture_output=True, text=True, env=env, timeout=240)
        crit("cargo build --release", p.returncode == 0, 2,
             (p.stderr or p.stdout).strip()[-300:] if p.returncode else "")
        if p.returncode != 0:
            return finish()
        exe = os.path.join(target, "release", "raster" + (".exe" if os.name == "nt" else ""))

        hidden_path = os.path.join(tmp, "hidden.txt")
        with open(hidden_path, "w", encoding="utf-8") as fh:
            fh.write(HIDDEN)
        jobs = [("basic", os.path.join("scenes", "basic.txt")),
                ("overlap", os.path.join("scenes", "overlap.txt")),
                ("edges", os.path.join("scenes", "edges.txt")),
                ("hidden", hidden_path)]
        for name, scene_path in jobs:
            with open(scene_path, encoding="utf-8") as fh:
                text = fh.read()
            want_w, want_h, want_img, want_r, want_c = reference(text)
            out = os.path.join(tmp, name + ".ppm")
            p = subprocess.run([exe, scene_path, out], capture_output=True, text=True, timeout=120)
            if p.returncode != 0 or not os.path.exists(out):
                crit("%s runs" % name, False, 3, (p.stdout + p.stderr).strip()[-200:])
                continue
            m = re.search(r"rendered=(\d+) culled=(\d+)", p.stdout)
            got_r, got_c = (int(m.group(1)), int(m.group(2))) if m else (-1, -1)
            crit("%s counts rendered=%d culled=%d" % (name, want_r, want_c),
                 (got_r, got_c) == (want_r, want_c), 1,
                 "got rendered=%d culled=%d" % (got_r, got_c))
            try:
                w, h, img = parse_ppm(out)
            except Exception as e:  # noqa: BLE001
                crit("%s is a valid PPM" % name, False, 2, repr(e))
                continue
            crit("%s dimensions %dx%d" % (name, want_w, want_h), (w, h) == (want_w, want_h), 1,
                 "got %dx%d" % (w, h))
            if (w, h) != (want_w, want_h):
                continue
            diffs = [abs(a - b) for px, wp in zip(img, want_img) for a, b in zip(px, wp)]
            mean, mx = sum(diffs) / len(diffs), max(diffs)
            crit("%s matches the golden image (mean<=%.1f, max<=%d)" % (name, TOL_MEAN, TOL_MAX),
                 mean <= TOL_MEAN and mx <= TOL_MAX, 2, "mean=%.2f max=%d" % (mean, mx))
    finally:
        shutil.rmtree(target, ignore_errors=True)
        shutil.rmtree(tmp, ignore_errors=True)
    return finish()


if __name__ == "__main__":
    sys.exit(main())
