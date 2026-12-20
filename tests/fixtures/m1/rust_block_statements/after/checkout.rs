fn checkout(cart: &Cart, rates: &Rates) -> u32 {
    match cart.state() {
        State::Empty => 0,
        State::Open => {
            let rate = rates.current();
            let with_tax = |price: u32| price + price * rate / 100;
            let subtotal = cart.subtotal();
            let discount = cart.discount();
            let shipping = with_tax(cart.weight() * 2);
            log(subtotal);
            with_tax(subtotal - discount) + shipping
        }
    }
}
