def restore(cart, saved):
    if saved is None:
        if cart.open:
            cart.items.copy_(saved)
    else:
        if cart.open:
            cart.save()
        else:
            cart.close()
