"""Visible tests: the unoptimized path only."""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from vm.compiler import compile_source
from vm.interp import run

HERE = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def execute(name):
    with open(os.path.join(HERE, "programs", name), encoding="utf-8") as fh:
        return run(compile_source(fh.read()))


def test_div0():
    assert execute("p1_div0.vm") == ["DIV0", "7"]


def test_loop():
    assert execute("p4_loop.vm") == ["3", "2", "1"]


if __name__ == "__main__":
    test_div0()
    test_loop()
    print("visible tests ok")
