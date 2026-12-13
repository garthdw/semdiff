import unittest

from cart.cart import Cart, Item, format_price


def test_format_price():
    assert format_price(2) == "$2.00"


def helper_for_tests():
    return format_price(1)


class TestCart:
    def test_total(self):
        cart = Cart()
        cart.add(Item("a", 2))
        assert cart.total() == 2

    def test_label(self):
        assert format_price(3) == "$3.00"


class CartCase(unittest.TestCase):
    def test_price(self):
        self.assertEqual(format_price(4), "$4.00")
