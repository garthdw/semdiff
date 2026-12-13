pub struct Basket {
    items: Vec<String>,
}

impl Basket {
    pub fn add(&mut self, item: String) {
        self.items.push(item);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
}
