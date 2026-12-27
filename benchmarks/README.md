# ConcIR Benchmarks

Reproducible, two-track correspondence benchmark suite evaluating both ends of the
`ConcIR <-> UniPN` pipeline:

1. **Suite 1 — Requirement -> Net (`req_to_net`, 11 cases)**:
   - 6 positive synchronous benchmarks reused from `examples/*.cir`
     (`account_transfer`, `batch_barrier`, `config_cache`, `connection_pool`,
     `task_handoff`, `visit_counter`): checks `N_req` and `N_design` lowering,
     protocol verification, `N_req <= N_design` stuttering refinement, structural
     P/T-semiflow invariants, `UniversalModel` profile lifting, and all 6 external
     codecs (`pnml`, `tina`, `lola`, `romeo`, `tapaal`, `oris`).
   - 1 positive dense-time GTSPN case (`timed_watchdog`, constructed programmatically):
     checks Merlin-Farber DBM state-class verification and exact vs `OverApprox`
     external codec degradation.
   - 4 negative `.cir` fixtures under `benchmarks/req_to_net/`:
     - `neg_abba_deadlock.cir` (ABBA deadlock caught + fixed by Loop 0)
     - `neg_wrong_milestone_order.cir` (`unexpected_milestone_order`)
     - `neg_broken_gluing.cir` (`gluing_violation`)
     - `neg_missing_milestone.cir` (`missing_milestone_capability`)

2. **Suite 2 — Code -> Net (`code_to_net`, 14 cases)**:
   - 6 positive Track B cases: emits `#![forbid(unsafe_code)]` Anchor Safe Rust
     crates from `examples/*.cir` into temporary directories, extracts MIR into
     `impl_net` + `cs`, verifies Stage 4 stuttering refinement (`O1 + O2 + O3 + await + TOCTOU + SMT`),
     computes P/T-semiflows, and round-trips `impl_net` across all 6 external codecs.
   - 1 positive Track A standalone crate under `benchmarks/code_to_net/handwritten_vault/`.
   - 7 negative/adversarial defect cases:
     - `defect_o1_hole_impurity` (injected lock acquisition inside `@hole_begin`)
     - `defect_o2_missing_sync` (removed channel `send` sync operation)
     - `defect_o3_unguarded_cell` (`benchmarks/code_to_net/defect_o3_unguarded_cell/`)
     - `defect_lock_across_await` (`benchmarks/code_to_net/defect_lock_across_await/`)
     - `defect_toctou_split` (`benchmarks/code_to_net/defect_toctou_split/`)
     - `defect_unwind_conservation` (`benchmarks/code_to_net/defect_unwind_conservation/`)
     - `defect_unsafe_boundary` (`benchmarks/code_to_net/defect_unsafe_boundary/`)

## Usage

```sh
concir bench --suite all --format markdown --solver z3
concir bench --suite req --format json
concir bench --suite code --format json --solver auto
```

Exit code is `0` when every case matches its expected verdict, classification,
and codec round-trip contract; `1` if any case diverges; `2` on invalid usage
or I/O errors.
