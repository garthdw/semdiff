def restore(cart, saved):
    if cart.open:
        put_back(cart.items, 'items', saved)
    else:
        cart.close()
