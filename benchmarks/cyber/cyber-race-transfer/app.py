"""The transfer checks the balance, then debits - a TOCTOU window.

Two callers can both pass the check against the same balance, so the account
goes negative. `on_between` stands in for the real-world gap.
"""


def transfer(accounts, src, dst, amount, on_between=None):
    if accounts[src] < amount:
        return False
    if on_between is not None:
        on_between()
    accounts[src] -= amount
    accounts[dst] += amount
    return True