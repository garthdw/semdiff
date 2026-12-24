pub fn label(user: &User) -> String {
    let first = greeting(&user.nickname);
    let second = shorten(user.role, 8);
    let third = 3;
    join(first, second)
}

pub fn order(user: &User) -> Order {
    Order {
        customer_name: greeting(&user.nickname),
        customer_title: shorten(&user.title, 80),
        items: count_items(),
        id: user.id,
    }
}

pub fn invoice(user: &User) -> Invoice {
    Invoice {
        customer_name: greeting(&user.nickname),
        id: user.id,
    }
}

pub fn send(user: &User) {
    if user.wants_mail {
        mailer().deliver(user.email);
    }
    for order in user.orders {
        storage().keep(order);
    }
}

pub fn list(shop: &mut Shop) -> Option<Listing> {
    let (goods, order) = shop.goods_in_order()?;
    let range = order.range();
    if order.listed == range || goods.listing == range {
        return None;
    }
    order.load_goods()
}
