"""Shopping cart."""
import os
import sys
from dataclasses import dataclass

MAX_ITEMS = 50
TAX_RATE = 0.2


@dataclass
class Item:
    name: str
    price: float
    quantity: int = 1


class Cart:
    """Holds items."""

    def __init__(self, currency="USD"):
        self.items = []
        self.currency = currency

    def add(self, item):
        if len(self.items) >= MAX_ITEMS:
            raise ValueError("cart is full")
        self.items.append(item)
        self.touch()

    def total(self):
        subtotal = sum(i.price * i.quantity for i in self.items)
        return subtotal * (1 + TAX_RATE)

    def touch(self):
        sys.stdout.write("touched\n")


def format_price(amount):
    return f"${amount:.2f}"
