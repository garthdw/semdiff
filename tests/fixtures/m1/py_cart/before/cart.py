"""Shopping cart."""
import os
from dataclasses import dataclass

MAX_ITEMS = 100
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
            raise ValueError("cart full")
        self.items.append(item)

    def total(self):
        subtotal = sum(i.price * i.quantity for i in self.items)
        return subtotal * (1 + TAX_RATE)

    def clear(self):
        self.items = []


def format_price(amount):
    return f"${amount:.2f}"
