use crate::cart::format_price;

pub fn on_add(amount: f64) -> String {
    format_price(amount)
}
