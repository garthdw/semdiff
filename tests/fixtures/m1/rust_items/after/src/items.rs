pub const LIMIT: usize = 25;
pub static NAME: &str = "basket";
pub type Id = u64;

pub trait Shape {
    fn area(&self) -> f64;

    fn name(&self) -> String {
        "shape".to_owned()
    }

    fn perimeter(&self) -> f64;
}

#[derive(Debug, Clone)]
pub enum Event {
    Added(Id),
    Removed { id: Id, reason: String },
}

#[inline]
pub fn clamp<T: Ord>(value: T, low: T, high: T) -> T {
    value.min(high).max(low)
}
