use std::collections::{BTreeSet, VecDeque};

use concir_core::interfaces::ActionLabel;
use concir_mir::extract_source_str;
use concir_pn::{ArcDir, PlaceRole};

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

#[test]
fn scope_discovers_all_spawns_across_handle_drops() {
    let src = r#"
#![forbid(unsafe_code)]
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone)]
pub struct CacheState { pub version: i64 }

pub struct Shared { pub cache: RwLock<CacheState> }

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
"#;
    let res = extract_source_str("scope_drop_test", src).expect("extract scope_drop_test");
    let net = &res.impl_net;

    for expected in ["writer", "reader", "main"] {
        assert!(
            net.transitions
                .iter()
                .any(|t| t.label == ActionLabel::FnComplete(expected.to_string())),
            "missing FnComplete({expected}) transition in extracted net"
        );
    }

    let fork = net
        .transitions
        .iter()
        .find(|t| t.name.starts_with("main::scope_fork_"))
        .expect("missing main::scope_fork transition");
    let out_weight_for = |place_name: &str| -> usize {
        let pid = net
            .places
            .iter()
            .find(|p| p.name == place_name)
            .unwrap_or_else(|| panic!("missing place {place_name}"))
            .id;
        net.arcs
            .iter()
            .filter(|a| a.transition == fork.id && a.place == pid && a.dir == ArcDir::Out)
            .map(|a| a.weight)
            .sum()
    };

    assert_eq!(out_weight_for("writer::start"), 1, "expected 1 writer token from scope_fork");
    assert_eq!(out_weight_for("reader::start"), 2, "expected 2 reader tokens from scope_fork");
}

#[test]
fn conditional_move_guard_drop_flag_preserves_exact_unlock() {
    let src = r#"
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
"#;
    let res = extract_source_str("drop_flag_test", src).expect("extract drop_flag_test");
    let net = &res.impl_net;

    assert!(
        net.places
            .iter()
            .any(|p| p.role == PlaceRole::Mutex && p.name.contains("barrier")),
        "missing barrier mutex place"
    );

    let notify = net
        .transitions
        .iter()
        .find(|t| {
            t.label
                == ActionLabel::Sync {
                    op: "notify_all".into(),
                    resource: "ready".into(),
                }
        })
        .expect("missing notify_all(ready) transition");

    let ctrl_places: BTreeSet<usize> = net
        .places
        .iter()
        .filter(|p| matches!(p.role, PlaceRole::Control | PlaceRole::ControlEnd))
        .map(|p| p.id)
        .collect();

    let mut queue: VecDeque<usize> = net
        .arcs
        .iter()
        .filter(|a| a.transition == notify.id && a.dir == ArcDir::Out && ctrl_places.contains(&a.place))
        .map(|a| a.place)
        .collect();
    assert!(!queue.is_empty(), "notify_all must produce a control place token");

    let mut visited = BTreeSet::new();
    let mut saw_unlock = false;
    while let Some(pid) = queue.pop_front() {
        if !visited.insert(pid) {
            continue;
        }
        for arc in net.arcs.iter().filter(|a| a.place == pid && a.dir == ArcDir::In) {
            let tr = net
                .transitions
                .iter()
                .find(|t| t.id == arc.transition)
                .expect("transition referenced by arc must exist");
            if tr.label
                == (ActionLabel::Sync {
                    op: "unlock".into(),
                    resource: "barrier".into(),
                })
            {
                saw_unlock = true;
                continue;
            }
            assert_ne!(
                tr.label,
                ActionLabel::FnComplete("worker".into()),
                "notify_all path reached FnComplete(worker) without unlocking barrier"
            );
            for out in net
                .arcs
                .iter()
                .filter(|a| a.transition == tr.id && a.dir == ArcDir::Out && ctrl_places.contains(&a.place))
            {
                queue.push_back(out.place);
            }
        }
    }
    assert!(saw_unlock, "notify_all path must pass through unlock(barrier)");
}

#[test]
fn mutably_borrowed_bool_local_is_not_constant_folded() {
    let src = r#"
#![forbid(unsafe_code)]
use std::sync::{Arc, Mutex};

pub struct Shared {
    pub a: Mutex<i64>,
    pub b: Mutex<i64>,
}

fn flip(flag: &mut bool) {
    *flag = false;
}

// @fn_begin(worker)
pub fn task_worker(shared: Arc<Shared>) {
    let mut flag = true;
    flip(&mut flag);
    if flag {
        let _g = shared.a.lock().unwrap();
    } else {
        let _g = shared.b.lock().unwrap();
    }
}
// @fn_end(worker)
"#;
    let res = extract_source_str("mut_borrow_fold_test", src).expect("extract mut_borrow_fold_test");
    let net = &res.impl_net;
    let start_pid = net
        .places
        .iter()
        .find(|p| p.name == "worker::start")
        .expect("missing worker::start")
        .id;

    let mut queue = VecDeque::from([start_pid]);
    let mut visited = BTreeSet::new();
    let mut saw_lock_a = false;
    let mut saw_lock_b = false;
    while let Some(pid) = queue.pop_front() {
        if !visited.insert(pid) {
            continue;
        }
        for arc in net.arcs.iter().filter(|a| a.place == pid && a.dir == ArcDir::In) {
            let tr = net
                .transitions
                .iter()
                .find(|t| t.id == arc.transition)
                .expect("transition must exist");
            match &tr.label {
                ActionLabel::Sync { op, resource } if op == "lock" && resource == "a" => {
                    saw_lock_a = true;
                }
                ActionLabel::Sync { op, resource } if op == "lock" && resource == "b" => {
                    saw_lock_b = true;
                }
                _ => {}
            }
            for out in net
                .arcs
                .iter()
                .filter(|a| a.transition == tr.id && a.dir == ArcDir::Out)
            {
                let place = net
                    .places
                    .iter()
                    .find(|p| p.id == out.place)
                    .expect("place must exist");
                if matches!(place.role, PlaceRole::Control | PlaceRole::ControlEnd) {
                    queue.push_back(place.id);
                }
            }
        }
    }

    assert!(saw_lock_a, "expected lock(a) branch to remain reachable");
    assert!(
        saw_lock_b,
        "expected lock(b) branch to remain reachable after flip(&mut flag)"
    );
}
