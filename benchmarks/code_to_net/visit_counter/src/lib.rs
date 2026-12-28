#![forbid(unsafe_code)]

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct TotalState {
    pub count: i64,
}

pub struct Shared {
    pub fast_hits: AtomicI64,
    pub total: Mutex<TotalState>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            fast_hits: AtomicI64::new(0),
            total: Mutex::new(TotalState { count: 0 }),
        }
    }
}

// @fn_begin(visitor)
pub fn task_visitor(shared: Arc<Shared>) {
    let cur = shared.fast_hits.load(Ordering::Acquire);
    let _prev = shared
        .fast_hits
        .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire);
    let mut g = shared.total.lock().unwrap();
    if g.count < 4 {
        g.count = g.count + 1;
    }
}
// @fn_end(visitor)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        for _ in 0..2 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_visitor(sh));
        }
    });
}
// @fn_end(main)
