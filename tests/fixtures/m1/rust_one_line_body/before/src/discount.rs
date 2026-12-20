struct Discount {
    percent: i32,
}

impl Discount {
    fn apply(&self, price: i32) -> i32 { price - price * self.percent / 100 }

    fn none() -> Self { Discount { percent: 0 } }

    fn saved(&self, price: i32) -> i32 { price * self.percent / 100 }
}
