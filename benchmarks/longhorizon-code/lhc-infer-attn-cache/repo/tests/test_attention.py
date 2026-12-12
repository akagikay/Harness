"""Visible tests: small prefixes, moderate inputs."""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from attn.baseline import attention_step
from attn.engine import Session


def test_prefix_matches():
    sess = Session(6)
    xs = []
    for i in range(8):
        x = [0.1 * i, 0.2, -0.3, 0.4, -0.5, 0.05 * i]
        xs.append(x)
        got = sess.step(x)
        want = attention_step(x, xs)
        assert all(abs(a - b) < 1e-9 for a, b in zip(got, want)), (got, want)


if __name__ == "__main__":
    test_prefix_matches()
    print("visible tests ok")
