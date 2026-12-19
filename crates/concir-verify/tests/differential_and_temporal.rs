//! Differential tests (Interpreter vs Petri Engine, POR on vs off) and
//! bounded-truncation / branching-vs-linear temporal semantics tests (R1 Section 2).

use concir_ir::ast::Program;
use concir_sem::outcome::Outcome;
use concir_verify::contract::ContractSpec;
use concir_verify::model_check::{verify_program_with_por, EngineKind};

fn parse_prog(src: &str) -> Program {
    serde_json::from_str(src).expect("valid ConcIR program JSON")
}

fn parse_contract(src: &str) -> ContractSpec {
    serde_json::from_str(src).expect("valid contract JSON")
}

const PROGRESS_AND_TRAP_PROG: &str = r#"{
    "program": "ag_ef_bounded_test",
    "version": "4.0.0",
    "entry": "main::main",
    "modules": [{
        "name": "main",
        "resources": [
            {"name": "m", "kind": "sync", "type": "Mutex", "mode": "Sync"},
            {"name": "step", "kind": "var", "type": "Var", "base": {"Int": [0, 8]}, "init": 0},
            {"name": "goal", "kind": "var", "type": "Var", "base": "Bool", "init": false},
            {"name": "dead", "kind": "var", "type": "Var", "base": "Bool", "init": false}
        ],
        "protection": [
            {"var": "step", "lock": "m"},
            {"var": "goal", "lock": "m"},
            {"var": "dead", "lock": "m"}
        ],
        "functions": [
            {
                "name": "worker",
                "kind": "normal",
                "body": [
                    {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                    {"sid": "s2", "kind": "write_shared", "resource": "step", "expr": "step + 1"},
                    {"sid": "s3", "kind": "write_shared", "resource": "step", "expr": "step + 1"},
                    {"sid": "s4", "kind": "write_shared", "resource": "step", "expr": "step + 1"},
                    {"sid": "s5", "kind": "write_shared", "resource": "goal", "expr": "true"},
                    {"sid": "s6", "kind": "mutex_unlock", "resource": "m"},
                    {"sid": "s7", "kind": "return"}
                ]
            },
            {
                "name": "main",
                "kind": "normal",
                "body": [
                    {"sid": "s1", "kind": "spawn", "func": "worker", "handle": "h1"},
                    {"sid": "s2", "kind": "join", "handle": "h1"},
                    {"sid": "s3", "kind": "return"}
                ]
            }
        ]
    }]
}"#;

#[test]
fn truncated_ag_ef_returns_unknown_never_false_fail_or_pass() {
    let prog = parse_prog(PROGRESS_AND_TRAP_PROG);
    // Goal `goal == true` is reachable at depth > 2, so `max_states = 3` truncates
    // before any goal state is seen. Outcome MUST be Unknown (never false Fail or Pass).
    let truncated_spec = parse_contract(
        r#"{
            "name": "ag_ef_truncated",
            "properties": [
                {"id": "ag_ef_goal", "kind": "always_reachable", "goal": {"kind": "var_eq", "resource": "main::goal", "value": true}}
            ],
            "bounds": {"max_states": 3}
        }"#,
    );
    for engine in [EngineKind::Interpreter, EngineKind::Petri] {
        let rep = verify_program_with_por(&prog, &truncated_spec, engine, true);
        assert!(!rep.complete);
        assert!(rep.truncated);
        assert!(rep.frontier_state_count > 0);
        assert_eq!(rep.outcome, Outcome::Unknown, "engine={engine:?} rep={rep:?}");
        assert_eq!(rep.properties[0].outcome, Outcome::Unknown);
        // Branching-time AG EF conservatively disables POR and records reason.
        assert!(!rep.por_effective);
        assert_eq!(
            rep.por_disabled_reason.as_deref(),
            Some("branching_time_ctl_or_ag_ef_property")
        );
    }

    // With sufficient bounds, AG EF passes cleanly on both engines.
    let full_spec = parse_contract(
        r#"{
            "name": "ag_ef_full",
            "properties": [
                {"id": "ag_ef_goal", "kind": "always_reachable", "goal": {"kind": "var_eq", "resource": "main::goal", "value": true}}
            ],
            "bounds": {"max_states": 256}
        }"#,
    );
    let r_interp = verify_program_with_por(&prog, &full_spec, EngineKind::Interpreter, true);
    let r_petri = verify_program_with_por(&prog, &full_spec, EngineKind::Petri, true);
    assert_eq!(r_interp.outcome, Outcome::Pass);
    assert_eq!(r_petri.outcome, Outcome::Pass);
}

#[test]
fn truncated_graph_with_closed_dead_end_proves_ag_ef_fail() {
    // Fast trap vs slow goal: if `w1` writes `x = 1` before `w2` checks `x == 0`,
    // `w2` skips setting `goal = true` and both reach a closed terminal state at depth ~6.
    // Meanwhile the branch where `w2` sees `x == 0` first takes many steps, truncating at `max_states = 24`.
    let prog = parse_prog(
        r#"{
            "program": "closed_trap_test",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "x", "kind": "var", "type": "Var", "base": {"Int": [0, 2]}, "init": 0},
                    {"name": "step", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 0},
                    {"name": "goal", "kind": "var", "type": "Var", "base": "Bool", "init": false}
                ],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "write_shared", "resource": "x", "expr": "1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "w2",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "branch", "cond": "x == 0", "then": "s2", "else": "s11"},
                            {"sid": "s2", "kind": "write_shared", "resource": "step", "expr": "1"},
                            {"sid": "s3", "kind": "write_shared", "resource": "step", "expr": "2"},
                            {"sid": "s4", "kind": "write_shared", "resource": "step", "expr": "3"},
                            {"sid": "s5", "kind": "write_shared", "resource": "step", "expr": "4"},
                            {"sid": "s6", "kind": "write_shared", "resource": "step", "expr": "5"},
                            {"sid": "s7", "kind": "write_shared", "resource": "step", "expr": "6"},
                            {"sid": "s8", "kind": "write_shared", "resource": "step", "expr": "7"},
                            {"sid": "s9", "kind": "write_shared", "resource": "step", "expr": "8"},
                            {"sid": "s10", "kind": "write_shared", "resource": "goal", "expr": "true"},
                            {"sid": "s11", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "w1", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "w2", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    let spec = parse_contract(
        r#"{
            "name": "closed_trap",
            "properties": [
                {"id": "ag_ef_goal", "kind": "always_reachable", "goal": {"kind": "var_eq", "resource": "main::goal", "value": true}}
            ],
            "bounds": {"max_depth": 11}
        }"#,
    );
    let rep_i = verify_program_with_por(&prog, &spec, EngineKind::Interpreter, true);
    let rep_p = verify_program_with_por(&prog, &spec, EngineKind::Petri, true);
    assert_eq!(rep_i.outcome, Outcome::Fail, "interp: {rep_i:?}");
    assert_eq!(rep_p.outcome, Outcome::Fail, "petri: {rep_p:?}");
}

#[test]
fn differential_interp_vs_petri_and_por_on_vs_off_agree() {
    let abba_buggy: Program = serde_json::from_str(include_str!("../../../tests/repro_bench/already_correct.json"))
        .expect("already_correct.json");
    let safety_contract = parse_contract(
        r#"{
            "name": "diff_safety",
            "properties": [
                {"id": "dl", "kind": "deadlock_free"},
                {"id": "health", "kind": "health", "checks": ["deadlock", "data_race", "resource_leak"]}
            ]
        }"#,
    );
    let i_por = verify_program_with_por(&abba_buggy, &safety_contract, EngineKind::Interpreter, true);
    let i_nopor = verify_program_with_por(&abba_buggy, &safety_contract, EngineKind::Interpreter, false);
    let p_por = verify_program_with_por(&abba_buggy, &safety_contract, EngineKind::Petri, true);
    let p_nopor = verify_program_with_por(&abba_buggy, &safety_contract, EngineKind::Petri, false);

    assert_eq!(i_por.outcome, Outcome::Pass);
    assert_eq!(i_por.outcome, i_nopor.outcome);
    assert_eq!(p_por.outcome, p_nopor.outcome);
    assert_eq!(i_por.outcome, p_por.outcome);
    assert!(!i_nopor.por_effective);
    assert_eq!(
        i_nopor.por_disabled_reason.as_deref(),
        Some("disabled_by_caller (--no-por)")
    );
}

fn assert_differential_4way(name: &str, prog: &Program, contract: &ContractSpec, expected: Outcome) {
    let i_por = verify_program_with_por(prog, contract, EngineKind::Interpreter, true);
    let i_nopor = verify_program_with_por(prog, contract, EngineKind::Interpreter, false);
    let p_por = verify_program_with_por(prog, contract, EngineKind::Petri, true);
    let p_nopor = verify_program_with_por(prog, contract, EngineKind::Petri, false);
    assert_eq!(i_por.outcome, expected, "{name} i_por: {i_por:?}");
    assert_eq!(i_nopor.outcome, expected, "{name} i_nopor: {i_nopor:?}");
    assert_eq!(p_por.outcome, expected, "{name} p_por: {p_por:?}");
    assert_eq!(p_nopor.outcome, expected, "{name} p_nopor: {p_nopor:?}");
}

#[test]
fn r2_p1_differential_condvar_semaphore_channel_atomic_and_multiphase_por() {
    // 1. Condvar + Mutex wait/notify handshake (safe).
    let condvar_prog = parse_prog(
        r#"{
            "program": "diff_condvar",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "m", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "cv", "kind": "sync", "type": "Condvar", "mode": "Sync"},
                    {"name": "ready", "kind": "var", "type": "Var", "base": "Bool", "init": false}
                ],
                "protection": [{"var": "ready", "lock": "m"}],
                "functions": [
                    {
                        "name": "waiter",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                            {"sid": "s2", "kind": "branch", "cond": "ready == true", "then": "s4", "else": "s3"},
                            {"sid": "s3", "kind": "condvar_wait", "condvar": "cv", "lock": "m"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "m"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    },
                    {
                        "name": "signaler",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "mutex_lock", "resource": "m"},
                            {"sid": "s2", "kind": "write_shared", "resource": "ready", "expr": "true"},
                            {"sid": "s3", "kind": "condvar_notify", "condvar": "cv"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "m"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "waiter", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "signaler", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    let dl_contract = parse_contract(
        r#"{"name": "dl", "properties": [{"id": "dl", "kind": "deadlock_free"}]}"#,
    );
    assert_differential_4way("condvar", &condvar_prog, &dl_contract, Outcome::Pass);

    // 2. Semaphore permit acquire/release (bounded permits = 1).
    let sem_prog = parse_prog(
        r#"{
            "program": "diff_semaphore",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "sem", "kind": "sync", "type": "Semaphore", "mode": "Sync", "count": 1},
                    {"name": "done", "kind": "var", "type": "Var", "base": {"Int": [0, 4]}, "init": 0}
                ],
                "protection": [],
                "functions": [
                    {
                        "name": "worker",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "semaphore_acquire", "resource": "sem"},
                            {"sid": "s2", "kind": "write_shared", "resource": "done", "expr": "done + 1"},
                            {"sid": "s3", "kind": "semaphore_release", "resource": "sem"},
                            {"sid": "s4", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "worker", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "worker", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("semaphore", &sem_prog, &dl_contract, Outcome::Pass);

    // 3. Bounded channel send/recv + failure when producer forgets send.
    let chan_prog = parse_prog(
        r#"{
            "program": "diff_channel",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "ch", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 8]}, "capacity": 1},
                    {"name": "v", "kind": "var", "type": "Var", "base": {"Int": [0, 8]}, "init": 0}
                ],
                "protection": [],
                "functions": [
                    {
                        "name": "tx",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_send", "channel": "ch", "value": "3"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "rx",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_recv", "channel": "ch", "dst": "v"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "tx", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "rx", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    let chan_contract = parse_contract(
        r#"{
            "name": "chan",
            "properties": [
                {"id": "dl", "kind": "deadlock_free"},
                {"id": "done", "kind": "always_reachable", "goal": {"kind": "var_eq", "resource": "main::v", "value": 3}}
            ]
        }"#,
    );
    assert_differential_4way("channel_ok", &chan_prog, &chan_contract, Outcome::Pass);

    let mut chan_bug = chan_prog.clone();
    chan_bug.modules[0].functions[0].body.remove(0);
    assert_differential_4way("channel_deadlock", &chan_bug, &dl_contract, Outcome::Fail);

    // 4. Atomic CAS + load + independent multi-phase workers confirming genuine POR pruning (> 0 pruned).
    let atomic_por_prog = parse_prog(
        r#"{
            "program": "diff_atomic_por",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "m1", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "m2", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "flag", "kind": "var", "type": "Atomic", "base": {"Int": [0, 4]}, "init": 0},
                    {"name": "l1", "kind": "var", "type": "Var", "base": {"Int": [0, 4]}, "init": 0},
                    {"name": "l2", "kind": "var", "type": "Var", "base": {"Int": [0, 4]}, "init": 0}
                ],
                "protection": [{"var": "l1", "lock": "m1"}, {"var": "l2", "lock": "m2"}],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "locals": [{"name": "tmp", "type": "Int", "init": 0}],
                        "body": [
                            {"sid": "s0", "kind": "assign_local", "target": "tmp", "expr": "1"},
                            {"sid": "s1", "kind": "mutex_lock", "resource": "m1"},
                            {"sid": "s2", "kind": "write_shared", "resource": "l1", "expr": "1"},
                            {"sid": "s3", "kind": "atomic_store", "resource": "flag", "value": "1"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "m1"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    },
                    {
                        "name": "w2",
                        "kind": "normal",
                        "locals": [{"name": "tmp", "type": "Int", "init": 0}],
                        "body": [
                            {"sid": "s0", "kind": "assign_local", "target": "tmp", "expr": "2"},
                            {"sid": "s1", "kind": "mutex_lock", "resource": "m2"},
                            {"sid": "s2", "kind": "write_shared", "resource": "l2", "expr": "2"},
                            {"sid": "s3", "kind": "atomic_cas", "resource": "flag", "expected": "0", "desired": "2", "dst": "l2"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "m2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "w1", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "w2", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    let i_por = verify_program_with_por(&atomic_por_prog, &dl_contract, EngineKind::Interpreter, true);
    let i_nopor = verify_program_with_por(&atomic_por_prog, &dl_contract, EngineKind::Interpreter, false);
    let p_por = verify_program_with_por(&atomic_por_prog, &dl_contract, EngineKind::Petri, true);
    let p_nopor = verify_program_with_por(&atomic_por_prog, &dl_contract, EngineKind::Petri, false);
    assert_eq!(i_por.outcome, Outcome::Pass);
    assert_eq!(i_nopor.outcome, Outcome::Pass);
    assert_eq!(p_por.outcome, Outcome::Pass);
    assert_eq!(p_nopor.outcome, Outcome::Pass);
    assert!(
        i_por.por_effective && i_por.por_pruned_transitions > 0,
        "expected Interpreter POR pruning > 0 on independent multi-phase workers, got {i_por:?}"
    );
}

#[test]
fn differential_before_completion_and_action_sequence_agree_across_engines() {
    let lock_prog = parse_prog(
        r#"{
            "program": "diff_before_completion",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"}
                ],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "mutex_lock", "resource": "a"},
                            {"sid": "s2", "kind": "mutex_lock", "resource": "b"},
                            {"sid": "s3", "kind": "mutex_unlock", "resource": "b"},
                            {"sid": "s4", "kind": "mutex_unlock", "resource": "a"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "w1", "handle": "h1"},
                            {"sid": "s2", "kind": "join", "handle": "h1"},
                            {"sid": "s3", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    let bc_contract = parse_contract(
        r#"{
            "name": "bc_contract",
            "properties": [
                {
                    "id": "bc",
                    "kind": "before_completion",
                    "witness": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]},
                    "completion": {"kind": "function_completed", "function": "main::w1"}
                }
            ]
        }"#,
    );
    for engine in [EngineKind::Interpreter, EngineKind::Petri] {
        for por in [true, false] {
            let rep = verify_program_with_por(&lock_prog, &bc_contract, engine, por);
            assert_eq!(rep.outcome, Outcome::Pass, "engine={engine:?} por={por} rep={rep:?}");
        }
    }

    // Channel handshake with capacity=0 (rendezvous) and capacity=1 must agree across Interpreter and Petri.
    for cap in [0, 1] {
        let ch_prog_str = format!(
            r#"{{
                "program": "diff_channel_{cap}",
                "version": "4.0.0",
                "entry": "main::main",
                "modules": [{{
                    "name": "main",
                    "resources": [
                        {{"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {{"Int": [0, 10]}}, "capacity": {cap}}}
                    ],
                    "functions": [
                        {{
                            "name": "producer",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "channel_send", "channel": "q", "value": "1"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "consumer",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "_"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"}},
                                {{"sid": "s2", "kind": "spawn", "func": "consumer", "handle": "h2"}},
                                {{"sid": "s3", "kind": "join", "handle": "h1"}},
                                {{"sid": "s4", "kind": "join", "handle": "h2"}},
                                {{"sid": "s5", "kind": "return"}}
                            ]
                        }}
                    ]
                }}]
            }}"#
        );
        let ch_prog = parse_prog(&ch_prog_str);
        let seq_contract = parse_contract(
            r#"{
                "name": "seq_contract",
                "properties": [
                    {
                        "id": "seq",
                        "kind": "action_sequence",
                        "mode": "subsequence",
                        "steps": [
                            {"op": "channel_send", "function": "main::producer", "resource": "main::q"},
                            {"op": "channel_recv", "function": "main::consumer", "resource": "main::q"}
                        ]
                    }
                ]
            }"#,
        );
        for engine in [EngineKind::Interpreter, EngineKind::Petri] {
            for por in [true, false] {
                let rep = verify_program_with_por(&ch_prog, &seq_contract, engine, por);
                assert_eq!(rep.outcome, Outcome::Pass, "cap={cap} engine={engine:?} por={por} rep={rep:?}");
            }
        }
    }
}

#[test]
fn r4_before_completion_per_invocation_differential() {
    // 1. Sequential two invocations of `w1`: pass when both acquire; fail when either 1st or 2nd skips.
    let build_seq = |m1: i32, m2: i32| {
        parse_prog(&format!(
            r#"{{
                "program": "r4_bc_seq_{m1}_{m2}",
                "version": "4.0.0",
                "entry": "main::main",
                "modules": [{{
                    "name": "main",
                    "resources": [
                        {{"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"}},
                        {{"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"}},
                        {{"name": "mode", "kind": "var", "type": "Var", "base": {{"Int": [0, 2]}}, "init": 1}}
                    ],
                    "functions": [
                        {{
                            "name": "w1",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "branch", "cond": "mode == 1", "then": "s2", "else": "s6"}},
                                {{"sid": "s2", "kind": "mutex_lock", "resource": "a"}},
                                {{"sid": "s3", "kind": "mutex_lock", "resource": "b"}},
                                {{"sid": "s4", "kind": "mutex_unlock", "resource": "b"}},
                                {{"sid": "s5", "kind": "mutex_unlock", "resource": "a"}},
                                {{"sid": "s6", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "write_shared", "resource": "mode", "expr": "{m1}"}},
                                {{"sid": "s2", "kind": "call", "func": "w1"}},
                                {{"sid": "s3", "kind": "write_shared", "resource": "mode", "expr": "{m2}"}},
                                {{"sid": "s4", "kind": "call", "func": "w1"}},
                                {{"sid": "s5", "kind": "return"}}
                            ]
                        }}
                    ]
                }}]
            }}"#
        ))
    };

    let per_inv = parse_contract(
        r#"{
            "name": "bc_per_inv",
            "properties": [{
                "id": "bc",
                "kind": "before_completion",
                "scope": "per_invocation",
                "witness": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]},
                "completion": {"kind": "function_completed", "function": "main::w1"}
            }]
        }"#,
    );
    let exec_scope = parse_contract(
        r#"{
            "name": "bc_exec",
            "properties": [{
                "id": "bc",
                "kind": "before_completion",
                "scope": "execution",
                "witness": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]},
                "completion": {"kind": "function_completed", "function": "main::w1"}
            }]
        }"#,
    );

    assert_differential_4way("bc_both_ok", &build_seq(1, 1), &per_inv, Outcome::Pass);
    assert_differential_4way("bc_skip_1st", &build_seq(0, 1), &per_inv, Outcome::Fail);
    assert_differential_4way("bc_skip_2nd", &build_seq(1, 0), &per_inv, Outcome::Fail);
    // Legacy execution scope remains backward compatible (passes when 1st acquires and 2nd skips).
    assert_differential_4way("bc_legacy_exec_skip_2nd", &build_seq(1, 0), &exec_scope, Outcome::Pass);

    // 2. Parallel same-name threads: one acquires both locks, the other skips based on atomic turn.
    let par_same = parse_prog(
        r#"{
            "program": "r4_bc_parallel_same",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "ticket", "kind": "var", "type": "Atomic", "base": {"Int": [0, 2]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "locals": [{"name": "mine", "type": "Int", "init": 0}],
                        "body": [
                            {"sid": "s1", "kind": "atomic_cas", "resource": "ticket", "expected": "0", "desired": "1", "dst": "mine"},
                            {"sid": "s2", "kind": "branch", "cond": "mine == 0", "then": "s3", "else": "s7"},
                            {"sid": "s3", "kind": "mutex_lock", "resource": "a"},
                            {"sid": "s4", "kind": "mutex_lock", "resource": "b"},
                            {"sid": "s5", "kind": "mutex_unlock", "resource": "b"},
                            {"sid": "s6", "kind": "mutex_unlock", "resource": "a"},
                            {"sid": "s7", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "w1", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "w1", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("bc_parallel_same_per_inv", &par_same, &per_inv, Outcome::Fail);
    let exec_before_main_done = parse_contract(
        r#"{
            "name": "bc_exec_main",
            "properties": [{
                "id": "bc",
                "kind": "before_completion",
                "scope": "execution",
                "witness": {"kind": "holds_all", "function": "main::w1", "resources": ["main::a", "main::b"]},
                "completion": {"kind": "function_completed", "function": "main::main"}
            }]
        }"#,
    );
    assert_differential_4way("bc_parallel_same_exec_main", &par_same, &exec_before_main_done, Outcome::Pass);

    // 2b. Genuinely reachable 2-branch fork (atomic stores set `choice` to 0 or 1):
    // confirm both branches are reachable via `reachability`, then compare both-acquire vs one-side-skip.
    let make_fork = |else_acquires: bool| {
        let w1_body = if else_acquires {
            r#"[
                {"sid": "s1", "kind": "branch", "cond": "choice == 1", "then": "s3", "else": "s3"},
                {"sid": "s2", "kind": "nop"},
                {"sid": "s3", "kind": "mutex_lock", "resource": "a"},
                {"sid": "s4", "kind": "mutex_lock", "resource": "b"},
                {"sid": "s5", "kind": "mutex_unlock", "resource": "b"},
                {"sid": "s6", "kind": "mutex_unlock", "resource": "a"},
                {"sid": "s7", "kind": "return"}
            ]"#
        } else {
            r#"[
                {"sid": "s1", "kind": "branch", "cond": "choice == 1", "then": "s6", "else": "s3"},
                {"sid": "s2", "kind": "nop"},
                {"sid": "s3", "kind": "mutex_lock", "resource": "a"},
                {"sid": "s4", "kind": "mutex_unlock", "resource": "a"},
                {"sid": "s5", "kind": "return"},
                {"sid": "s6", "kind": "mutex_lock", "resource": "a"},
                {"sid": "s7", "kind": "mutex_lock", "resource": "b"},
                {"sid": "s8", "kind": "mutex_unlock", "resource": "b"},
                {"sid": "s9", "kind": "mutex_unlock", "resource": "a"},
                {"sid": "s10", "kind": "return"}
            ]"#
        };
        parse_prog(&format!(
            r#"{{
                "program": "r4_bc_2branch_{else_acquires}",
                "version": "4.0.0",
                "entry": "main::main",
                "modules": [{{
                    "name": "main",
                    "resources": [
                        {{"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"}},
                        {{"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"}},
                        {{"name": "choice", "kind": "var", "type": "Atomic", "base": {{"Int": [0, 2]}}, "init": 0}}
                    ],
                    "functions": [
                        {{
                            "name": "setter0",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "atomic_store", "resource": "choice", "value": "0"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "setter1",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "atomic_store", "resource": "choice", "value": "1"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "w1",
                            "kind": "normal",
                            "body": {w1_body}
                        }},
                        {{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "spawn", "func": "setter0", "handle": "h0"}},
                                {{"sid": "s2", "kind": "spawn", "func": "setter1", "handle": "h1"}},
                                {{"sid": "s3", "kind": "join", "handle": "h0"}},
                                {{"sid": "s4", "kind": "join", "handle": "h1"}},
                                {{"sid": "s5", "kind": "call", "func": "w1"}},
                                {{"sid": "s6", "kind": "return"}}
                            ]
                        }}
                    ]
                }}]
            }}"#
        ))
    };
    let both_branches_reach = parse_contract(
        r#"{
            "name": "both_branches",
            "properties": [
                {"id": "c0", "kind": "reachability", "goal": {"kind": "var_eq", "resource": "main::choice", "value": 0}},
                {"id": "c1", "kind": "reachability", "goal": {"kind": "var_eq", "resource": "main::choice", "value": 1}}
            ]
        }"#,
    );
    let fork_both_ok = make_fork(true);
    let fork_one_skip = make_fork(false);
    assert_differential_4way("bc_fork_both_reachable", &fork_one_skip, &both_branches_reach, Outcome::Pass);
    assert_differential_4way("bc_fork_both_ok", &fork_both_ok, &per_inv, Outcome::Pass);
    assert_differential_4way("bc_fork_one_skip", &fork_one_skip, &per_inv, Outcome::Fail);

    // 3a. Nested recursive invocation BEFORE outer acquires locks:
    // inner `w1` returns while neither frame holds locks, then outer acquires `a` and `b`.
    // PerInvocation MUST fail (inner frame never saw holds_all), while Execution passes.
    let nested_before_lock = parse_prog(
        r#"{
            "program": "r4_bc_nested_before_lock",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "depth", "kind": "var", "type": "Var", "base": {"Int": [0, 3]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "branch", "cond": "depth == 0", "then": "s2", "else": "s8"},
                            {"sid": "s2", "kind": "write_shared", "resource": "depth", "expr": "1"},
                            {"sid": "s3", "kind": "call", "func": "w1"},
                            {"sid": "s4", "kind": "mutex_lock", "resource": "a"},
                            {"sid": "s5", "kind": "mutex_lock", "resource": "b"},
                            {"sid": "s6", "kind": "mutex_unlock", "resource": "b"},
                            {"sid": "s7", "kind": "mutex_unlock", "resource": "a"},
                            {"sid": "s8", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "call", "func": "w1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("bc_nested_before_lock_per_inv", &nested_before_lock, &per_inv, Outcome::Fail);
    assert_differential_4way("bc_nested_before_lock_exec_w1", &nested_before_lock, &exec_scope, Outcome::Fail);
    assert_differential_4way("bc_nested_before_lock_exec_main", &nested_before_lock, &exec_before_main_done, Outcome::Pass);

    // 3b. Nested call WHILE outer already holds locks: ConcIR tracks lock ownership per thread
    // (not per call frame), so the inner frame observes the thread's held locks -> Pass.
    let nested_while_holding = parse_prog(
        r#"{
            "program": "r4_bc_nested_while_holding",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "a", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "b", "kind": "sync", "type": "Mutex", "mode": "Sync"},
                    {"name": "depth", "kind": "var", "type": "Var", "base": {"Int": [0, 3]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "w1",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "branch", "cond": "depth == 0", "then": "s2", "else": "s8"},
                            {"sid": "s2", "kind": "write_shared", "resource": "depth", "expr": "1"},
                            {"sid": "s3", "kind": "mutex_lock", "resource": "a"},
                            {"sid": "s4", "kind": "mutex_lock", "resource": "b"},
                            {"sid": "s5", "kind": "call", "func": "w1"},
                            {"sid": "s6", "kind": "mutex_unlock", "resource": "b"},
                            {"sid": "s7", "kind": "mutex_unlock", "resource": "a"},
                            {"sid": "s8", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "call", "func": "w1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("bc_nested_while_holding_per_inv", &nested_while_holding, &per_inv, Outcome::Pass);
}

#[test]
fn r4_channel_delivery_provenance_and_value_differential() {
    let delivery_val1 = parse_contract(
        r#"{
            "name": "cd_val1",
            "properties": [{
                "id": "cd",
                "kind": "channel_delivery",
                "channel": "main::q",
                "sender": "main::producer",
                "receiver": "main::consumer",
                "expected_value": 1
            }]
        }"#,
    );
    let delivery_val9 = parse_contract(
        r#"{
            "name": "cd_val9",
            "properties": [{
                "id": "cd",
                "kind": "channel_delivery",
                "channel": "main::q",
                "sender": "main::producer",
                "receiver": "main::consumer",
                "expected_value": 9
            }]
        }"#,
    );

    let make_steal = |resend_val: i32| {
        parse_prog(&format!(
            r#"{{
                "program": "r4_cd_steal_{resend_val}",
                "version": "4.0.0",
                "entry": "main::main",
                "modules": [{{
                    "name": "main",
                    "resources": [
                        {{"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {{"Int": [0, 10]}}, "capacity": 1}},
                        {{"name": "v_out", "kind": "var", "type": "Var", "base": {{"Int": [0, 10]}}, "init": 0}},
                        {{"name": "v_tmp", "kind": "var", "type": "Var", "base": {{"Int": [0, 10]}}, "init": 0}}
                    ],
                    "functions": [
                        {{
                            "name": "producer",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "channel_send", "channel": "q", "value": "1"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "consumer",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "v_out"}},
                                {{"sid": "s2", "kind": "return"}}
                            ]
                        }},
                        {{
                            "name": "main",
                            "kind": "normal",
                            "body": [
                                {{"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"}},
                                {{"sid": "s2", "kind": "channel_recv", "channel": "q", "dst": "v_tmp"}},
                                {{"sid": "s3", "kind": "channel_send", "channel": "q", "value": "{resend_val}"}},
                                {{"sid": "s4", "kind": "spawn", "func": "consumer", "handle": "h2"}},
                                {{"sid": "s5", "kind": "join", "handle": "h1"}},
                                {{"sid": "s6", "kind": "join", "handle": "h2"}},
                                {{"sid": "s7", "kind": "return"}}
                            ]
                        }}
                    ]
                }}]
            }}"#
        ))
    };

    assert_differential_4way("cd_steal_resend_7", &make_steal(7), &delivery_val1, Outcome::Fail);
    assert_differential_4way("cd_steal_resend_1", &make_steal(1), &delivery_val1, Outcome::Fail);

    // Init v_out = 9, producer sends 1 -> consumer receives 1 (must FAIL expected_value = 9).
    let init9_recv1 = parse_prog(
        r#"{
            "program": "r4_cd_init9_recv1",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 10]}, "capacity": 1},
                    {"name": "v_out", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 9}
                ],
                "functions": [
                    {
                        "name": "producer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_send", "channel": "q", "value": "1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "consumer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "v_out"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "consumer", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("cd_init9_recv1", &init9_recv1, &delivery_val9, Outcome::Fail);

    // Producer sends 9, consumer receives 9 and immediately overwrites v_out with 1 -> MUST PASS expected_value = 9!
    let recv9_overwrite1 = parse_prog(
        r#"{
            "program": "r4_cd_recv9_overwrite1",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 10]}, "capacity": 1},
                    {"name": "v_out", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "producer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_send", "channel": "q", "value": "9"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "consumer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "v_out"},
                            {"sid": "s2", "kind": "write_shared", "resource": "v_out", "expr": "1"},
                            {"sid": "s3", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "consumer", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("cd_recv9_overwrite1", &recv9_overwrite1, &delivery_val9, Outcome::Pass);

    // Competing receivers (main may also recv) -> FAIL because an execution exists where main takes the message.
    let competing = parse_prog(
        r#"{
            "program": "r4_cd_competing",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 10]}, "capacity": 1},
                    {"name": "v_out", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "producer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_send", "channel": "q", "value": "1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "consumer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "v_out"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "consumer", "handle": "h2"},
                            {"sid": "s3", "kind": "channel_recv", "channel": "q", "dst": "v_out"},
                            {"sid": "s4", "kind": "join", "handle": "h1"},
                            {"sid": "s5", "kind": "join", "handle": "h2"},
                            {"sid": "s6", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("cd_competing_recv", &competing, &delivery_val1, Outcome::Fail);

    // Rendezvous (capacity = 0): clean producer->consumer passes; wrong sender fails.
    let rendezvous = parse_prog(
        r#"{
            "program": "r4_cd_rendezvous",
            "version": "4.0.0",
            "entry": "main::main",
            "modules": [{
                "name": "main",
                "resources": [
                    {"name": "q", "kind": "sync", "type": "Channel", "mode": "Sync", "base": {"Int": [0, 10]}, "capacity": 0},
                    {"name": "v_out", "kind": "var", "type": "Var", "base": {"Int": [0, 10]}, "init": 0}
                ],
                "functions": [
                    {
                        "name": "producer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_send", "channel": "q", "value": "1"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "consumer",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "channel_recv", "channel": "q", "dst": "v_out"},
                            {"sid": "s2", "kind": "return"}
                        ]
                    },
                    {
                        "name": "main",
                        "kind": "normal",
                        "body": [
                            {"sid": "s1", "kind": "spawn", "func": "producer", "handle": "h1"},
                            {"sid": "s2", "kind": "spawn", "func": "consumer", "handle": "h2"},
                            {"sid": "s3", "kind": "join", "handle": "h1"},
                            {"sid": "s4", "kind": "join", "handle": "h2"},
                            {"sid": "s5", "kind": "return"}
                        ]
                    }
                ]
            }]
        }"#,
    );
    assert_differential_4way("cd_rendezvous_ok", &rendezvous, &delivery_val1, Outcome::Pass);
    assert_differential_4way("cd_rendezvous_wrong_val", &rendezvous, &delivery_val9, Outcome::Fail);
}
