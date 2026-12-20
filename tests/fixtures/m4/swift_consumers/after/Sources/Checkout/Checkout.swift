import Shop

public func receipt(for cart: Cart) -> String {
    cart.add(price: 1)
    return formatPrice(cart.total())
}

public func sum(of item: Priced) -> Double {
    item.total()
}
