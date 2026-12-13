pub fn greet(names: &[&str]) {
    for name in names {
        if let Some(first) = name.split(' ').next() {
            println!("Hello, {first}");
        }
    }
    println!("Done");
}

pub fn checkout(cart: &Cart) -> bool {
    let strict = cart.is_strict();
    if strict && cart.is_empty() {
        return false;
    }
    cart.pay()
}
