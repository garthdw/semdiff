pub fn greet(names: &[&str]) {
    for name in names {
        let Some(first) = name.split(' ').next() else {
            continue;
        };
        println!("Hello, {first}");
    }
    println!("Done");
}

pub fn checkout(cart: &Cart) -> bool {
    if cart.is_empty() {
        return false;
    }
    cart.pay()
}
