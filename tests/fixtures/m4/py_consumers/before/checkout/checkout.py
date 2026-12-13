from cart.cart import Cart, format_price


def receipt(cart: Cart):
    return "Total: " + format_price(cart.total())


def tally(priced):
    return priced.total()
