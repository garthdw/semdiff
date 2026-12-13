macro_rules! square {
    ($x:expr) => {
        ($x) * ($x)
    };
    ($x:expr, $y:expr) => {
        ($x) * ($y)
    };
}

pub fn area(side: i32) -> i32 {
    square!(side, side)
}
