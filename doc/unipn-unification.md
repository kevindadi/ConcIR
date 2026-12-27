# UniPN Intermediate-Layer Integration

`third_party/UniPN` (`kevindadi/UniPN` v0.3.0) is vendored as a non-recursive git submodule serving as ConcIR's **pure intermediate-layer Petri-net library**.

All legacy tool-specific Petri-net frontends (`pt`, `cvn`, `hln`, `timed`, `tpn`, `labeled`) and `transfer/` have been retired in `kevindadi/UniPN#10`. ConcIR maps `unipn-ir/1` (`PnModule`) directly onto `unipn::UniversalModel` through [`concir-pn`](../crates/concir-pn/src/lib.rs).

For full architecture and developer documentation, see the two canonical docs inside the submodule:

- [UniPN Architecture (`third_party/UniPN/doc/architecture.md`)](../third_party/UniPN/doc/architecture.md)
- [UniPN Developer Guide (`third_party/UniPN/doc/developer.md`)](../third_party/UniPN/doc/developer.md)

## Integration Surface in ConcIR

- **Bidirectional bridge** (`crates/concir-pn/src/universal.rs`): `to_universal_model` / `from_universal_model` preserving `Broadcast` arcs, roles, `ActionLabel`, closed `time_window`, `DataStoreSpec` (`DataVal`), and explicit `DegradationReport` tracking.
- **External codecs**: `export_external` / `import_external` dispatching to `unipn`'s six zero-dependency codecs (`pnml`, `tina`, `lola`, `romeo`, `tapaal`, `oris`) with `IdMap -> Location` witness provenance.
- **Layered operators** (`crates/concir-pn/src/operators.rs`): Farkas P-/T-semiflow invariants (`analyze_structural_invariants`), dense-time DBM state-class graphs via `to_timed_skeleton()` (`analyze_timed_state_classes`), and `PnBackend` execution (`run_pn_backend`).
- **CLI & Benchmarks**: `concir export-pn`, `concir analyze-pn`, and `concir bench` (25 correspondence cases across `req_to_net` and `code_to_net`).
