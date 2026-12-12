"""Visible smoke tests: the happy path only."""

import os
import sys

sys.path.insert(0, os.path.dirname(os.path.dirname(os.path.abspath(__file__))))

from sched.dag import toposort
from sched.executor import run


def test_topo_respects_deps():
    tasks = {"b": {"deps": ["a"], "priority": 1}, "a": {"deps": [], "priority": 5}}
    order = toposort(tasks)
    assert order.index("a") < order.index("b"), order


def test_run_happy_path():
    tasks = {"a": {"deps": [], "priority": 0}, "b": {"deps": ["a"], "priority": 0}}
    r = run(tasks)
    assert r["order"] == ["a", "b"], r
    assert r["attempts"] == {"a": 1, "b": 1}
    assert r["dead_letter"] == []


if __name__ == "__main__":
    test_topo_respects_deps()
    test_run_happy_path()
    print("smoke ok")
