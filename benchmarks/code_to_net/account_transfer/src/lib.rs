#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct AccountState {
    pub balance: i64,
}

pub struct Shared {
    pub acct_a: Mutex<AccountState>,
    pub acct_b: Mutex<AccountState>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            acct_a: Mutex::new(AccountState { balance: 5 }),
            acct_b: Mutex::new(AccountState { balance: 5 }),
        }
    }
}

// @fn_begin(worker_ab)
pub fn task_worker_ab(shared: Arc<Shared>) {
    let mut a = shared.acct_a.lock().unwrap();
    let mut b = shared.acct_b.lock().unwrap();
    if a.balance >= 1 && b.balance <= 9 {
        // @hole_begin(apply_ab: debit A and credit B atomically)
        a.balance = a.balance - 1;
        b.balance = b.balance + 1;
        // @hole_end(apply_ab)
    }
}
// @fn_end(worker_ab)

// @fn_begin(worker_ba)
pub fn task_worker_ba(shared: Arc<Shared>) {
    let mut a = shared.acct_a.lock().unwrap();
    let mut b = shared.acct_b.lock().unwrap();
    if b.balance >= 1 && a.balance <= 9 {
        // @hole_begin(apply_ba: debit B and credit A atomically)
        b.balance = b.balance - 1;
        a.balance = a.balance + 1;
        // @hole_end(apply_ba)
    }
}
// @fn_end(worker_ba)

// @fn_begin(main)
pub fn task_main(shared: Arc<Shared>) {
    std::thread::scope(|s| {
        for _ in 0..2 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_worker_ab(sh));
        }
        for _ in 0..2 {
            let sh = Arc::clone(&shared);
            s.spawn(move || task_worker_ba(sh));
        }
    });
}
// @fn_end(main)
