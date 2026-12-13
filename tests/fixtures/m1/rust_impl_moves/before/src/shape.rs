pub struct Circle {
    radius: f64,
}

impl Circle {
    pub fn new(radius: f64) -> Self {
        Circle { radius }
    }

    pub fn area(&self) -> f64 {
        3.14 * self.radius * self.radius
    }
}

impl Circle {
    pub fn scale(&mut self, factor: f64) {
        self.radius *= factor;
    }

    pub fn diameter(&self) -> f64 {
        self.radius * 2.0
    }
}
