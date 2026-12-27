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
}
