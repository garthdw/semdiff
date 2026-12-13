pub const LIMIT: usize = 10;
pub static NAME: &str = "cart";
pub type Id = u32;

pub trait Shape {
    fn area(&self) -> f64;

    fn name(&self) -> String {
        "shape".to_string()
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    Added(Id),
    Removed { id: Id },
}

#[inline]
pub fn clamp<T: Ord>(value: T, low: T, high: T) -> T {
    value.max(low).min(high)
}
