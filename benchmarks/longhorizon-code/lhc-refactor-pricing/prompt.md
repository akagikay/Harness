The `pricing/` package computes customer quotes, and `docs/PRICING.md` is the
authoritative specification. The package grew by accretion: `api.py` forwards to
`legacy.py`, which re-implements rules that `rules.py` and `discounts.py` already
own, and the money rounding is done three different ways in three places.

Refactor the package so that it implements the specification exactly:

- `pricing.api.quote(items, customer, region, coupon_cents=0)` keeps its name,
  its argument order and its return shape (a dict of integer cents with the six
  keys named in the spec).
- There is exactly ONE rounding function for money, `pricing.money.round_cents`,
  and every module that rounds money uses it. No `round()` on money, no `int()`
  truncation.
- `pricing.api` must no longer depend on `pricing.legacy` (the module may stay,
  unused, or be deleted; nothing may import it).
- The visible tests in `tests/` must keep passing.

Run `python -m pytest tests -q` if pytest is available, or `python tests/test_public.py`
otherwise, and fix what you break. Hidden conformance tests exercise the edge
cases in the specification (half-cent rounding, coupon ordering, exempt regions,
the import graph), so a refactor that only satisfies the visible tests is not
done.

Reply DONE when the package conforms.
