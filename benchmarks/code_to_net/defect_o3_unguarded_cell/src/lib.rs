#![forbid(unsafe_code)]

pub struct Shared {
    pub raw_count: std::cell::Cell<i64>,
}

pub fn bump(shared: &Shared) {
    shared.raw_count.set(1);
}
