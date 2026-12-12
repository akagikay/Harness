"""Render one scene to a PPM file: python main.py <scene.json> <out.ppm>"""
import sys

from rt.render import render
from rt.scene import load


def write_ppm(path, rows):
    h = len(rows)
    w = len(rows[0]) if h else 0
    with open(path, "w", encoding="ascii") as fh:
        fh.write("P3\n%d %d\n255\n" % (w, h))
        for row in rows:
            for r, g, b in row:
                fh.write("%d %d %d\n" % (r, g, b))


def main(argv):
    if len(argv) != 3:
        print("usage: python main.py <scene.json> <out.ppm>", file=sys.stderr)
        return 2
    scene = load(argv[1])
    write_ppm(argv[2], render(scene))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
