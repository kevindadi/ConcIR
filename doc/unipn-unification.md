# Grand Petri-Net Unification Taxonomy and High-Compatibility UniPN Design

This document proposes a **high-compatibility, soundly degradable** Petri-net taxonomy and
evolution plan for `third_party/UniPN` (vendored as a git submodule in this repository) that
interoperates with **Romeo, ORIS, TAPAAL, LoLA, Tina, CPN Tools, and ISO/IEC 15909 PNML**
without reimplementing any third-party solver.

Core observation:
1. **Labeled Extended P/T Net (`LPN`)** is the shared discrete untimed skeleton and strictly
   subsumes ordinary P/T nets (`Label = ()`).
2. **Timed nets (TPN / PTPN / TAPAAL / Stopwatch)** attach orthogonally onto any LPN node or arc.
3. **Stochastic nets (GSPN / STPN / ORIS)** are structurally **timed nets whose firing support
   intervals carry probability densities and memory/race policies**.
4. **Colored / High-Level Data nets (CPN / HLPNG / CVN / HLN)** attach typed tokens, shared
   variable stores, guards, and update expressions orthogonally.
5. Therefore, instead of maintaining six disconnected net structures, the ecosystem collapses
   into **1 structural core + 3 superclasses + 1 top product lattice**.

---

## 1. Grand Unification Taxonomy (3 Superclasses + 1 Product Lattice)

```mermaid
flowchart TD
    L0["Layer 0: Net<PK, TK, AK><br/>Place / Transition / 6 Arcs (In, Out, Read, Inhibitor, Reset, Broadcast)<br/>Marking / IncidenceMatrix / P-T Semiflows"]

    LPN["Superclass 1: LPN (Labeled Extended P/T Net)<br/>Label = () yields ordinary P/T net<br/>Capacity / saturation / read / inhibitor / reset / broadcast arcs<br/>Compat: PtNet, LabeledNet, LoLA, Tina, ISO PNML ptnet"]

    GTSPN["Superclass 2: GTSPN (Generalized Timed & Stochastic Net)<br/>LPN + TimingSpec (support interval / priority / stopwatch / arc age interval)<br/>+ optional stochastic Distribution & ClockPolicy<br/>Compat: TpnNet, TimedNet(PTPN), Romeo, TAPAAL, ORIS STPN, GreatSPN GSPN"]

    HLPN["Superclass 3: CPN / HLPN (Colored & High-Level Data Net)<br/>LPN + Typed Tokens / Data Store / Guard / Update Expressions<br/>Compat: CvnNet, HlnNet, ConcIR conc, CPN Tools, ISO PNML HLPNG, Data PN"]

    UNIV["Top Product Lattice: UniversalNet = LPN + Timing/Stochastic + Color/Data<br/>Aligns Timed CPN / ORIS Colored & Guarded STPN / unipn-ir/1"]

    L0 --> LPN
    LPN --> GTSPN
    LPN --> HLPN
    GTSPN --> UNIV
    HLPN --> UNIV
```

### 1.1 Layer 0: Shared Structural Core ([third_party/UniPN/src/net/mod.rs](file:///E:/local-repos/ConcIR/third_party/UniPN/src/net/mod.rs))

Fixed graph representation and algebraic interface:
- `Place<PK>`, `Transition<TK>`, `Arc<AK>`;
- Six unified arc semantics: `Input`, `Output`, `Read` (non-consuming test), `Inhibitor`
  (zero/threshold blocking), `Reset` (empty place), and `Broadcast { to }` (atomically move
  `0..=N` tokens, modeling `notify_all` and flush arcs);
- Decoupled `Marking`, `State<E>`, `IncidenceMatrix`, and Farkas P/T-semiflows.

### 1.2 Superclass 1: Labeled Extended P/T Net (`LPN`)

Adds configurable node labels `(PL, TL)`, optional `capacity: Option<usize>`, and `saturate: bool`:
- `PL = ()`, `TL = ()` degenerates strictly to an ordinary P/T net;
- `PL = PlaceClass<()>`, `TL = TransitionType` recovers `PtNet` (ConcBugDect MIR-to-PN);
- Compatible ecosystem: **LoLA (`.lola`), Tina (`.net`), ISO/IEC 15909 PNML `ptnet`**, plus
  existing `UniPN::pt` and `UniPN::labeled`.

### 1.3 Superclass 2: Generalized Timed & Stochastic Net (`GTSPN`)

Every stochastic firing distribution $D$ uniquely induces a **non-negative real support
interval `support(D) -> Interval`**:

| `Distribution` Variant | Typical Tool | Canonical `support(D) -> Interval` | Race / Probability Semantics |
| :--- | :--- | :--- | :--- |
| `Immediate { weight, priority }` | GSPN / ORIS | `[0, 0]` | Zero delay; highest priority fires first, ties broken by weight |
| `Deterministic { delay }` | DTPN / STPN / Romeo | `[delay, delay]` | Exact deterministic firing time `delay` |
| `Exponential { rate }` | SPN / GSPN / ORIS | `(0, +inf)` | Memoryless exponential race with rate `rate` (CTMC semantics) |
| `Uniform { lo, hi }` | STPN / ORIS | `[lo, hi]` | Uniform density over `[lo, hi]` |
| `Erlang { stages, rate }` | STPN / ORIS | `(0, +inf)` | `stages`-phase Erlang distribution |
| `ExpPolynomial { support, formula }` | ORIS (SIRIO) | `support` | Piecewise exponential-polynomial density (transient/steady-state STPN) |
| `General { support, kind, params_json }` | Generic stochastic | `support` | Preserves arbitrary external distribution parameters losslessly |

Orthogonally attaching three classical timing/preemption attributes covers mainstream timed and
stochastic tools under one model:
- **Transition firing interval** (`Interval { lower, lower_open, upper }`): Merlin-Farber `TpnNet` / Tina.
- **Arc age interval** (`ArcTiming { age_interval }`): **TAPAAL** Timed-Arc Petri Nets.
- **Priority / core binding / stopwatch & memory policy** (`priority`, `core`, `suspendable`,
  `ClockPolicy::{EnablingMemory, AgeMemory, Resampling}`): unifies **Romeo Stopwatch TPN**,
  **PTPN (`UniPN::timed`)**, and **ORIS STPN** memory semantics.

### 1.4 Superclass 3: Colored / High-Level Data Net (`CPN` / `HLPN`)

Adds two orthogonal axes on top of `LPN`:
- **Token colors**: colorless counters, `ThreadId` + call-stack frames (`HlnNet`), or typed
  structured values (`CPN Tools` / `HLPNG`).
- **Global store, guards, and updates**: `VarStore`, three-valued guard expressions (`CoreExpr` /
  `BoolExpr`), and simultaneous updates, covering **`UniPN::cvn`, `UniPN::hln`, Data Petri Nets**,
  and ConcIR's `conc` dialect.

### 1.5 Top Product Lattice: `UniversalNet`

```text
UniversalNet = LPN + Option<TimingSpec> + Option<ColorDataSpec>
```

A bitflag `UnipnProfile` (`PT | LABELED | COLOR | DATA | TIME | ARC_TIME | STOCHASTIC`) activates
only the dimensions a model actually uses:
- Models without `TIME`/`STOCHASTIC` pay zero clock overhead;
- Maps cleanly to ConcIR's `unipn-ir/1` ([model.rs](file:///E:/local-repos/ConcIR/crates/concir-pn/src/model.rs)).

---

## 2. Forgetful Functors and Three-Valued Soundness Matrix

Cross-tool conversions are modeled as explicit, auditable **forgetful functors** that record every
lossy step in `DegradationReport`:

```text
UniversalNet
   |--[forget density, keep support(D)]--> TimedNet (TPN + ArcTime + Policy)
   |                                           |--[forget time & priority]--> LPN
   |--[finite bounded unfolding]---------> LPN (Exact when color/data domains are finite)
   |--[strip colors / guards / updates]--> LPN (OverApprox)
```

| Conversion | `ApproximationKind` | Safety (deadlock/mutex) | Liveness | Refinement | Timed / Stochastic SLA |
| :--- | :--- | :--- | :--- | :--- | :--- |
| Exact export to matching profile | `Exact` | Sound | Sound | Sound | Sound |
| `CPN/Data -> LPN` (finite unfolding) | `Exact` | Sound | Sound | Sound | N/A |
| `STPN -> TPN` (drop density, keep `support(D)`) | `OverApprox` | **Sound** | `Unknown` | `Unknown` | `Unknown` |
| `TPN -> LPN` (drop intervals/priority/stopwatch) | `OverApprox` | **Sound** | `Unknown` | `Unknown` | `Unknown` |
| `CPN/Data -> LPN` (strip guards/updates) | `OverApprox` | **Sound** | `Unknown` | `Unknown` | N/A |

This aligns directly with [verdict.rs](file:///E:/local-repos/ConcIR/crates/concir-core/src/verdict.rs):
`Verdict::sound_pass` never downgrades `Unknown` to `Pass` when an `OverApprox` degradation is
unsound for the target property polarity.

---

## 3. Rust Type Sketch and Evolution Path for `UniPN`

### 3.1 Additive Payload Types (Leaving `Net<PK, TK, AK>` Unchanged)

```rust
/// Unified clock memory / stopwatch policy (covers ORIS STPN and Romeo stopwatches).
pub enum ClockPolicy {
    EnablingMemory, // reset clock when disabled
    AgeMemory,      // freeze clock when disabled (equivalent to stopwatch)
    Resampling,     // resample firing delay on every state change
}

/// Stochastic firing distribution; every variant maps to `support() -> Interval`.
pub enum Distribution {
    Immediate { weight: f64, priority: i32 },
    Deterministic { delay: f64 },
    Exponential { rate: f64 },
    Uniform { lo: f64, hi: f64 },
    Erlang { stages: u32, rate: f64 },
    ExpPolynomial { support: Interval, formula: String },
    General { support: Interval, kind: String, params_json: String },
}

/// Transition-level timing and optional stochastic annotation.
pub struct TimingSpec {
    pub interval: Interval,                 // defaults to distribution.support() when present
    pub priority: i32,
    pub core: Option<i32>,                  // PTPN core binding
    pub policy: ClockPolicy,                // AgeMemory acts as stopwatch
    pub urgent: bool,                       // TAPAAL urgent transition
    pub distribution: Option<Distribution>, // stochastic nets simply populate this field
}

/// Arc-level age interval (TAPAAL Timed-Arc Petri Nets).
pub struct ArcTiming {
    pub age_interval: Option<Interval>,
}

/// Transition / arc color and data annotation.
pub struct ColorDataSpec {
    pub guard: Option<String>,
    pub updates: Vec<(String, String)>,
    pub arc_expr: Option<String>,
}
```

### 3.2 Zero-Breakage Consolidation of Existing `UniPN` Frontends

The 6 existing frontends in `third_party/UniPN` remain intact as zero-breakage aliases/wrappers:
- `pt::PtNet`, `labeled::LabeledNet` -> Superclass 1 (`LPN`)
- `tpn::TpnNet`, `timed::TimedNet` -> Superclass 2 (`GTSPN`)
- `cvn::CvnNet`, `hln::HlnNet` -> Superclass 3 (`CPN / HLPN`)

Incremental PRs on `UniPN` can introduce a `universal` module (`Net<UniversalPlace,
UniversalTransition, UniversalArc>`) with lossless `From<...>` lifts from all 6 frontends plus
explicit `forget_stochastic() -> (TpnNet, DegradationReport)`,
`forget_timing() -> (LpnNet, DegradationReport)`, and
`forget_data() -> (LpnNet, DegradationReport)`.

### 3.3 External Tool Interoperability Interfaces (Without Reimplementing Solvers)

```rust
/// Format codec: read/write external model formats + degradation report + ID provenance map.
pub trait ExternalCodec {
    fn format_id(&self) -> &'static str; // "pnml" | "lola" | "tina" | "romeo" | "oris" | "tapaal" | "cpn"
    fn import(&self, input: &str) -> Result<(UniversalNet, DegradationReport), CodecError>;
    fn export(&self, net: &UniversalNet) -> Result<(String, IdMap, DegradationReport), CodecError>;
}

/// External solver driver: invoke Romeo / ORIS / Tina / LoLA like Z3 or cvc5.
pub trait PnBackend {
    fn backend_id(&self) -> &'static str;
    fn supported_profiles(&self) -> UnipnProfile;
    fn verify(&self, net: &UniversalNet, query: &QuerySpec) -> BackendResult;
}
```

Recommended PR rollout order on `UniPN`:
1. **PR 1 (`LPN` / `universal` core)**: `UnipnProfile`, `UniversalNet`, lossless `From<PtNet | LabeledNet>` lifts, and explicit `forget_*` degradation helpers.
2. **PR 2 (`GTSPN` timed + stochastic)**: `ClockPolicy`, `Distribution` with `support() -> Interval`, `TimingSpec`, `ArcTiming`, and lossless `From<TpnNet | TimedNet>` lifts.
3. **PR 3 (`CPN / HLPN` color + data)**: `ColorDataSpec` and lossless `From<CvnNet | HlnNet>` lifts into `UniversalNet`.
4. **PR 4 (Codecs & backend traits)**: `ExternalCodec` / `PnBackend` traits plus PNML (with read/inhibitor arcs), Tina `.net`, LoLA `.lola`, Romeo `.xml`, TAPAAL `.tapn`, and ORIS adapter drivers returning `IdMap -> FusedLoc` counterexamples for `concir-repair`.
