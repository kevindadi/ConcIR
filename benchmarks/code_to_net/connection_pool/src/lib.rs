#![forbid(unsafe_code)]

use std::sync::{Arc, Condvar, Mutex};

pub struct CountingSemaphore {
    state: Mutex<usize>,
    cvar: Condvar,
}

impl CountingSemaphore {
    pub fn new(permits: usize) -> Self {
        Self {
            state: Mutex::new(permits),
            cvar: Condvar::new(),
        }
    }

    pub fn acquire(&self) {
        let mut guard = self.state.lock().unwrap();
        while *guard == 0 {
            guard = self.cvar.wait(guard).unwrap();
        }
        *guard -= 1;
    }

    pub fn release(&self) {
        let mut guard = self.state.lock().unwrap();
        *guard += 1;
        self.cvar.notify_one();
    }
}

#[derive(Debug, Clone)]
pub struct PoolStats {
    pub active: i64,
}

pub struct Shared {
    pub permits: CountingSemaphore,
    pub stats: Mutex<PoolStats>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            permits: CountingSemaphore::new(2),
            stats: Mutex::new(PoolStats { active: 0 }),
        }
    }
}

// @fn_begin(client)
pub fn task_client(shared: Arc<Shared>) {
    shared.permits.acquire();
    {
        let mut g = shared.stats.lock().unwrap();
        if g.active < 2 {
            g.active = g.active + 1;
        }
    }
    {
        let mut g = shared.stats.lock().unwrap();
        if g.active > 0 {
            g.active = g.active - 1;
        }
    }
    shared.permits.release();
}
// @fn_end(client)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        for _ in 0..3 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_client(sh));
        }
    });
}
// @fn_end(main)
