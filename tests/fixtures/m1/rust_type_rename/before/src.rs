pub struct Cart {
    items: Vec<String>,
}

impl Cart {
    pub fn add(&mut self, item: String) {
        self.items.push(item);
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }
}
