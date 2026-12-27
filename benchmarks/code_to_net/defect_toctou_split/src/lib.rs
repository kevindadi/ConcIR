#![forbid(unsafe_code)]
#![allow(non_camel_case_types)]

pub struct Guarded_p {
    pub bal: i64,
}

pub struct Shared {
    pub p: std::sync::Mutex<Guarded_p>,
}

pub fn spend(shared: std::sync::Arc<Shared>) {
    let ok = {
        let g = shared.p.lock().unwrap();
        g.bal >= 1
    };
    if ok {
        let mut g2 = shared.p.lock().unwrap();
        g2.bal = g2.bal - 1;
    }
}
