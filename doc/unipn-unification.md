# Petri 网大一统分类体系与高兼容性 UniPN 设计

本文面向 `third_party/UniPN`（当前已作为 Git Submodule 接入本仓库）提出一套**更大兼容性、可证明降级、且无需复现 Romeo / ORIS / TAPAAL / LoLA / Tina / CPN Tools 求解器**的统一 Petri 网分类体系与演进方案。

核心直觉非常准确：
1. **Labeled Extended P/T Net（LPN）** 是所有离散无时间 Petri 网的公共骨架，天然兼容普通 P/T 网；
2. **时间网（TPN / PTPN / TAPAAL / Stopwatch）** 可以正交挂载在任意 LPN 节点/弧之上；
3. **随机网（GSPN / STPN / ORIS）** 在结构上本质就是**“在时间支撑区间上附加概率密度与竞争/记忆策略的时间网”**；
4. **着色/数据网（CPN / HLPNG / CVN / HLN）** 在正交维度上为托肯和全局存储附加类型、守卫与表达式；
5. 因此，不需要维护 6 套彼此割裂的网结构，而是收束为 **1 个结构核 + 3 大超类 + 1 个顶层乘积格**。

---

## 1. 大一统分类体系（3 大超类 + 1 顶层乘积格）

```mermaid
flowchart TD
    L0["Layer 0: Net&lt;PK, TK, AK&gt;<br/>Place / Transition / 6 种弧 (In, Out, Read, Inhibitor, Reset, Broadcast)<br/>Marking / IncidenceMatrix / P-T Semiflows"]

    LPN["超类 1: LPN (Labeled Extended P/T Net)<br/>Label = () 即普通 P/T 网<br/>容量 / 饱和 / 抑制 / 读 / 重置 / 广播弧<br/>兼容: PtNet, LabeledNet, LoLA, Tina, ISO PNML ptnet"]

    GTSPN["超类 2: GTSPN (Generalized Timed &amp; Stochastic Net)<br/>LPN + TimingSpec (支撑区间 / 优先级 / Stopwatch / 弧年龄区间)<br/>+ 可选 Stochastic Distribution &amp; ClockPolicy<br/>兼容: TpnNet, TimedNet(PTPN), Romeo, TAPAAL, ORIS STPN, GreatSPN GSPN"]

    HLPN["超类 3: CPN / HLPN (Colored &amp; High-Level Data Net)<br/>LPN + Typed Tokens / Data Store / Guard / Update Expressions<br/>兼容: CvnNet, HlnNet, ConcIR conc, CPN Tools, ISO PNML HLPNG, Data PN"]

    UNIV["顶层乘积格: UniversalNet = LPN ⊕ Timing/Stochastic ⊕ Color/Data<br/>对齐 Timed CPN / ORIS Colored &amp; Guarded STPN / unipn-ir/1"]

    L0 --> LPN
    LPN --> GTSPN
    LPN --> HLPN
    GTSPN --> UNIV
    HLPN --> UNIV
```

### 1.1 Layer 0：统一结构核（已存在于 [third_party/UniPN/src/net/mod.rs](file:///E:/local-repos/ConcIR/third_party/UniPN/src/net/mod.rs)）

固定不变的图结构与代数接口：
- `Place<PK>`、`Transition<TK>`、`Arc<AK>`；
- 统一 6 种弧语义：`Input`、`Output`、`Read`（测试不消耗）、`Inhibitor`（零/阈值抑制）、`Reset`（清空）、`Broadcast { to }`（原子搬移 `0..=N` 托肯，精准覆盖 `notify_all` 与 flush 弧）；
- 与结构解耦的 `Marking`、`State<E>`、`IncidenceMatrix` 与 P/T-semiflows（Farkas 结构不变量）。

### 1.2 超类 1：Labeled Extended P/T Net（`LPN`）

`LPN` 在结构核上只增加可配置标签 `(PL, TL)`、容量 `capacity: Option<usize>` 与饱和策略 `saturate: bool`：
- 当 `PL = ()`、`TL = ()` 时退化为严格意义上的普通 P/T 网；
- 当 `PL = PlaceClass<()>`、`TL = TransitionType` 时即为现有的 `PtNet`（ConcBugDect MIR→PN）；
- 兼容生态：**LoLA (`.lola`)、Tina (`.net`)、ISO/IEC 15909 PNML `ptnet`**，以及现有 `UniPN::pt` 与 `UniPN::labeled`。

### 1.3 超类 2：Generalized Timed & Stochastic Net（`GTSPN`）

为什么随机网本质上是“换壳时间网”？因为任意一个变迁的随机触发分布 $D$ 都唯一对应一个**非负实数支撑区间（Support Interval）**：

| 分布变体 `Distribution` | 典型工具 | 规范支撑区间 `support(D) -> Interval` | 概率/竞争语义 |
| :--- | :--- | :--- | :--- |
| `Immediate { weight, priority }` | GSPN / ORIS | $[0, 0]$ | 瞬时零耗时，高优先级先发，同优先级按权重随机竞争 |
| `Deterministic(d)` | DTPN / STPN / Romeo | $[d, d]$ | 精确延迟 $d$ 触发 |
| `Exponential { rate }` | SPN / GSPN / ORIS | $(0, +\infty)$ | 无记忆指数速率 $\lambda$（等价于连续时间马尔可夫链竞争） |
| `Uniform { lo, hi }` | STPN / ORIS | $[lo, hi]$ | 区间均匀密度 |
| `Erlang { k, rate }` | STPN / ORIS | $(0, +\infty)$ | $k$ 阶相型分布 |
| `ExpPolynomial { support, expr }` | ORIS (SIRIO) | `support` | 分段指数多项式（支持任意 STPN 瞬态/稳态分析） |
| `General { support, kind }` | 通用随机网 | `support` | 保留外部工具原始分布参数，不丢失序列化信息 |

在此基础上正交叠加三个经典时间/抢占属性，即可一网通吃主流时间与随机工具：
- **变迁级时间窗**（`Interval { lower, lower_open, upper }`）→ 覆盖 Merlin–Farber `TpnNet` / Tina；
- **弧级时间区间**（`ArcTiming { age_interval }`）→ 覆盖 **TAPAAL** Timed-Arc Petri Net；
- **优先级 / 核绑定 / 停表与记忆策略**（`priority`、`core`、`suspendable`、`ClockPolicy::{AgeMemory, EnablingMemory, Resampling}`）→ 统一覆盖 **Romeo Stopwatch TPN**、**PTPN (`UniPN::timed`)** 与 **ORIS STPN** 记忆语义。

### 1.4 超类 3：Colored / High-Level Data Net（`CPN` / `HLPN`）

在 `LPN` 上叠加两个正交维度即可兼容所有主流高级网：
- **托肯颜色（Color）**：支持无色计数托肯、`ThreadId` / 调用栈帧（`HlnNet`）以及强类型结构化值（`CPN Tools` / `HLPNG`）；
- **全局数据存储与守卫/更新（Data）**：`VarStore` + 三值守卫表达式（`CoreExpr` / `BoolExpr`）+ 更新动作，统一覆盖 **`UniPN::cvn`、`UniPN::hln`、Data Petri Nets** 以及 ConcIR 的 `conc` 方言。

### 1.5 顶层乘积格：`UniversalNet`

```text
UniversalNet = LPN ⊕ Option<TimingSpec> ⊕ Option<ColorDataSpec>
```

通过能力标记 `UnipnProfile`（位标志组合：`PT | LABELED | COLOR | DATA | TIME | ARC_TIME | STOCHASTIC`），模型只激活自己真正用到的维度：
- 未启用 `Time`/`Stochastic` 时不引入任何时钟开销；
- 对接 `ConcIR` 的 `unipn-ir/1`（见 [model.rs](file:///E:/local-repos/ConcIR/crates/concir-pn/src/model.rs)）时实现零阻抗映射。

---

## 2. 遗忘函子（Forgetful Functors）与三值健全性矩阵

既然 `GTSPN` 与 `HLPN` 是 `LPN` 的正交扩张，那么**任意跨工具转换都可以建模为单调、可审计的遗忘函子**，并强制写入 `DegradationReport`：

```text
UniversalNet
   ├──[forget density, keep support(D)]──▶ TimedNet (TPN + ArcTime + Policy)
   │                                           └──[forget time & priority]──▶ LPN
   ├──[finite bounded unfolding]─────────▶ LPN (Exact, 若变量/颜色域有限)
   └──[strip colors / guards / updates]──▶ LPN (OverApprox)
```

| 转换步骤 | 近似关系 (`ApproximationKind`) | Safety（无死锁/互斥） | Liveness（可达/活性） | Refinement（精化） | Timed / 概率 SLA |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `UniversalNet` 精确导出到支持同 Profile 的工具 | `Exact` | 健全 | 健全 | 健全 | 健全 |
| `CPN/Data → LPN`（有限域精确展开） | `Exact` | 健全 | 健全 | 健全 | N/A |
| `STPN → TPN`（丢弃概率密度，保留 `support(D)`） | `OverApprox` | **健全**（无违背可保真） | 不可用于证 PASS (`Unknown`) | 不可用于证 PASS (`Unknown`) | 不可用于证 PASS (`Unknown`) |
| `TPN → LPN`（丢弃时间窗/优先级/Stopwatch） | `OverApprox` | **健全** | 不可用于证 PASS (`Unknown`) | 不可用于证 PASS (`Unknown`) | 不可用于证 PASS (`Unknown`) |
| `CPN/Data → LPN`（剥离守卫/变量更新） | `OverApprox` | **健全** | 不可用于证 PASS (`Unknown`) | 不可用于证 PASS (`Unknown`) | N/A |

上述矩阵与本仓库 [verdict.rs](file:///E:/local-repos/ConcIR/crates/concir-core/src/verdict.rs) 中的 `Verdict::sound_pass` 完全对齐：任何 `OverApprox` 降级都**永不把 `Liveness` / `Refinement` / `Timed` / `SLA` 误报为 `PASS`**。

---

## 3. 面向更高兼容性 `UniPN` 的 Rust 类型与演进草案

### 3.1 统一载荷草案（不破坏 `Net<PK, TK, AK>` 核心）

```rust
/// 统一记忆 / 停表策略（覆盖 ORIS STPN 与 Romeo Stopwatch）
pub enum ClockPolicy {
    EnablingMemory, // 失能即清零
    AgeMemory,      // 失能冻结年龄（等价于 Stopwatch 停表）
    Resampling,     // 每次状态变化重采样
}

/// 随机分布载荷（每种分布均实现 support() -> Interval）
pub enum Distribution {
    Immediate { weight: f64, priority: i32 },
    Deterministic { delay: f64 },
    Exponential { rate: f64 },
    Uniform { lo: f64, hi: f64 },
    Erlang { stages: u32, rate: f64 },
    ExpPolynomial { support: Interval, formula: String },
    General { support: Interval, kind: String, params_json: String },
}

/// 统一时间与随机属性（挂载在变迁上）
pub struct TimingSpec {
    pub interval: Interval,                 // 若含 distribution，默认由 distribution.support() 派生
    pub priority: i32,
    pub core: Option<i32>,                  // PTPN 核绑定
    pub policy: ClockPolicy,                // AgeMemory 即 Stopwatch
    pub urgent: bool,                       // TAPAAL 紧急变迁
    pub distribution: Option<Distribution>, // 随机网仅多此可选字段
}

/// 弧级时间属性（挂载在 Arc 上，用于 TAPAAL Timed-Arc）
pub struct ArcTiming {
    pub age_interval: Option<Interval>,
}

/// 统一颜色与数据载荷（挂载在变迁 / 弧上）
pub struct ColorDataSpec {
    pub guard: Option<String>,              // 规范表达式文本或 CoreExpr
    pub updates: Vec<(String, String)>,
    pub arc_expr: Option<String>,           // CPN 弧表达式
}
```

### 3.2 与现有 `UniPN` 6 个分散前端的兼容收束路径

`third_party/UniPN` 现有的 6 个前端完全可以保留为**零破坏的类型别名 / 薄包装**：
- `pt::PtNet`、`labeled::LabeledNet` → 归入超类 1（`LPN`）
- `tpn::TpnNet`、`timed::TimedNet` → 归入超类 2（`GTSPN`）
- `cvn::CvnNet`、`hln::HlnNet` → 归入超类 3（`CPN / HLPN`）

后续可在 `UniPN` 中增量新增一个 `universal` 模块（组合 `Net<UniversalPlace, UniversalTransition, UniversalArc>`），并提供：
- `From<PtNet>` / `From<LabeledNet>` / `From<TpnNet>` / `From<TimedNet>` / `From<CvnNet>` / `From<HlnNet>`（无损提升）；
- `forget_stochastic() -> (TpnNet, DegradationReport)`、`forget_timing() -> (LpnNet, DegradationReport)`、`forget_data() -> (LpnNet, DegradationReport)`（显式可审计降级）。

### 3.3 外部生态互操作接口（不复现求解器）

```rust
/// 格式编解码器：只做模型读写 + 降级报告 + ID 溯源映射表
pub trait ExternalCodec {
    fn format_id(&self) -> &'static str; // "pnml" | "lola" | "tina" | "romeo" | "oris" | "tapaal" | "cpn"
    fn import(&self, input: &str) -> Result<(UniversalNet, DegradationReport), CodecError>;
    fn export(&self, net: &UniversalNet) -> Result<(String, IdMap, DegradationReport), CodecError>;
}

/// 外部求解器驱动：像调用 Z3/cvc5 一样调度 Romeo / ORIS / Tina / LoLA
pub trait PnBackend {
    fn backend_id(&self) -> &'static str;
    fn supported_profiles(&self) -> UnipnProfile;
    fn verify(&self, net: &UniversalNet, query: &QuerySpec) -> BackendResult;
}
```

推荐推进优先级：
1. **阶段 A**：在 `UniPN` 落地 `TimingSpec` + `Distribution` + `forget_*` 降级函子，保持现有 6 个前端别名 100% 兼容；
2. **阶段 B**：实现 **PNML（含读弧/抑制弧）+ Tina `.net` + LoLA `.lola`** 双向 Codec 与子进程驱动，即刻获得超大 P/T 状态空间求解能力；
3. **阶段 C**：实现 **Romeo `.xml`**（复用 TCTL / Stopwatch / 参数时间网）与 **TAPAAL `.tapn`** Codec；
4. **阶段 D**：实现 **ORIS (SIRIO)** 适配层，支持带分布 STPN 导入导出及概率 SLA 校验，并通过 `IdMap -> FusedLoc` 将反例回流给 `concir-repair` 与 LLM 修复闭环。
