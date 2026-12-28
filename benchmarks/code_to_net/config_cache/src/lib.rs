#![forbid(unsafe_code)]

use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct CacheState {
    pub version: i64,
}

pub struct Shared {
    pub cache: RwLock<CacheState>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            cache: RwLock::new(CacheState { version: 0 }),
        }
    }
}

// @fn_begin(writer)
pub fn task_writer(shared: Arc<Shared>) {
    let mut g = shared.cache.write().unwrap();
    if g.version < 2 {
        g.version = g.version + 1;
    }
}
// @fn_end(writer)

// @fn_begin(reader)
pub fn task_reader(shared: Arc<Shared>) {
    let g = shared.cache.read().unwrap();
    let _version = g.version;
}
// @fn_end(reader)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        let sh = Arc::clone(&shared);
        s.spawn(move || task_writer(sh));
        for _ in 0..2 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_reader(sh));
        }
    });
}
// @fn_end(main)
