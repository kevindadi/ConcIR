# UniPN Intermediate-Layer Integration

`third_party/UniPN` (`kevindadi/UniPN` v0.5.0, commit `8280c5d`) is vendored as a non-recursive git submodule serving as ConcIR's **unified higher-order and symbolic intermediate-layer Petri-net library**.

All legacy tool-specific Petri-net frontends (`pt`, `cvn`, `hln`, `timed`, `tpn`, `labeled`) and `transfer/` have been retired in `kevindadi/UniPN#10`. `UniPN` v0.5.0 replaces domain-specific node kinds and roles with a fully generic `NetSchema` and mathematical capability traits (`PlaceCapacity`, `TransitionPriority`, `TransitionTiming`, `GuardPredicate`, `StateUpdater`, `VariableAccess`), adds generic token algebra (`Marking<T>`, `TokenBag<V>`, `TokenInit`), symbolic terms and parametric instantiation (`Expr::Param`, `ParamInterval`, `ParamSpec`, `instantiate()`), action-generic `TransitionSystem` / `ReachabilityGraph<S, A>`, backend-neutral `QuerySpec::DeadlockFreedomOutside`, lossless `unipn-model/3` JSON (`JsonCodec` behind optional feature `json`), native DPN / numeric-token CPN execution (`HigherOrderNetView`, `BuiltinHigherOrderBackend`), and joint dense-time + higher-order state-class reachability (`TimedStateClass<S, K>`, `TimedHigherOrderSpace`, `explore_timed_higher_order`), hardened by `proptest` differential suites and standalone `cargo-fuzz` targets (`fuzz_schema_generics`, `fuzz_universal_engines`, `roundtrip_json`).

For full architecture and developer documentation, see the two canonical docs inside the submodule:

- [UniPN Architecture (`third_party/UniPN/doc/architecture.md`)](../third_party/UniPN/doc/architecture.md)
- [UniPN Developer Guide (`third_party/UniPN/doc/developer.md`)](../third_party/UniPN/doc/developer.md)

## Integration Surface in ConcIR

- **Domain-owned schemas, capability traits & lifting** (`crates/concir-pn/src/schema.rs`, `universal.rs`):
  - `ConcirNetSchema` (declared via `define_net_schema!`) keeps all ConcIR place roles, `ActionLabel`s, `Location`s, `CoreExpr` guards, and `PnUpdate`s strictly inside `concir-pn`.
  - `ConcirGuard` implements `GuardPredicate<ConcirGuardCtx<'_>>` and `ConcirUpdate` implements `StateUpdater<ConcirUpdateCtx<'_>>` (`ConcirUpdateError::{EvalFault, DomainOverflow}`); malformed `zero_weight_arc` and `invalid_time_window` inputs fail closed on `envelope.soundness_boundary`.
  - `ConcirTimedSchema` projects ConcIR nets directly onto pure dense-time DBM execution without going through `UniversalModel`.
  - `LiftToUniversal<ConcirNetSchema>` (`ConcirLifter`) lifts `ConcirNet` into `UniversalModel` (including structured `BoolExpr` guards and `VarUpdate` maps via `lift_core_expr` / `lift_core_bool_expr` / `lift_core_updates` while retaining `guard_expr` and `concir.updates` metadata for lossless `unipn-model/3` round-trips).
  - `to_universal_model` delegates to `ConcirNet::to_universal_model`; `from_universal_model` reconstructs `PnModule` with explicit `DegradationReport` entries.
- **Unified explorer, generic graphs, temporal checkers & `BeforeCompletion`** (`crates/concir-pn/src/explore.rs`, `verify.rs`):
  - `explore_pn` executes directly through `ConcirNet` and `ConcirTransitionSystem` (eliminating duplicate firing logic).
  - `ExploredGraph` implements `StateGraph` (including sorted/deduplicated `truncated_states`) and `BidirStateGraph`.
  - `PnAtomEvaluator` implements `AtomEvaluator<CoreExpr>` and `ActionAtomEvaluator`.
  - `verify_pn_obligations_with` accepts pluggable `CtlChecker`, `LtlChecker`, and `PastLtlChecker` implementations; `BeforeCompletion` runs over `BuiltinPastLtlChecker` (soundly returning `Unknown` for `per_invocation`), and counterexample `LassoTrace`s decode into `WitnessStep`s with source `Location`s.
- **Observable execution, POR & structural reduction** (`crates/concir-pn/src/schema.rs`):
  - `ConcirTransitionSystem` implements `TransitionSystem` and `ObservableTransitionSystem<Event = ConcirStepEvent>` (`EvalFault` / `DomainOverflow`).
  - `concir_por_visible_for_blocks` computes obligation-preserving visible transition sets for Ample-Set POR (falling back to full exploration for CTL, LTL `X`, or opaque builtins).
  - `explore_pn_with_por` composes `StructuralArcIndependence`, `DataVarIndependence` (with struct-root normalization), and `ConcirBuiltinIndependence` (`emitted`, `held`, `len`, `done`) over `PorExplorer`.
  - `reduce_concir_net` applies `NetReductionPipeline<ConcirNetSchema>` with `DuplicateSilentNetTransitionRule` and `concir_preserved_set`.
- **External & native codecs**: `export_external` / `import_external` dispatching to `unipn`'s lossless `unipn-json` (`unipn-model/3`) codec plus six zero-dependency external codecs (`pnml`, `tina`, `lola`, `romeo`, `tapaal`, `oris`) with `IdMap -> Location` witness provenance.
- **Layered operators** (`crates/concir-pn/src/operators.rs`): direct schema-generic Farkas P-/T-semiflow invariants on `Net<ConcirNetSchema>` (`analyze_structural_invariants`), direct pure timed DBM state-class graphs on `ConcirTimedSchema` (`analyze_timed_state_classes`), joint dense-time + data/higher-order state-class graphs on `TimedHigherOrderSpace` (`analyze_timed_higher_order`), `concir_higher_order_backend` (`BuiltinHigherOrderBackend` with `DomainOverflowPolicy::Unknown`), `PnBackend` execution (`run_pn_backend`, failing closed before calling `Data`-capable backends on unlifted `CoreExpr` guards/updates via `check_unlifted_data_semantics`), and domain-side terminal-place scoping (`concir_allowed_terminal_places` / `concir_deadlock_query` emitting `QuerySpec::DeadlockFreedomOutside` while keeping `unipn` domain-agnostic). Both timed analyzers preserve reachability, deadlocks, and linear-time safety / LTL-X only — never branching-time CTL.
- **CLI, SARIF 2.1.0 & Benchmarks**: `concir export-pn`, `concir analyze-pn --mode invariants|timed|timed-higher-order|backend|por|reduce|all --backend auto|lpn|higher-order`, `--por` on `concir verify-req` / `concir verify-design`, SARIF 2.1.0 output (`--format sarif` with `codeFlows[].threadFlows[]`), and `concir bench` (25 correspondence cases across `req_to_net` and `code_to_net`).
