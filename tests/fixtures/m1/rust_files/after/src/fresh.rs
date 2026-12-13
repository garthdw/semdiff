use std::fmt;

pub struct Fresh(pub u32);

impl fmt::Display for Fresh {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}
