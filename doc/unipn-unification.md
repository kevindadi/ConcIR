# UniPN Intermediate-Layer Integration

`third_party/UniPN` (`kevindadi/UniPN` v0.5.0) is vendored as a non-recursive git submodule serving as ConcIR's **unified higher-order and symbolic intermediate-layer Petri-net library**.

All legacy tool-specific Petri-net frontends (`pt`, `cvn`, `hln`, `timed`, `tpn`, `labeled`) and `transfer/` have been retired in `kevindadi/UniPN#10`. `UniPN` v0.5.0 replaces domain-specific node kinds and roles with a fully generic `NetSchema` and mathematical capability traits (`PlaceCapacity`, `TransitionPriority`, `TransitionTiming`, `GuardPredicate`, `StateUpdater`, `VariableAccess`), adds generic token algebra (`Marking<T>`, `TokenBag<V>`, `TokenInit`), symbolic terms and parametric instantiation (`Expr::Param`, `ParamInterval`, `ParamSpec`, `instantiate()`), action-generic `TransitionSystem` / `ReachabilityGraph<S, A>`, backend-neutral `QuerySpec::DeadlockFreedomOutside`, lossless `unipn-model/3` JSON (`JsonCodec` behind optional feature `json`), native DPN / numeric-token CPN execution (`HigherOrderNetView`, `BuiltinHigherOrderBackend`), and joint dense-time + higher-order state-class reachability (`TimedStateClass<S, K>`, `TimedHigherOrderSpace`, `explore_timed_higher_order`), hardened by `proptest` differential suites and standalone `cargo-fuzz` targets.

For full architecture and developer documentation, see the two canonical docs inside the submodule:

- [UniPN Architecture (`third_party/UniPN/doc/architecture.md`)](../third_party/UniPN/doc/architecture.md)
- [UniPN Developer Guide (`third_party/UniPN/doc/developer.md`)](../third_party/UniPN/doc/developer.md)

## Integration Surface in ConcIR

- **Bidirectional bridge** (`crates/concir-pn/src/universal.rs`): `to_universal_model` / `from_universal_model` over `UniversalSchema` (`UniversalPlaceExt`, `UniversalTransitionExt`, `BoundedCapacity`), preserving `Broadcast` arcs, roles, `ActionLabel`, closed `time_window`, `DataStoreSpec` (`DataVal`, including `Unit`), `Marking<TokenInit>`, `ProfileFlag::Parametric`, and explicit `DegradationReport` tracking.
- **External & native codecs**: `export_external` / `import_external` dispatching to `unipn`'s lossless `unipn-json` (`unipn-model/3`) codec plus six zero-dependency external codecs (`pnml`, `tina`, `lola`, `romeo`, `tapaal`, `oris`) with `IdMap -> Location` witness provenance.
- **Layered operators** (`crates/concir-pn/src/operators.rs`): Farkas P-/T-semiflow invariants (`analyze_structural_invariants`), dense-time DBM state-class graphs via `to_timed_skeleton()` and `initial_count_marking()` (`analyze_timed_state_classes`), `PnBackend` execution (`run_pn_backend`), and domain-side terminal-place scoping (`concir_allowed_terminal_places` / `concir_deadlock_query` emitting `QuerySpec::DeadlockFreedomOutside` while keeping `unipn` domain-agnostic).
- **CLI, SARIF 2.1.0 & Benchmarks**: `concir export-pn`, `concir analyze-pn`, SARIF 2.1.0 output (`--format sarif` with `codeFlows[].threadFlows[]`), and `concir bench` (25 correspondence cases across `req_to_net` and `code_to_net`).
