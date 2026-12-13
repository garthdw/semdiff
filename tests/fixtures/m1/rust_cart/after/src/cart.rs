use std::collections::BTreeMap;
use std::fmt;

pub struct Cart {
    items: Vec<Item>,
    discounts: BTreeMap<String, f64>,
    coupon: Option<String>,
}

pub enum Currency {
    Usd,
    Eur,
    Gbp,
}

pub trait Priced {
    fn price(&self) -> f64;
}

impl Cart {
    pub fn new() -> Self {
        Cart {
            items: Vec::new(),
            discounts: BTreeMap::new(),
            coupon: None,
        }
    }

    pub fn add_item(&mut self, item: Item, quantity: u32) {
        for _ in 0..quantity {
            self.items.push(item.clone());
        }
    }

    pub fn total(&self) -> f64 {
        let mut sum = 0.0;
        for item in &self.items {
            sum += item.price * item.quantity as f64 * (1.0 + tax::rate());
        }
        sum
    }

    pub fn current_total(&self) -> f64 {
        self.total()
    }
}

impl fmt::Display for Cart {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} items, {}", self.items.len(), format_price(self.total()))
    }
}

pub fn format_price(amount: f64) -> String {
    format!("${:.2}", amount)
}

pub mod tax {
    pub fn rate() -> f64 {
        0.25
    }
}
