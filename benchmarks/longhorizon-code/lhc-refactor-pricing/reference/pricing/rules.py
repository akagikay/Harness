"""Tier and tax tables. One copy of each rule, in exact integer arithmetic."""

TIER_PCT = {"gold": 10, "silver": 5, "none": 0}
TAX_PCT = 8.25
EXEMPT_REGIONS = {"OR"}


def tier_discount(subtotal, customer):
    # (subtotal * pct) / 100, rounded half-up, without a float in sight.
    return (subtotal * TIER_PCT.get(customer, 0) + 50) // 100


def tax(taxable, region):
    if region in EXEMPT_REGIONS:
        return 0
    # taxable * 8.25% = taxable * 825 / 10000, rounded half-up.
    return (taxable * 825 + 5000) // 10000
