"""CLI: python -m vm.main <program.vm> [--opt]"""
import sys

from .compiler import compile_source
from .interp import run
from .optimizer import optimize_with_stats


def main(argv):
    if len(argv) < 2:
        print("usage: python -m vm.main <program.vm> [--opt]", file=sys.stderr)
        return 2
    with open(argv[1], encoding="utf-8") as fh:
        code = compile_source(fh.read())
    if "--opt" in argv:
        code, stats = optimize_with_stats(code)
        print("stats folded=%d eliminated=%d" % (stats["folded"], stats["eliminated"]), file=sys.stderr)
    for line in run(code):
        print(line)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
