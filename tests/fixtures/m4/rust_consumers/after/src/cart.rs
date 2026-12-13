pub fn format_price(amount: f64) -> String {
    format!("€{:.2}", amount)
}

pub struct Cart;

impl std::fmt::Display for Cart {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{}", format_price(0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_two_decimals() {
        assert_eq!(format_price(1.0), "$1.00");
    }

    fn helper() -> String {
        format_price(2.0)
    }

    #[test]
    fn uses_the_helper() {
        assert_eq!(helper(), "$2.00");
    }
}
