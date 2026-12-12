"""Coupon handling."""


def clamp_coupon(coupon_cents, cap):
    """The coupon actually applied: never negative, never more than `cap`."""
    return max(0, min(int(coupon_cents), max(0, int(cap))))
