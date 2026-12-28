# UniPN Intermediate-Layer Integration

`third_party/UniPN` (`kevindadi/UniPN` v0.5.0) is vendored as a non-recursive git submodule serving as ConcIR's **unified higher-order and symbolic intermediate-layer Petri-net library**.

All legacy tool-specific Petri-net frontends (`pt`, `cvn`, `hln`, `timed`, `tpn`, `labeled`) and `transfer/` have been retired in `kevindadi/UniPN#10`. `UniPN` v0.5.0 replaces domain-specific node kinds and roles with a fully generic `NetSchema` and mathematical capability traits (`PlaceCapacity`, `TransitionPriority`, `TransitionTiming`, `GuardPredicate`, `StateUpdater`, `VariableAccess`), adds generic token algebra (`Marking<T>`, `TokenBag<V>`, `TokenInit`), symbolic terms and parametric instantiation (`Expr::Param`, `ParamInterval`, `ParamSpec`, `instantiate()`), action-generic `TransitionSystem` / `ReachabilityGraph<S, A>`, backend-neutral `QuerySpec::DeadlockFreedomOutside`, lossless `unipn-model/3` JSON (`JsonCodec` behind optional feature `json`), native DPN / numeric-token CPN execution (`HigherOrderNetView`, `BuiltinHigherOrderBackend`), and joint dense-time + higher-order state-class reachability (`TimedStateClass<S, K>`, `TimedHigherOrderSpace`, `explore_timed_higher_order`), hardened by `proptest` differential suites and standalone `cargo-fuzz` targets.

For full architecture and developer documentation, see the two canonical docs inside the submodule:

- [UniPN Architecture (`third_party/UniPN/doc/architecture.md`)](../third_party/UniPN/doc/architecture.md)
- [UniPN Developer Guide (`third_party/UniPN/doc/developer.md`)](../third_party/UniPN/doc/developer.md)

## Integration Surface in ConcIR

- **Domain-owned schemas & lifting** (`crates/concir-pn/src/schema.rs`, `universal.rs`):
  - `ConcirNetSchema` (declared via `define_net_schema!`) keeps all ConcIR place roles, `ActionLabel`s, `Location`s, `CoreExpr` guards, and `PnUpdate`s strictly inside `concir-pn`.
  - `ConcirTimedSchema` projects ConcIR nets directly onto pure dense-time DBM execution without going through `UniversalModel`.
  - `LiftToUniversal<ConcirNetSchema>` (`ConcirLifter`) lifts `ConcirNet` into `UniversalModel` (including structured `BoolExpr` guards and `VarUpdate` maps via `lift_core_expr` / `lift_core_bool_expr` / `lift_core_updates` while retaining `guard_expr` and `concir.updates` metadata for lossless `unipn-model/3` round-trips).
  - `to_universal_model` delegates to `ConcirNet::to_universal_model`; `from_universal_model` reconstructs `PnModule` with explicit `DegradationReport` entries.
- **Generic graphs, temporal checkers & `BeforeCompletion`** (`crates/concir-pn/src/explore.rs`, `verify.rs`):
  - `ExploredGraph` implements `StateGraph` (including sorted/deduplicated `truncated_states`) and `BidirStateGraph`.
  - `PnAtomEvaluator` implements `AtomEvaluator<CoreExpr>` and `ActionAtomEvaluator`.
  - `verify_pn_obligations_with` accepts pluggable `CtlChecker`, `LtlChecker`, and `PastLtlChecker` implementations; `BeforeCompletion` runs over `BuiltinPastLtlChecker` (soundly returning `Unknown` for `per_invocation`), and counterexample `LassoTrace`s decode into `WitnessStep`s with source `Location`s.
- **Observable execution, POR & structural reduction** (`crates/concir-pn/src/schema.rs`):
  - `ConcirTransitionSystem` implements `TransitionSystem` and `ObservableTransitionSystem<Event = ConcirStepEvent>` (`EvalFault` / `DomainOverflow`).
  - `explore_pn_with_por` composes `StructuralArcIndependence`, `DataVarIndependence` (with struct-root normalization), and `ConcirBuiltinIndependence` (`emitted`, `held`, `len`, `done`) over `PorExplorer`.
  - `reduce_concir_net` applies `NetReductionPipeline<ConcirNetSchema>` with `DuplicateSilentNetTransitionRule` and `concir_preserved_set`.
- **External & native codecs**: `export_external` / `import_external` dispatching to `unipn`'s lossless `unipn-json` (`unipn-model/3`) codec plus six zero-dependency external codecs (`pnml`, `tina`, `lola`, `romeo`, `tapaal`, `oris`) with `IdMap -> Location` witness provenance.
- **Layered operators** (`crates/concir-pn/src/operators.rs`): Farkas P-/T-semiflow invariants (`analyze_structural_invariants`), direct pure timed DBM state-class graphs on `ConcirTimedSchema` (`analyze_timed_state_classes`), joint dense-time + data/higher-order state-class graphs on `TimedHigherOrderSpace` (`analyze_timed_higher_order`), `PnBackend` execution (`run_pn_backend`), and domain-side terminal-place scoping (`concir_allowed_terminal_places` / `concir_deadlock_query` emitting `QuerySpec::DeadlockFreedomOutside` while keeping `unipn` domain-agnostic). Both timed analyzers preserve reachability, deadlocks, and linear-time safety / LTL-X only — never branching-time CTL.
- **CLI, SARIF 2.1.0 & Benchmarks**: `concir export-pn`, `concir analyze-pn`, SARIF 2.1.0 output (`--format sarif` with `codeFlows[].threadFlows[]`), and `concir bench` (25 correspondence cases across `req_to_net` and `code_to_net`).
