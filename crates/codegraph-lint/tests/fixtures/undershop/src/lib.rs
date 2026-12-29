pub fn with_unused(_unused: i32) -> i32 {
    let _guard = 1;
    0
}

pub fn fine(value: i32) -> i32 {
    value
}
