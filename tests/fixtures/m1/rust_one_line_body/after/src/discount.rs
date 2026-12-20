struct Discount {
    percent: i32,
}

impl Discount {
    fn apply(&self, price: i32) -> i32 {
        price - price * self.percent / 100
    }

    fn none() -> Self {
        // A discount that leaves the price as it is.
        Discount { percent: 0 }
    }

    fn saved(&self, price: i32) -> i32 {
        log::debug!("saving at {}%", self.percent);
        price - self.apply(price)
    }
}
