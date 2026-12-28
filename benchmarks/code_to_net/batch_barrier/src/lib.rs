#![forbid(unsafe_code)]

use std::sync::{Arc, Condvar, Mutex};

#[derive(Debug, Clone)]
pub struct BarrierState {
    pub arrived: i64,
    pub phase: i64,
}

pub struct Shared {
    pub barrier: Mutex<BarrierState>,
    pub ready: Condvar,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            barrier: Mutex::new(BarrierState {
                arrived: 0,
                phase: 0,
            }),
            ready: Condvar::new(),
        }
    }
}

// @fn_begin(worker)
pub fn task_worker(shared: Arc<Shared>) {
    let mut g = shared.barrier.lock().unwrap();
    if g.arrived < 2 {
        g.arrived = g.arrived + 1;
        if g.arrived == 2 && g.phase < 1 {
            g.phase = 1;
        }
    }
    if g.phase == 1 {
        shared.ready.notify_all();
    } else {
        let _g = shared.ready.wait_while(g, |st| st.phase == 0).unwrap();
    }
}
// @fn_end(worker)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        for _ in 0..2 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_worker(sh));
        }
    });
}
// @fn_end(main)
