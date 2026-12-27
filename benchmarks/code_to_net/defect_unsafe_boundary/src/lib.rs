pub struct Pool {
    pub locks: Vec<std::sync::Mutex<i64>>,
}

pub fn deref(p: *const i64) -> i64 {
    unsafe { *p }
}
