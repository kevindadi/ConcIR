use concir_mir::extract_source_str;

#[test]
fn extracts_o1_o3_lock_across_await_toctou_and_boundary_facts() {
    // 1. O1 hole purity violation
    let o1_src = r#"
#![forbid(unsafe_code)]
pub struct Guarded_a { pub x: i64 }
pub struct Shared { pub a: std::sync::Mutex<Guarded_a> }
// @fn_begin(worker)
pub fn task_worker(shared: std::sync::Arc<Shared>) {
    // @hole_begin(bad: impure lock)
    let mut g = shared.a.lock().unwrap();
    g.x = g.x + 1;
    // @hole_end(bad)
}
// @fn_end(worker)
"#;
    let res = extract_source_str("o1_test", o1_src).expect("extract o1");
    assert!(res.cs.facts.soundness_boundary.complete, "forbid(unsafe_code) must not trigger unsafe boundary!");
    assert_eq!(res.cs.facts.o1_purity.len(), 1);
    assert!(!res.cs.facts.o1_purity[0].pure, "expected O1 impurity in hole");

    // 2. lock_across_await
    let await_src = r#"
#![forbid(unsafe_code)]
pub struct Guarded_v { pub a: i64 }
pub struct Shared { pub v: std::sync::Mutex<Guarded_v> }
pub async fn bad_async(shared: std::sync::Arc<Shared>) {
    let g = shared.v.lock().unwrap();
    let _ = g.a;
    async {}.await;
    drop(g);
}
"#;
    let res = extract_source_str("await_test", await_src).expect("extract await");
    assert!(!res.cs.facts.lock_across_await.is_empty(), "expected lock_across_await");

    // 3. TOCTOU split
    let toctou_src = r#"
#![forbid(unsafe_code)]
pub struct Guarded_acct { pub balance: i64 }
pub struct Shared { pub acct: std::sync::Mutex<Guarded_acct> }
pub fn bad_toctou(shared: std::sync::Arc<Shared>) {
    let ok = {
        let g = shared.acct.lock().unwrap();
        g.balance >= 1
    };
    if ok {
        let mut g2 = shared.acct.lock().unwrap();
        g2.balance = g2.balance - 1;
    }
}
"#;
    let res = extract_source_str("toctou_test", toctou_src).expect("extract toctou");
    assert!(!res.cs.facts.toctou_splits.is_empty(), "expected toctou_splits: {:?}", res.cs.facts.toctou_splits);

    // 4. Soundness boundary incomplete (`unsafe` block + dynamic lock collection)
    let unsafe_src = r#"
pub struct Dynamic { pub locks: Vec<std::sync::Mutex<i64>> }
pub fn peek(p: *const i64) -> i64 { unsafe { *p } }
"#;
    let res = extract_source_str("unsafe_test", unsafe_src).expect("extract unsafe");
    assert!(!res.cs.facts.soundness_boundary.complete);
    assert!(res.cs.facts.soundness_boundary.reasons.len() >= 2);

    // 5. U3 temporary mitigation: Atomic* and pure local helper call inside @hole both violate O1.
    let o1_mitig_src = r#"
#![forbid(unsafe_code)]
use std::sync::atomic::{AtomicI64, Ordering};
pub struct Shared { pub flag: AtomicI64 }
fn pure_add(x: i64) -> i64 { x + 1 }
pub fn task_a(shared: std::sync::Arc<Shared>) {
    // @hole_begin(h_atomic: atomic in hole)
    let _ = shared.flag.load(Ordering::Acquire);
    // @hole_end(h_atomic)
    // @hole_begin(h_helper: pure helper in hole)
    let _ = pure_add(1);
    // @hole_end(h_helper)
}
"#;
    let res = extract_source_str("o1_mitig_test", o1_mitig_src).expect("extract o1_mitig");
    let h_atomic = res.cs.facts.o1_purity.iter().find(|p| p.hole_id == "h_atomic").unwrap();
    let h_helper = res.cs.facts.o1_purity.iter().find(|p| p.hole_id == "h_helper").unwrap();
    assert!(!h_atomic.pure, "expected O1 violation for Atomic*::load inside @hole (temporary mitigation)");
    assert!(!h_helper.pure, "expected O1 violation for pure local helper inside @hole (temporary mitigation)");
}
