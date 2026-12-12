"""Visible tests: the cases the team thought of. The specification is larger."""

from pricing.api import quote
from pricing.money import round_cents


def test_plain_quote():
    q = quote([{"unit_cents": 800, "qty": 1}], "none", "CA")
    assert q["subtotal"] == 800
    assert q["tier_discount"] == 0
    assert q["taxable"] == 800
    assert q["tax"] == 66
    assert q["total"] == 866


def test_gold_exempt():
    q = quote([{"unit_cents": 1000, "qty": 1}], "gold", "OR")
    assert q["tier_discount"] == 100
    assert q["tax"] == 0
    assert q["total"] == 900


def test_round_cents_exists():
    assert round_cents(10.0) == 10


if __name__ == "__main__":
    test_plain_quote()
    test_gold_exempt()
    test_round_cents_exists()
    print("visible tests ok")
