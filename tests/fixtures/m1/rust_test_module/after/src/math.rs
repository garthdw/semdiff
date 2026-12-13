pub fn double(value: i32) -> i32 {
    value + value
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles() {
        assert_eq!(double(2), 4);
        assert_eq!(double(-1), -2);
    }

    #[test]
    fn doubles_zero() {
        assert_eq!(double(0), 0);
    }
}
