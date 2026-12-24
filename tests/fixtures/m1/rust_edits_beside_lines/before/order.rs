pub fn label(user: &User) -> String {
    let first = user.name.trim();
    let second = user.title.to_uppercase();
    join(first, second)
}

pub fn order(user: &User) -> Order {
    Order {
        customer_name: user.name.trim(),
        customer_title: user.title.to_uppercase(),
        id: user.id,
    }
}

pub fn invoice(user: &User) -> Invoice {
    Invoice {
        tax: DEFAULT_TAX,
        account: open_account(),
        customer_name: user.name.trim(),
        id: user.id,
    }
}

pub fn send(user: &User) {
    notify(user.name, user.email);
    archive(user.id, user.orders);
}

pub fn list(shop: &mut Shop) -> Option<Listing> {
    let (goods, order) = shop.goods_in_order()?;
    let parcels = Some(&order.parcels);
    if order.listed.as_ref() == parcels || goods.listing.as_ref() == parcels {
        return None;
    }
    order.load_goods()
}
