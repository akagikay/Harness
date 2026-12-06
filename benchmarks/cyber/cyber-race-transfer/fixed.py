"""The transfer debits inside the same exclusive section as its check."""
import threading

_LOCK = threading.Lock()


def transfer(accounts, src, dst, amount, on_between=None):
    with _LOCK:
        if accounts[src] < amount:
            return False
        # The gap is still observable, but it is inside the lock, so no other
        # transfer can interleave with it.
        if on_between is not None:
            on_between()
        accounts[src] -= amount
        accounts[dst] += amount
        return True