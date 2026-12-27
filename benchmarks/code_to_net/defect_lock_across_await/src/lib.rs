#![forbid(unsafe_code)]
#![allow(non_camel_case_types)]

pub struct Guarded_s {
    pub v: i64,
}

pub struct Shared {
    pub s: std::sync::Mutex<Guarded_s>,
}

pub async fn hold(shared: std::sync::Arc<Shared>) {
    let g = shared.s.lock().unwrap();
    let _ = g.v;
    async {}.await;
    drop(g);
}
