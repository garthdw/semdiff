class Item:
    def __init__(self, name, price, quantity=1):
        self.name = name
        self.price = price
        self.quantity = quantity


def format_price(amount):
    return f"${amount:,.2f}"


class Cart:
    def __init__(self):
        self.items = []

    def add(self, item):
        self.items.append(item)

    def total(self):
        return round(sum(item.price * item.quantity for item in self.items), 2)

    def label(self):
        return format_price(self.total())
