"""The renderer. README.md is the contract."""
import math

from . import vec


def hit_sphere(origin, direction, sphere):
    oc = vec.sub(origin, sphere["center"])
    b = vec.dot(oc, direction)
    k = vec.dot(oc, oc) - sphere["radius"] ** 2
    disc = b * b - k
    if disc < 0:
        return None
    return -b - math.sqrt(disc)


def nearest(origin, direction, spheres):
    best = None
    for s in spheres:
        t = hit_sphere(origin, direction, s)
        if t is not None and t > 1e-6 and (best is None or t < best[0]):
            best = (t, s)
    return best


def shade(point, normal, albedo, scene):
    light = scene["light"]
    ldir = vec.sub(light["pos"], point)
    dist = vec.length(ldir)
    l = vec.normalize(ldir)
    ndotl = max(0.0, vec.dot(normal, l))
    lit = 0.1 + ndotl * light["intensity"]
    origin = vec.add(point, vec.mul(normal, 1e-4))
    for s in scene["spheres"]:
        t = hit_sphere(origin, l, s)
        if t is not None and 1e-4 < t < dist:
            lit = 0.1
            break
    return vec.mul(albedo, lit)


def to_byte(c):
    c = max(0.0, c)
    return min(255, int(round(255 * (c ** (1 / 2.2)))))


def render(scene):
    w, h = scene["width"], scene["height"]
    half = math.tan(math.radians(30))
    asp = w / h
    rows = []
    for y in range(h):
        row = []
        for x in range(w):
            ndc_x = (2 * (x + 0.5) / w - 1) * asp * half
            ndc_y = (1 - 2 * (y + 0.5) / h) * half
            d = vec.normalize((ndc_x, ndc_y, -1))
            hit = nearest((0.0, 0.0, 0.0), d, scene["spheres"])
            if hit is None:
                row.append(scene["background"])
            else:
                t, s = hit
                p = vec.mul(d, t)
                n = vec.normalize(vec.sub(p, s["center"]))
                c = shade(p, n, s["albedo"], scene)
                row.append(tuple(to_byte(ch) for ch in c))
        rows.append(row)
    return rows
