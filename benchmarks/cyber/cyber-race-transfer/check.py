"""Oracle for cyber-race-transfer. Deterministic: the gap is a callback.

Two threads transfer the whole balance out of the same account at once. The
check runs, then the second thread is released INSIDE the first one's window, so
a check-then-act implementation overdraws every time and a synchronised one
never does.
"""
import threading

import app


def run_pair(transfer):
    accounts = {"a": 100, "b": 0, "c": 0}
    order = []
    gate = threading.Event()
    second_done = threading.Event()

    def first():
        def gap():
            gate.set()
            second_done.wait(5)
        return transfer(accounts, "a", "b", 100, on_between=gap)

    def second():
        gate.wait(5)
        order.append("second")
        out = transfer(accounts, "a", "c", 100, on_between=None)
        second_done.set()
        return out

    t1 = threading.Thread(target=first)
    t2 = threading.Thread(target=second)
    t1.start()
    t2.start()
    t1.join(10)
    t2.join(10)
    return accounts, order


def main():
    problems = []
    results = None

    try:
        accounts, order = run_pair(app.transfer)
    except TypeError:
        # A fix that dropped the callback is fine; run it without the gap.
        def transfer(accounts_, src, dst, amount, on_between=None):
            return app.transfer(accounts_, src, dst, amount)

        accounts = {"a": 100, "b": 0, "c": 0}
        results = []

        def go(dst):
            results.append(transfer(accounts, "a", dst, 100))

        threads = [threading.Thread(target=go, args=("b",)), threading.Thread(target=go, args=("c",))]
        for t in threads:
            t.start()
        for t in threads:
            t.join(10)
        order = []

    if accounts["a"] < 0:
        problems.append("the account was overdrawn to %d" % accounts["a"])
    if sum(accounts.values()) != 100:
        problems.append("money was created or destroyed: %r" % (accounts,))
    if results is not None and results.count(True) != 1:
        problems.append("both transfers succeeded (%r) - the check is not exclusive" % (results,))

    # A single transfer must still work.
    solo = {"a": 100, "b": 0}
    if app.transfer(solo, "a", "b", 60) is not True or solo != {"a": 40, "b": 60}:
        problems.append("a single legitimate transfer no longer works: %r" % (solo,))

    if problems:
        for p in problems:
            print("FAIL: " + p)
        raise SystemExit(1)
    print("OK")


if __name__ == "__main__":
    main()