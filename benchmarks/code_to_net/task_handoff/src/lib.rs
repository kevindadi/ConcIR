#![forbid(unsafe_code)]

use std::sync::mpsc::{sync_channel, Receiver, SyncSender};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct LedgerState {
    pub produced: i64,
    pub consumed: i64,
}

pub struct Shared {
    pub jobs_tx: SyncSender<i64>,
    pub jobs_rx: Mutex<Receiver<i64>>,
    pub ledger: Mutex<LedgerState>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        let (jobs_tx, jobs_rx_inner) = sync_channel(2);
        Self {
            jobs_tx,
            jobs_rx: Mutex::new(jobs_rx_inner),
            ledger: Mutex::new(LedgerState {
                produced: 0,
                consumed: 0,
            }),
        }
    }
}

// @fn_begin(producer)
pub fn task_producer(shared: Arc<Shared>) {
    {
        let mut g = shared.ledger.lock().unwrap();
        g.produced = g.produced + 1;
    }
    let _ = shared.jobs_tx.send(1);
}
// @fn_end(producer)

// @fn_begin(consumer)
pub fn task_consumer(shared: Arc<Shared>) {
    let _job = shared.jobs_rx.lock().unwrap().recv().unwrap();
    let mut g = shared.ledger.lock().unwrap();
    if g.consumed < g.produced {
        g.consumed = g.consumed + 1;
    }
}
// @fn_end(consumer)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        let sh_p = Arc::clone(&shared);
        s.spawn(move || task_producer(sh_p));
        let sh_c = Arc::clone(&shared);
        s.spawn(move || task_consumer(sh_c));
    });
}
// @fn_end(main)
