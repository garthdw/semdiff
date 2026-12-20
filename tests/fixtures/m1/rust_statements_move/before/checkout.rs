fn checkout(cart: &Cart, rates: &Rates) -> u32 {
    let subtotal = cart.subtotal();
    let discount = cart.discount();
    let shipping = cart.weight() * 2;
    log(subtotal);
    let rate = rates.current();
    let with_tax = |price: u32| price + price * rate / 100;
    with_tax(subtotal - discount) + shipping
}
