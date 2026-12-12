"""Tier and tax tables. One copy of each rule."""

TIER_PCT = {"gold": 10, "silver": 5, "none": 0}
TAX_PCT = 8.25
EXEMPT_REGIONS = {"OR"}


def tier_discount(subtotal, customer):
    return int(subtotal * TIER_PCT.get(customer, 0) / 100)


def tax(taxable, region):
    if region in EXEMPT_REGIONS:
        return 0
    return int(taxable * TAX_PCT / 100)
