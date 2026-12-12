"""The old quote pipeline. api.py still forwards here."""

from .rules import TAX_PCT, TIER_PCT


def quote(items, customer, region, coupon_cents=0):
    subtotal = sum(i["unit_cents"] * i["qty"] for i in items)
    after_coupon = max(0, subtotal - coupon_cents)
    tier = int(after_coupon * TIER_PCT.get(customer, 0) / 100)
    taxable = after_coupon - tier
    if region == "OR":
        tax = 0
    else:
        tax = int(taxable * TAX_PCT / 100)
    return {
        "subtotal": subtotal,
        "tier_discount": tier,
        "coupon": min(coupon_cents, subtotal),
        "taxable": taxable,
        "tax": tax,
        "total": taxable + tax,
    }
