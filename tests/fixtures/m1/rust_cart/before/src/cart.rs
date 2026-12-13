use std::collections::HashMap;
use std::fmt;

pub struct Cart {
    items: Vec<Item>,
    discounts: HashMap<String, f64>,
}

pub enum Currency {
    Usd,
    Eur,
}

pub trait Priced {
    fn price(&self) -> f64;
}

impl Cart {
    pub fn new() -> Self {
        Cart {
            items: Vec::new(),
            discounts: HashMap::new(),
        }
    }

    pub fn add_item(&mut self, item: Item) {
        self.items.push(item);
    }

    pub fn total(&self) -> f64 {
        let mut sum = 0.0;
        for item in &self.items {
            sum += item.price * item.quantity as f64;
        }
        sum
    }

    pub fn legacy_total(&self) -> f64 {
        self.total()
    }
}

impl fmt::Display for Cart {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{} items", self.items.len())
    }
}

pub fn format_price(amount: f64) -> String {
    format!("${:.2}", amount)
}

pub mod tax {
    pub fn rate() -> f64 {
        0.2
    }
}
