#![forbid(unsafe_code)]
#![allow(non_camel_case_types)]

pub struct Guarded_vault {
    pub a: i64,
    pub b: i64,
}

pub struct Shared {
    pub vault: std::sync::Mutex<Guarded_vault>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            vault: std::sync::Mutex::new(Guarded_vault { a: 5, b: 5 }),
        }
    }
}

pub fn transfer(shared: std::sync::Arc<Shared>) {
    let mut g = shared.vault.lock().unwrap();
    if g.a > 0 && g.b < 100 {
        g.a = g.a - 1;
        g.b = g.b + 1;
    }
}
