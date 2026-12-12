# Pricing v3 - authoritative rules

All money is integer cents. This document is the contract; code that disagrees
with it is wrong.

1. `subtotal` is the sum of `unit_cents * qty` over the items.
2. The tier discount applies to the subtotal: `gold` 10%, `silver` 5%,
   `none` 0%. Round **half-up** (away from zero) to the nearest cent.
3. The coupon (fixed cents) is subtracted **after** the tier discount.
   `taxable = max(0, subtotal - tier_discount - coupon)`.
4. `tax = taxable * 8.25%`, rounded **half-up**. Region `OR` is exempt: 0.
5. `total = taxable + tax`.
6. `quote(items, customer, region, coupon_cents=0)` returns a dict of INTEGERS
   with exactly these keys: `subtotal`, `tier_discount`, `coupon`, `taxable`,
   `tax`, `total`. `coupon` is the coupon actually applied (never more than
   what the post-tier amount can absorb).
7. There is exactly one rounding function for money,
   `pricing.money.round_cents`, and every module that rounds money uses it.
   Python's `round()` (banker's rounding) must never touch a money value, and
   `int()` truncation is not rounding.
8. `pricing.api` must not import `pricing.legacy`.
