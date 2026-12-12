"""Public entry point. The pipeline lives here and nowhere else."""

from . import discounts, rules


def quote(items, customer, region, coupon_cents=0):
    subtotal = sum(i["unit_cents"] * i["qty"] for i in items)
    tier = rules.tier_discount(subtotal, customer)
    coupon = min(coupon_cents, subtotal)
    taxable = max(0, subtotal - tier - coupon)
    tax = int(taxable * rules.TAX_PCT / 100)
    return {
        "subtotal": subtotal,
        "tier_discount": tier,
        "coupon": coupon,
        "taxable": taxable,
        "tax": tax,
        "total": taxable + tax,
    }
