"""Public entry point."""

from .legacy import quote as _legacy_quote


def quote(items, customer, region, coupon_cents=0):
    return _legacy_quote(items, customer, region, coupon_cents)
