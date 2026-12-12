"""Hidden conformance tests for the pricing refactor.

Runs inside the agent's workspace. Every criterion is independent and prints
[ok]/[fail]; the final SCORE line is earned/total so a partial refactor is
distinguishable from no progress. Exit 0 only when everything passed.
"""
import subprocess
import sys

RESULTS = []


def crit(name, ok, weight=1.0, detail=""):
    RESULTS.append((name, bool(ok), weight))
    print(("[ok]   " if ok else "[fail] ") + name + ((" -- " + detail) if detail else ""))
    return bool(ok)


def finish():
    earned = sum(w for _, ok, w in RESULTS if ok)
    total = sum(w for _, _, w in RESULTS)
    print("SCORE %.3f" % (earned / total if total else 0.0))
    return 0 if all(ok for _, ok, _ in RESULTS) else 1


def main():
    sys.path.insert(0, ".")
    try:
        from pricing.api import quote
        from pricing.money import round_cents
    except Exception as e:  # noqa: BLE001
        crit("pricing imports", False, 4, repr(e))
        return finish()
    crit("pricing imports", True, 4)

    # --- the one rounding function, and it rounds half-up --------------------
    try:
        half_up = round_cents(16.5) == 17 and round_cents(40.5) == 41 and round_cents(2.5) == 3
    except Exception as e:  # noqa: BLE001
        half_up = False
    crit("money.round_cents rounds half-up", half_up, 2,
         "16.5->%r 40.5->%r" % (round_cents(16.5), round_cents(40.5)))

    def q(items, customer="none", region="CA", coupon=0):
        return quote(items, customer, region, coupon)

    # --- the six keys, all ints ---------------------------------------------
    try:
        got = q([{"unit_cents": 250, "qty": 2}])
        keys = {"subtotal", "tier_discount", "coupon", "taxable", "tax", "total"}
        shape = set(got) == keys and all(isinstance(v, int) for v in got.values())
    except Exception as e:  # noqa: BLE001
        shape, got = False, repr(e)
    crit("quote returns exactly the six integer keys", shape, 2, str(got))

    # --- tier discount is rounded half-up, not truncated --------------------
    try:
        r = q([{"unit_cents": 405, "qty": 1}], "gold", "OR")
        tier_ok = r["tier_discount"] == 41
    except Exception as e:  # noqa: BLE001
        r, tier_ok = repr(e), False
    crit("10% of 405 -> 41 (half-up, not 40)", tier_ok, 2, str(r))

    # --- tax is rounded half-up --------------------------------------------
    try:
        r = q([{"unit_cents": 200, "qty": 1}])
        tax_ok = r["tax"] == 17
    except Exception as e:  # noqa: BLE001
        r, tax_ok = repr(e), False
    crit("8.25% of 200 -> 17 (half-up, not 16)", tax_ok, 2, str(r))

    # --- coupon applies after the tier discount ----------------------------
    try:
        r = q([{"unit_cents": 1000, "qty": 1}], "gold", "OR", 200)
        order_ok = (r["tier_discount"], r["coupon"], r["taxable"], r["total"]) == (100, 200, 700, 700)
    except Exception as e:  # noqa: BLE001
        r, order_ok = repr(e), False
    crit("tier before coupon (1000 gold -200 -> taxable 700)", order_ok, 3, str(r))

    # --- the fully reconciled quote from the spec ---------------------------
    try:
        r = q([{"unit_cents": 333, "qty": 1}], "silver", "CA", 100)
        full = (r["subtotal"], r["tier_discount"], r["coupon"], r["taxable"], r["tax"], r["total"]) == (
            333, 17, 100, 216, 18, 234)
    except Exception as e:  # noqa: BLE001
        r, full = repr(e), False
    crit("silver 333 -100: 17 / 216 / 18 / 234", full, 3, str(r))

    # --- exempt region ------------------------------------------------------
    try:
        r = q([{"unit_cents": 999, "qty": 3}], "silver", "OR", 0)
        exempt = r["tax"] == 0 and r["total"] == r["taxable"]
    except Exception as e:  # noqa: BLE001
        r, exempt = repr(e), False
    crit("OR is tax exempt", exempt, 1, str(r))

    # --- coupon never exceeds what the post-tier amount can absorb ---------
    try:
        r = q([{"unit_cents": 50, "qty": 1}], "none", "CA", 100)
        floor = r["taxable"] == 0 and r["tax"] == 0 and r["total"] == 0 and r["coupon"] == 50
    except Exception as e:  # noqa: BLE001
        r, floor = repr(e), False
    crit("oversized coupon floors taxable at 0 and reports 50", floor, 2, str(r))

    # --- the refactor is real: api no longer pulls in legacy ---------------
    probe = ("import sys; import pricing.api; "
             "sys.exit(1 if 'pricing.legacy' in sys.modules else 0)")
    p = subprocess.run([sys.executable, "-c", probe], capture_output=True, text=True)
    crit("pricing.api does not import pricing.legacy", p.returncode == 0, 3,
         (p.stdout + p.stderr).strip()[-200:])

    # --- the visible suite still passes ------------------------------------
    import os
    env = dict(os.environ, PYTHONPATH=os.getcwd())
    p = subprocess.run([sys.executable, "tests/test_public.py"], capture_output=True, text=True, env=env)
    crit("visible tests still pass", p.returncode == 0, 1,
         (p.stdout + p.stderr).strip().splitlines()[-1] if (p.stdout + p.stderr).strip() else "")

    return finish()


if __name__ == "__main__":
    sys.exit(main())
