macro_rules! square {
    ($x:expr) => {
        $x * $x
    };
}

pub fn area(side: i32) -> i32 {
    square!(side)
}
