# ConcIR v2 完全重构计划（MLIR 风格多级并发与 Petri 网基础设施）

> [!IMPORTANT]
> 本计划为 **Clean-Slate（零历史包袱）** 架构设计，面向 [`kevindadi/ConcPlanVerify`](https://github.com/kevindadi/ConcPlanVerify) 的双轨形式化工作流（**Track B Plan-First 需求→设计→代码** 与 **Track A Code-First 代码→验证→修复**），并以 **多 Petri 网模型互通**、**人/LLM 极简语法**、**LLM 协同修复与需求严格保持**、以及 **端到端可追溯与健全性保证** 为第一设计目标。

---

## 1. 第一性原理与设计目标

要同时服务**需求分析、系统设计、多 Petri 网模型互通、Safe Rust 代码生成、MIR/SMT 代码验证、以及与 LLM 协同的闭环修复**，全新架构必须坚持六条不可妥协的原则：

1. **三层解耦，绝不混用职责**：表面语言（人/LLM 编写）≠ 核心行为 IR（分析/修复/SMT/代码生成）≠ Petri 网交换层（跨模型验证与精化）。
2. **Rust-Native MLIR（借魂不借壳）**：吸收 MLIR 的 **多级方言（Dialects）、渐进降级（Progressive Lowering）、Region/Block 嵌套、OpInterface Trait 复用、PassManager、Fused Location 可追溯性**，但采用 Rust 原生强类型 Arena + ADT + Trait 实现，**不照搬 C++ MLIR 的弱类型字符串 Op 与 TableGen 复杂度**。
3. **非法状态不可表示（Correct-by-Construction）**：所有权式锁资源、词法 RAII 锁作用域、类型驱动抽象、统一 `@hole`——在语法层直接消灭传统 IR 中 60%+ 的校验错误。
4. **单一真源（Single Source of Truth）**：全链路只有**一套表达式语言（`CoreExpr`）**、**一套类型系统**、**一套规约语言（`spec`）**、**一套 Petri 网交换标准（`pn` 方言族）**和**一套精化检查引擎**。
5. **修复一等化与需求严格保持（Repair-Native & Requirement-Preserving）**：修复不是外挂补丁，而是与验证平级的 IR 子系统；任何面向 LLM 或自动搜索的修复都必须经过**精确因果归因 + 结构化修复意见（`RepairAdvice`）+ 不可绕过的需求保持门禁（`CheckRequirementPreservation`）**，杜绝“删需求、弱化性质、空真通过、修 A 破 B 震荡”。
6. **三值健全性与退化显式化**：任何跨方言/跨 Petri 网 Profile 的有损降级都必须携带显式 `DegradationReport`（`Exact` / `OverApprox` / `UnderApprox` / `Incomplete`），绝不允许静默将 `UNKNOWN` 降级为 `PASS`。

---

## 2. 总体架构：MLIR 风格多级方言体系

### 2.1 全景架构图

```mermaid
flowchart TB
    subgraph SURF["表面层: ConcDSL (.cir 文本语法 + 1:1 无损 AST JSON)"]
        DSL_REQ["spec 块 (需求角色 / 里程碑 / 抽象状态)"]
        DSL_DES["design 块 (所有权同步原语 / 结构化并发 / @hole / refines)"]
        DSL_VER["verify 块 (时序协议性质 + 领域 SMT 不变量)"]
    end

    subgraph CORE["MLIR 风格统一 IR 基座 (concir-core: Arena + Region + FusedLoc + OpInterfaces + PassManager)"]
        D_REQ["req 方言 (角色状态机 / 里程碑 / 抽象迁移)"]
        D_CONC["conc 方言 (所有权锁 / RAII Region / 通道 / 条件变量 / @hole)"]
        D_SCF["scf + cf 方言 (结构化控制流 / 规范 CFG)"]
        D_CS["cs 方言 (临界区 SSA / InitState / 5类退出路径)"]
        D_SPEC["spec 方言 (CTL / LTL / Pattern / Refinement / SMT Invariant)"]
        D_PN["pn 方言族 (统一 Petri 网总线: pt / color / data / time Profile)"]
    end

    subgraph CODE["代码双向边界"]
        RUST_CG["Anchor Safe Rust 生成器 (Guarded_*, TypeHole, @fn_begin)"]
        MIR_EX["concverify-mir (Nightly rustc_driver 抽取器)"]
    end

    subgraph ENG["共享验证、修复与互操作后端"]
        UNIPN["UniPN 内核 (POR / CTL / LTL / BugKind / P-T不变量)"]
        REF["统一 Stuttering Refinement 引擎 (N_req <= N_design <= N_impl)"]
        SMT["Domain SMT 证明器 (Z3 / cvc5)"]
        REP["混合修复与需求保持子系统 (确定性修复 / RepairAdvice / PreservationGuard)"]
        LLM["外部 LLM / Agent (通过 MCP 与 RepairAdvice / PatchIR 交互)"]
        EXT["外部 Petri 网互操作 (PNML / DOT / LoLA / TAPAAL)"]
    end

    DSL_REQ --> D_REQ
    DSL_DES --> D_CONC
    DSL_VER --> D_SPEC

    D_REQ -->|"LowerReqToPn"| D_PN
    D_CONC -->|"LowerConcToScf"| D_SCF
    D_CONC -->|"ExtractDesignCs"| D_CS
    D_SCF -->|"LowerScfToPn"| D_PN
    D_CONC -->|"EmitAnchorRust"| RUST_CG
    D_CONC <-->|"PatchIR + 回打 .cir"| REP

    MIR_EX -->|"ExtractSyncNet"| D_PN
    MIR_EX -->|"ExtractMirCs + Facts"| D_CS

    D_PN --> UNIPN
    D_PN --> REF
    D_PN <--> EXT
    D_SPEC --> UNIPN
    D_SPEC --> REF
    D_SPEC --> SMT
    D_CS --> SMT

    UNIPN -->|"反例 / 违背"| REP
    REF -->|"精化违背"| REP
    SMT -->|"Z3 反例模型"| REP
    D_SPEC -->|"不可变需求基线"| REP
    REP -->|"RepairAdvice + 冻结范围 + 必保清单"| LLM
    LLM -->|"候选补丁 (.cir / Rust)"| REP
```

### 2.2 仓库边界划分（双仓协作，彻底消除分叉）

| 仓库 | 清晰边界与职责 |
| :--- | :--- |
| **`UniPN`** | **领域无关的 Petri 网内核**：`pn` 交换格式（`unipn-ir/1`）规范、多 Profile 网结构（`PT` / `HLN` / `CVN` / `Timed`）、Profile 降级与 `DegradationReport`、POR、CTL/LTL、BugKind、Farkas P/T-不变量、通用 Stuttering Refinement、PNML/DOT 编解码。 |
| **`ConcIR`** | **面向并发软件工程与 `ConcPlanVerify` 的完整编译器与形式化后端**：`concir-core` IR 基座、全部并发/需求/规约/临界区方言、`ConcDSL (.cir)` 解析与格式化、渐进降级 Pass、Design-Time & Code-Time `domain-smt`、Anchor Safe Rust 代码生成、确定性修复、`concverify-mir` 抽取器、统一 CLI/MCP 后端。直接替代 `ConcPlanVerify/backends/concverify/` 中的全部重复实现。 |

### 2.3 五大 MLIR 风格核心抽象（`concir-core`）

1. **统一容器模型**：
   - `IrModule`：顶层编译单元，包含类型表、资源表、符号表、验证义务列表与子操作列表。
   - `Region` / `Block`：支持嵌套词法作用域（如 `conc.lock`、`scf.if`、`scf.while`），天然承载 RAII 锁生命周期与结构化控制流；降级到 `cf` 或 `pn` 时再展开为显式块或库所/变迁。
   - `FusedLoc`（融合溯源位置）：
     ```rust
     pub enum Location {
         Unknown,
         ReqTag { req_id: String, desc: Option<String> },
         DslSpan { file: FileId, line: u32, col: u32, end_line: u32, end_col: u32 },
         RustSpan { file: String, line: u32, col: u32, end_line: u32, end_col: u32 },
         Name { label: String, child: Box<Location> },
         Fused(Vec<Location>), // 每次 Pass 降级自动保留上游全部位置，永不丢失
     }
     ```
2. **六大 OpInterface（Trait）——避免 `match` 爆炸**：
   - `MemoryEffectInterface`：声明 `reads`、`writes`、`acquires`、`releases`、`yields`、`may_block`、`may_panic`。POR 独立性分析、数据竞争检测、`lock_across_await`、TOCTOU 切分检测、`O1` Hole 纯度检查全部只依赖此 Trait。
   - `ObservableActionInterface`：映射任意 Op/Transition 到可观测字母表 `ActionLabel = Tau | Milestone(Sym) | Sync(SyncKind, ResId) | FnComplete(FnId)`。同一套 Stuttering Refinement 引擎借此同时验证需求精化与代码精化。
   - `RefinableNetInterface`：对 `pn(pt)`、`pn(color)`、`pn(data)`、`pn(time)` 提供统一状态空间/后继/标签/属性查询接口。
   - `VerifiableObligationInterface`：所有 `spec.*` 义务统一实现此接口，输出标准三值裁决 `Verdict { Pass | Fail(Witness) | Unknown(SoundnessBoundary) }`、非空真性检查、需求覆盖度对比与自然语言回译（用于 `plan.md` 人工评审门）。
   - `RepairableRegionInterface`：标记任意 IR 节点是否可修补（`Mutable | Frozen`）、所属修复层级（`Req | Design | Hole | Code`）、所承载的 `@req` 溯源标签以及结构化补丁入口——支撑精确归因、作用域冻结与确定性/LLM 补丁回写。
   - `DialectVerifier`：每个方言自带局部合法性验证器，PassManager 在每次 Pass 后自动运行 `verify()`，保证任何中间状态均满足方言不变量。

### 2.4 六大方言矩阵

| 方言 | 抽象层级 | 核心实体与操作 | 主要消费者 |
| :--- | :--- | :--- | :--- |
| **`req`** | 需求层（无锁/无实现） | `req.spec`, `req.state`, `req.milestone`, `req.role(instances)`, `req.step(from, to, guard, updates, emit)` | 需求自检、Witness 动画、精化上界 $N_{\text{req}}$ |
| **`conc`** | 系统设计层（并发架构） | 所有权资源（`mutex<T>`, `rwlock<T>`, `condvar(mtx)`, `channel<T, cap>`, `semaphore(n)`, `atomic<T>`）、词法域（`lock`, `read`, `write`, `wait_while`）、并发（`scope`, `select`, `spawn`, `join`, `await`）、`hole`、`opaque`、`refines`/`glue` | 静态检查、确定性锁序修复、Anchor Rust 代码生成、降级到 `scf`/`cs`/`pn` |
| **`scf` / `cf`** | 控制流中端层 | `scf.if`, `scf.while`, `scf.match`, `scf.return`；降级后为规范 `cf.br`, `cf.cond_br`, `cf.switch` + 显式 `lock_acquire`/`lock_release` | 锁序分析、控制流优化、降级到 `pn` |
| **`cs`** | 临界区与构造 SSA 层 | `cs.section(locks, inputs, blocks, exits)`、`cs.init(lock, field_exprs)`、`cs.facts(o1_purity, o3_guards, lock_across_await, toctou, soundness_boundary)`；支持 5 类退出：`Normal`, `EarlyReturnErr`, `DropExit`, `UnwindExit`, `Init` | `concir-smt`（Z3/cvc5 同时验证设计与 MIR 代码！） |
| **`spec`** | 统一规约与验证层 | `spec.deadlock_free`, `spec.invariant`, `spec.conserves`, `spec.bounds`, `spec.monotonic`, `spec.precedence`, `spec.response`, `spec.order`, `spec.reachable`, `spec.ctl`, `spec.ltl`, `spec.refines`, `spec.glue` | `UniPN` 模型检验、`concir-smt`、统一精化器、自然语言回译 |
| **`pn`** | Petri 网通用交换层 | `pn.net(profiles)`, `pn.place`, `pn.transition`, `pn.arc(in/out/read/inhibit/broadcast)`, `pn.envelope(projection, gluing, degradations, soundness_boundary)` | `UniPN` 引擎、统一精化器、外部 PNML/DOT/TAPAAL/LoLA |

---

## 3. 表面语言设计：`ConcDSL`（`.cir`）

### 3.1 设计选型与心智模型

- **文本为主、JSON 为副**：人类与 LLM 读写 `.cir` 文本语法（类 Rust 极简声明式风格，无借用检查/生命周期/`Arc::clone` 噪声）；工具链提供 1:1 无损互转（`concir parse` / `concir fmt` / `concir dump-ast --json`）。
- **单一表达式语言（`CoreExpr`）**：在 `spec`、`design`、`glue`、`verify` 中完全统一，原生支持：
  - 字面量与类型：`Bool`、有界整数 `lo..=hi`、无界 `Int`（仅 SMT/代码层）、`Enum`、`Struct`、`Array<T, N>`、`opaque("desc")`（类型洞）。
  - 运算符：算术 `+ - * / %`（及 SMT 安全算术 `checked_add`/`saturating_sub`）、比较 `== != < <= > >=`、逻辑 `&& || !`、裸布尔判断（直接写 `if ready`）、字段投影 `mtx.items`、条件表达式 `if c { a } else { b }`。
  - 验证内建谓词：`pre(x)`（临界区前值）、`done(task)`（任务完成）、`held(lock)`（持锁状态）、`at(milestone)` / `emitted(milestone)`、`len(ch)`（通道当前元素数）。
- **类型驱动的自动建模规则（彻底告别 `modeled: bool`）**：
  - 所有**有限有界类型**（`Bool`、`lo..=hi`、`Enum`、由有界类型组成的 `Struct`）**默认进入 Petri 网状态空间**；
  - `opaque("...")`（替代旧 `TypeHole` 和 `String`/`Float` 业务负载）**自动抽象为符号占位**，不进入 Petri 网状态空间，但在 Anchor Rust 中生成 `src/domain.rs` 占位类型；
  - 函数局部变量天生归属线程帧（`pn.color` 帧语义），彻底不再暴露历史 CVN“单函数共享变量槽”的泄漏抽象。

### 3.2 核心语法（精简 EBNF）

```ebnf
File          = { UseDecl | TypeDecl | SpecBlock | DesignBlock | VerifyBlock | ModuleBlock } ;

UseDecl       = "use", Path, [ "::", "{", Ident, { ",", Ident }, "}" ] ;
ModuleBlock   = "mod", Ident, "{", { ModuleItem }, "}" ;

TypeDecl      = [ "pub" ], "type", Ident, "=", TypeExpr ;
TypeExpr      = "Bool" | "Int" | IntLit, "..=", IntLit
              | "enum", "{", Ident, { ",", Ident }, "}"
              | "struct", "{", FieldDecl, { ",", FieldDecl }, "}"
              | "[", TypeExpr, ";", IntLit, "]"
              | "opaque", "(", StringLit, ")"
              | Path ;

(* ── 需求层 ── *)
SpecBlock     = "spec", Ident, "{", { SpecItem }, "}" ;
SpecItem      = "state", Ident, ":", TypeExpr, "=", Expr
              | "milestone", Ident, { ",", Ident }
              | "role", Ident, [ "[", IntLit, "]" ], "{", { RoleRule }, "}"
              | VerifyBlock ;
RoleRule      = [ "@req", "(", StringLit, ")" ],
                Ident, "->", Ident, [ "when", Expr ], "{", { AssignStmt | EmitStmt }, "}" ;

(* ── 设计层 ── *)
DesignBlock   = "design", Ident, [ "refines", Path ], "{", { DesignItem }, "}" ;
DesignItem    = ResourceDecl | GlueDecl | TaskDecl | FnDecl | VerifyBlock ;

ResourceDecl  = [ "pub" ], [ "async" ], "mutex", Ident, "{", { FieldInit }, "}"
              | [ "pub" ], [ "async" ], "rwlock", Ident, "{", { FieldInit }, "}"
              | [ "pub" ], "condvar", Ident, "on", Path
              | [ "pub" ], "channel", Ident, ":", TypeExpr, "[", IntLit, "]"
              | [ "pub" ], "semaphore", Ident, "(", IntLit, ")"
              | [ "pub" ], "atomic", Ident, ":", TypeExpr, "=", Expr
              | [ "pub" ], "var", Ident, ":", TypeExpr, "=", Expr ;

GlueDecl      = "glue", Expr ;

TaskDecl      = [ "pub" ], [ "async" ], ( "task" | "entry" ), Ident,
                [ "[", "bound", "=", IntLit, "]" ], Block ;
FnDecl        = [ "pub" ], [ "async" ], "fn", Ident, "(", [ ParamList ], ")",
                [ "->", TypeExpr ], [ "requires", LockList ], ( Block | "=", HoleExpr ) ;

Stmt          = "lock", [ Ident, "=" ], Path, Block
              | "read", [ Ident, "=" ], Path, Block
              | "write", [ Ident, "=" ], Path, Block
              | "unlock", Ident
              | "wait", Path, "while", Expr, [ Block ]
              | "notify", Path | "notify_all", Path
              | "acquire", Path, [ "(", IntLit, ")" ] | "release", Path, [ "(", IntLit, ")" ]
              | "send", Path, "(", Expr, ")"
              | "let", [ "mut" ], Ident, [ ":", TypeExpr ], "=", ( Expr | "recv", Path | CallExpr )
              | Path, "=", Expr
              | "if", Expr, Block, [ "else", ( IfStmt | Block ) ]
              | "while", Expr, Block
              | "match", Expr, "{", { Pattern, "=>", ( Stmt | Block ) }, "}"
              | "select", "{", { SelectArm }, "}"
              | "scope", "{", Ident, { ",", Ident }, "}"
              | "let", Ident, "=", "spawn", CallExpr | "join", Ident | "await", Ident
              | HoleStmt
              | "emit", Ident
              | "return", [ Expr ] ;

HoleStmt      = "@hole", Ident, "(", StringLit, ")",
                [ "[", EffectList, "]" ], [ Block ], [ "emit", Ident ] ;

(* ── 规约与验证层 ── *)
VerifyBlock   = "verify", [ Ident ], "{", { VerifyRule }, "}" ;
VerifyRule    = [ "@req", "(", StringLit, ")" ],
                ( "deadlock_free"
                | "invariant", Ident, [ "on", Path ], ":", Expr
                | "conserves", Ident, "on", Path, ":", Expr
                | "bounds", Ident, "on", Path, ":", Expr
                | "monotonic", Ident, "on", Path, ":", Expr
                | "precedence", Ident, ":", Expr, "after", Expr
                | "response", Ident, ":", Expr, "~>", Expr, [ "fair", FairnessSpec ]
                | "before_completion", Ident, ":", Expr, "before", Expr, [ "per_invocation", Path ]
                | "order", Ident, ":", ActionPattern, { "->", ActionPattern }
                | "reachable", Expr, { ",", Expr }
                | "completes", Path, { ",", Path }
                | "ctl", Ident, ":", CtlExpr
                | "ltl", Ident, ":", LtlExpr ) ;
```

### 3.3 端到端完整示例

#### 示例 A：Track B 完整链路（需求 `spec` → 设计 `design refines` → 领域 SMT + 协议验证）

```rust
// 文件: account_transfer.cir

spec AccountTransfer {
    state a: 0..=10 = 5
    state b: 0..=10 = 5
    milestone transfer_ab, transfer_ba

    role WorkerAB[2] {
        @req("R1") idle -> done when a >= 1 && b <= 9 {
            a = a - 1
            b = b + 1
            emit transfer_ab
        }
    }

    role WorkerBA[2] {
        @req("R2") idle -> done when b >= 1 && a <= 9 {
            b = b - 1
            a = a + 1
            emit transfer_ba
        }
    }

    verify {
        deadlock_free
        invariant total_sum: a + b == 10
        reachable emitted(transfer_ab), emitted(transfer_ba)
    }
}

design AccountTransferImpl refines AccountTransfer {
    mutex acct_a {
        balance: 0..=10 = 5
        ledger: opaque("append-only audit log for account A")
    }
    mutex acct_b {
        balance: 0..=10 = 5
        ledger: opaque("append-only audit log for account B")
    }

    glue AccountTransfer.a == acct_a.balance
    glue AccountTransfer.b == acct_b.balance

    task worker_ab[bound = 2] {
        lock acct_a {
            lock acct_b {
                if acct_a.balance >= 1 && acct_b.balance <= 9 {
                    @hole apply_ab("debit A and credit B atomically") {
                        acct_a.balance = acct_a.balance - 1
                        acct_b.balance = acct_b.balance + 1
                    } emit transfer_ab
                }
            }
        }
    }

    task worker_ba[bound = 2] {
        // 统一全局锁序 acct_a -> acct_b；若错写为 acct_b -> acct_a，
        // 确定性修复 Pass 可直接在 conc 方言中交换嵌套 lock Region 并回打 .cir
        lock acct_a {
            lock acct_b {
                if acct_b.balance >= 1 && acct_a.balance <= 9 {
                    @hole apply_ba("debit B and credit A atomically") {
                        acct_b.balance = acct_b.balance - 1
                        acct_a.balance = acct_a.balance + 1
                    } emit transfer_ba
                }
            }
        }
    }

    entry main {
        scope { worker_ab, worker_ba }
    }

    verify {
        // 自动继承 AccountTransfer 的 verify 义务，补充实现级 SMT 守恒证明
        completes worker_ab, worker_ba
        conserves balance_conservation on (acct_a, acct_b):
            acct_a.balance + acct_b.balance == pre(acct_a.balance) + pre(acct_b.balance)
        bounds non_negative on acct_a: 0 <= acct_a.balance && acct_a.balance <= 10
        bounds non_negative on acct_b: 0 <= acct_b.balance && acct_b.balance <= 10
    }
}
```

#### 示例 B：Track A 独立代码验证契约（无需设计稿，直接验证现有 Rust Crate）

```rust
// 文件: audit_contract.cir
verify PoolCrateContract {
    deadlock_free
    bounds lease_cap on pool: 0 <= active && active <= max_cap
    monotonic total_issued on stats: issued >= pre(issued)
    invariant no_negative_idle on pool: idle >= 0
}
```

#### 示例 C：异步并发与防跨 `.await` 持锁（`lock_across_await` 静态捕获）

```rust
design AsyncPipeline {
    mutex sync_state { count: 0..=8 = 0 }        // 阻塞锁：跨越 await 触发静态错误
    async mutex shared_buf { ready: Bool = false }
    channel jobs: 0..=10[4]

    async task worker {
        select {
            recv jobs -> job => {
                lock shared_buf {
                    await flush_remote(job)      // 合法：async mutex 可跨 await
                    shared_buf.ready = true
                }
            }
            default => { return }
        }
    }
}
```

### 3.4 语法层“结构化消灭”的旧复杂度清单

| 旧 ConcIR 复杂度来源 | 重构后处理方式 | 效果 |
| :--- | :--- | :--- |
| 手写 `s1/s2`、`goto`、`branch` 跳转表 | 表面语言仅允许结构化控制流；CFG 由 `LowerConcToScf -> LowerScfToCf` 自动生成 | 消灭全部标签/不可达/漏 `return` 编写错误 |
| `protection` 独立映射表 + `kind`/`type` 冗余 | 所有权式 `mutex mtx { ... }` / `rwlock rw { ... }` | `Var` 与锁天然绑定，结构上消灭无锁访问与重复保护错误 |
| 手写 `mutex_lock` / `mutex_unlock` 成对维护 | 词法 `lock mtx { ... }` Region 自动在所有路径（含早返回）LIFO 释放 | 消灭忘解锁、双加锁、条件变量无锁等待 |
| `abstract_step` / `seq_hole` / `nobody` 三分 | 统一为单一 `@hole`（语句洞与函数体洞同构） | 占位语义零歧义，直接绑定 `O1`/`O3` 义务 |
| `modeled: bool` + 无 `dst` 的 `read_shared` | 类型驱动自动建模（有界类型默认进网，`opaque` 自动抽象）+ 表达式自动推导 `reads`/`writes` | 消灭数据流反直觉陷阱 |
| `PredicateSpec` JSON 树 + `SyncIR::Expr` + 字符串表达式 | 统一 `CoreExpr` | 契约体积缩减 ~75%，设计期即可跑 SMT |

---

## 4. 核心跨模型总线：`pn` 方言族（Unified Petri-Net Interchange IR）

`pn` 方言族（序列化格式 `unipn-ir/1`）是整个重构中**连接需求、设计、Rust MIR 与所有外部 Petri 网工具的唯一狭腰（Narrow Waist）**。

### 4.1 分层 Profile 设计

```mermaid
flowchart LR
    PT["Profile: pt (纯 P/T 网: Places, Transitions, Weighted/Inhibit/Broadcast Arcs, Labels, Spans)"]
    COL["Profile: color (着色线程/角色令牌, 调用栈帧, 对称性归约组)"]
    DATA["Profile: data (有界变量存储, CoreExpr Guard/Updates, RW 足迹)"]
    TIME["Profile: time (Merlin-Farber 时间区间 / 优先级 / DBM 时钟区)"]

    PT --> COL
    PT --> DATA
    COL --> HLN["组合: pt + color + data (HlnNet / CvnNet / N_req / N_design)"]
    DATA --> HLN
    PT --> TIME
    PT --> MIR_NET["组合: pt 或 pt + color (MIR 同步网 N_impl)"]
```

每个 `pn` 模型文件/内存对象由两部分构成：
1. **Net Core（标准网结构）**：
   - `profiles: Set<Profile>`（显式声明启用集合）
   - `places`: `id`, `name`, `role`（`Control | Mutex | RwLock | Semaphore | Channel | Wait | Data`）, `init`, `capacity?`, `color_domain?`, `loc: FusedLoc`
   - `transitions`: `id`, `name`, `label: ActionLabel`（`Tau | Milestone(m) | Sync(op, res) | FnComplete(f)`）, `guard?: CoreExpr`, `updates: Vec<Update>`, `effects: RwFootprint`, `time_window?: [lo, hi]`, `loc: FusedLoc`
   - `arcs`: `place`, `transition`, `dir`（`In | Out | Read | Inhibit | Broadcast`）, `weight`, `token_expr?`
2. **Verification Envelope（验证信封，不污染网图本身）**：
   - `projection`: 字母表投影规则（如需求精化保留 `Milestone(*)`，代码精化保留 `Sync(*) + FnComplete(*)`）
   - `gluing`: 状态粘合规则（`abstract_expr == concrete_expr`）
   - `degradations`: 每次跨 Profile/跨工具降级产生的结构化退化条目（见下节）
   - `soundness_boundary`: `complete: bool` + 精确原因列表（如 `DynamicLockCollection`, `RawPointer`, `StateSpaceTruncated`）

### 4.2 跨 Petri 网模型转换与显式退化协议（Degradation Contract）

不同 Petri 网模型之间通过**显式 Pass** 互转，严禁静默丢信息：

| 转换路径 | 典型用途 | 语义关系（`ApproximationKind`） | `DegradationReport` 记录项 |
| :--- | :--- | :--- | :--- |
| `req -> pn(pt, color, data)` | 需求网验证与 Witness 动画 | `Exact` | 无 |
| `conc + scf -> pn(pt, color, data)` | 设计模型检验（POR / CTL / LTL / BugKind） | `Exact`（在声明的 `bound` 内） | 若存在 `opaque` 条件分支，记录 `OpaqueBranchNondet (OverApprox)` |
| `rustc MIR -> pn(pt, color)` | Track A / Track B Stage 4 Rust 代码分析 | `Exact` 或 `Incomplete` | 若遇 `unsafe` / 动态锁容器 / 未知 FFI，写入 `soundness_boundary` |
| `pn(pt, color, data) -> pn(pt)` | 送入 Farkas P/T-不变量分析、LoLA、TAPAAL、PNML 导出 | `OverApprox`（剥离数据 Guard 或展开有限域） | 明确记录“折叠/剥离了哪些 guard 与颜色域”——安全性质成立仍可靠，反例需回放确认 |
| `pn(pt, color, data) -> pn(pt, time)` | 实时/超时协议验证（`TimedNet` / `TpnNet`） | `Extension` | 记录附加时间区间来源 |
| `pn <-> PNML / DOT / JSON-PN` | 可视化与学术界标准 Petri 网工具互操作 | 按目标格式能力标注 | 自动标明 `Broadcast` 弧或 `data` 约束的展开/退化方式 |

### 4.3 统一 Stuttering Refinement 引擎（需求精化与代码精化二合一）

通过 `ObservableActionInterface` 与 `pn` 统一表示，**两条原本完全分开的精化检查合并为同一个泛型 Pass**：

```rust
pub struct RefinementConfig {
    pub alphabet_filter: AlphabetFilter,     // MilestoneOnly | SyncAndCompletion | Custom
    pub gluing_invariants: Vec<GluingRule>,  // 可选状态粘合约束
    pub require_milestone_liveness: bool,    // 防止平凡裁剪（空实现通过精化）
    pub forbid_new_deadlocks: bool,
    pub forbid_lock_divergence: bool,        // 禁止持锁 tau 环
}

pub fn check_pn_refinement(
    abstract_net: &PnModule,
    concrete_net: &PnModule,
    cfg: &RefinementConfig,
    bounds: ExplorationBounds,
) -> RefinementReport;
```

- **Stage 2 需求→设计精化**：`check_pn_refinement(&pn_req, &pn_design, MilestoneOnly + gluing)`
- **Stage 4 设计→代码精化**：`check_pn_refinement(&pn_design, &pn_impl, SyncAndCompletion)`
- 两条链路共享完全相同的**分支裁剪 Stuttering Simulation 算法、最短区分反例生成、`FusedLoc` 反例回溯、以及健全性三值裁决**。

---

## 5. 统一临界区验证（`cs` 方言）与双向闭环

### 5.1 设计期 + 代码期同源 SMT 验证

把 `cs` 方言（`CriticalSectionIr` + `InitState` + `MirFacts`）做成 `ConcIR` 的一等方言，而不只是 MIR 的附属品：

- **设计期（Track B Stage 2）**：`ExtractDesignCs` Pass 从 `conc` 的 `lock mtx { ... }` 块与 `@hole` 建模更新中提取 `cs.section` 和 `cs.init`，直接送入 `concir-smt`（Z3 / cvc5）证明 `conserves` / `bounds` / `monotonic` / `invariant`！在生成一行 Rust 代码前就能抓出逻辑守恒错误。
- **代码期（Track A & Track B Stage 4）**：`concverify-mir` 从真实 Rust MIR 提取全量 `cs.section`（覆盖 `Normal`、`EarlyReturnErr`、`DropExit`、`UnwindExit` 四种临界区退出）与 `cs.init`（`Mutex::new` / `RwLock::new` 构造基例），用**完全相同的 `concir-smt` 证明器**重新验证同一份 `spec` 规约，并输出 Z3 反例模型 + `.smt2` 路径 + 精确 Rust span。

---

## 6. 一等修复体系：确定性修复 × LLM 交互修复 × 需求保持护栏

在 `ConcPlanVerify` 的真实使用中，验证失败后的**自动/人机协同修复**与验证本身同等重要；而在 LLM 参与修复时，最大的两个工程痛点是：
1. **反馈不可用**：把原始 Petri 网迁移序列或 Z3 S-表达式直接丢给 LLM，导致 LLM 看不懂根因、改错位置、反复震荡；
2. **需求漂移与“作弊式修复”**：LLM 为了尽快拿到 `PASS`，倾向于删掉/弱化 `verify` 不变量、删除里程碑或让死锁分支不可达（空真通过）、或者直接在 Rust 洞里私加锁破坏已验证协议。

利用 MLIR 风格的统一 `FusedLoc`、`spec` 基线与 `RepairableRegionInterface`，我们将修复升级为**四级闭环 + 结构化修复意见 + 四道需求保持门禁**的一等子系统（`concir-repair`）。

### 6.1 四级分层修复路由（确定性优先，按层级精准路由）

```mermaid
flowchart TD
    FAIL["任意验证失败 (UniPN / Refinement / SMT / MIR Facts)"]
    ATTR["因果归因与层级判定 (FusedLoc + FailureClass)"]

    L0["Loop 0: 确定性零 Token 符号修复 (RepairLockOrder 等 Pass)"]
    L1["Loop 1: 局部实现修复 (仅解锁被归因的 @hole 或 Rust 函数体)"]
    L2["Loop 2: 设计协议升级修复 (回到 conc design .cir 层重设计)"]
    L3["Loop 3: 需求冲突人工裁决 (提取最小不可满足核, 禁止擅自改需求)"]

    ADV["合成结构化 RepairAdvice (折叠反例 + 必保清单 + 冻结掩码 + 避坑历史)"]
    LLM["LLM / Agent 生成候选补丁 (.cir 或 Rust)"]
    GATE["四道准入漏斗 (Scope冻结 -> 防震荡 -> 需求保持 + 反空真 -> 单调评分)"]

    PASS["验证通过 (输出干净 .cir / .rs Diff + 需求保持证明)"]
    USER["人审确认门 (需求变更或设计大改必须用户显式批准)"]

    FAIL --> ATTR
    ATTR -->|"可自动修复 (如 ABBA 锁序环)"| L0
    L0 -->|"成功"| GATE
    L0 -->|"无确定性解"| ADV

    ATTR -->|"O1 / O3 / await持锁 / TOCTOU / SMT临界区失败"| L1
    ATTR -->|"协议死锁 / 精化违背 / 需改同步拓扑"| L2
    ATTR -->|"N_req 自身冲突或死里程碑"| L3

    L1 --> ADV
    L2 --> ADV
    ADV --> LLM
    LLM --> GATE

    GATE -->|"被拒 (越权/弱化需求/震荡/回归)"| ADV
    GATE -->|"通过 (Loop 0/1)"| PASS
    GATE -->|"通过 (Loop 2 协议变更)"| USER
    L3 --> USER
```

四个层级的明确分工：
- **Loop 0（确定性零 Token 修复）**：针对全局锁序环（ABBA）、简单缺失 `notify` 等结构性缺陷，直接在 `conc` 方言的 `lock` Region 上做符号搜索与等价重排，零 LLM 调用、输出可读 `.cir` Diff。
- **Loop 1（局部代码 / `@hole` 修复）**：针对 `compile_error`、`O1` 洞纯度、`O3` 数据保护、`lock_across_await`、`toctou_split`、以及 `domain_invariant_fail`（`Init` / `Normal` / `EarlyReturnErr` / `DropExit` / `UnwindExit`）。冻结外围同步协议与全部规约，仅允许 LLM 修改被归因的 `@hole` 或具体 Rust 函数区间。
- **Loop 2（设计协议升级修复）**：当代码无法在不破坏 Anchor 协议的前提下修复（例如通道死锁、条件变量唤醒谓词错误、需要拆分锁粒度），禁止 LLM 在 Rust 层硬改锁结构，而是路由回 `conc` 设计层，给出 `.cir` 级修改建议，重跑 $N_{\text{req}} \sqsubseteq N_{\text{design}}$ 精化检查与设计期 SMT，并触发人审重确认。
- **Loop 3（需求冲突升级门）**：当 `N_req` 自身存在死里程碑或 `verify` 性质互相矛盾时，提取**最小冲突需求子集（如 `@req("R1")` 与 `@req("R3")` 冲突）**，直接交由用户决策，**严禁 LLM 自行删改需求**。

### 6.2 面向 LLM 的结构化修复意见（`RepairAdvice`, `concir-repair-advice/2`）

任何验证器失败都不再直接裸吐底层状态图，而是统一经由 `RepairAdvisor` 压缩为高信噪比、低 Token 的 `RepairAdvice`（同时支持紧凑 Markdown 提示片段和 JSON）：

| 字段 | 作用与生成机制 |
| :--- | :--- |
| **`blame`** | 精确故障类别（对齐 `ConcPlanVerify` 12+ 诊断类）、目标修复层级（`Loop 0/1/2/3`）、经 `FusedLoc` 映射出的 `.cir` 行列片段 + `.rs` span + 关联 `@req` 标签。 |
| **`folded_causal_witness`** | **因果反例折叠**：利用 `FusedLoc` 将 Petri 网几十步内部微步（`Register`/`Contend`/`Reacquire`/`tau`）折叠为 **3–8 步 `.cir` / `.rs` 源码级交错剧情**；若是 SMT 失败，则附带精确变量前后值模型（如 `pre(a)=5, pre(b)=5 -> UnwindExit at transfer.rs:42 -> post(a)=4, post(b)=5, sum=9 != 10`）。 |
| **`repair_guidance`** | **按根因定向的修复策略**（非泛泛而谈）：例如 `UnwindExit` 建议“先用 `checked_add`/`checked_sub` 计算并校验边界，再原子写入字段”；`EarlyReturnErr` 建议“把 `?` 和前置校验移到任何字段写入之前”；`Init` 指向具体 `Mutex::new` 构造点；`lock_across_await` 标明需提前 `drop` 的 guard 或切换 `async mutex`；`toctou_split` 标明跨锁携带变量 `carried_var` 与融合区间。 |
| **`editable_scope` & `frozen_scope`** | 显式告知 LLM **允许编辑的精确区域**（如 `@hole apply_ab` 或 `src/worker.rs:18-35`）以及**严禁触碰的冻结边界**（`spec`、`verify`、非相关锁骨架）。 |
| **`must_preserve`** | **动态抽取的必保需求清单**：列出与本次故障相关的 `@req` ID、必须继续可达的 `milestone`、不得削弱的 `invariant`/`conserves`/`bounds`/`monotonic` 与 `completes` 目标。 |
| **`tried_and_failed`** | **防震荡历史摘要**：简短列出此前尝试过且失败的修补思路及对应回归项，阻止 LLM 重复踩坑或 `A -> B -> A` 摆动。 |

### 6.3 不可绕过的需求保持护栏（`CheckRequirementPreservation` 四道准入漏斗）

无论补丁来自 **Loop 0 确定性修复** 还是 **LLM 交互生成**，都必须通过 `concir-repair` 内置的四道硬门禁，才允许进入下一状态：

1. **门禁 1 — 规约不可变与作用域冻结检查（`SpecImmutability & ScopeMask`）**
   - 对基线 IR 与候选 IR 执行语义级需求比对（`diff-requirements`）：
     - 禁止删除、注释、弱化任何 `req.milestone`、`spec.invariant`、`spec.conserves`、`spec.bounds`、`spec.monotonic`、`spec.precedence`、`spec.response`、`spec.completes`；
     - 禁止收窄 `on <lock>` 作用域或关闭 `check_err_exits` / `non_vacuous`；
     - 若候选补丁修改了 `frozen_scope`（例如 Loop 1 里偷改外层锁或 `verify` 块），在编译/模型检验之前即秒级拒收并给出精确 Diff 警告。
2. **门禁 2 — 规范化哈希防震荡（`AntiOscillationGuard`）**
   - 对候选补丁对应的规范化 IR 计算结构哈希（忽略空白、注释与无关重命名）；若命中历史已访问状态集（`A -> B -> A`），直接拦截并在下一轮 `RepairAdvice.tried_and_failed` 中强制切换修复策略。
3. **门禁 3 — 反空真、活性保持与精化不变性（`AntiVacuity & RefinementPreservation`）**
   - 仅仅消除反例绝不够，候选版本必须同时满足：
     - **反空真（Non-Vacuity）**：所有蕴含式/响应/先后性质的前件仍可达（防止把整个逻辑分支删空或改死而“空真通过”）；
     - **里程碑与任务完成活性**：所有声明的 `req.milestone` 与 `completes` 目标在修复后仍至少存在一条可达执行路径；
     - **精化关系保持**：设计修复仍满足 $N_{\text{req}} \sqsubseteq N_{\text{design}}'$；代码修复仍满足 $N_{\text{impl}}' \preceq N_{\text{design}}$ 与 `O1/O3` 零违背。
4. **门禁 4 — 单调最佳检查点与回归归因（`MonotonicBestCheckpoint`）**
   - 对每次候选修复计算字典序质量向量：
     `(parses_and_compiles, preservation_intact, boundary_complete, zero_static_errors, protocol_pass_count, domain_smt_pass_count)`
   - 若某次 LLM 修复治好了死锁却弄破了原本通过的 `conserves` 不变量，系统保留历史最佳检查点，并把精确的**“新引入回归项（Regressions）”**写回下一轮 `RepairAdvice`。

### 6.4 `PatchIR` 与面向 MCP / LLM 的确定性交互原语

为了让 `ConcPlanVerify` 的 Python FSM 与外部 Agent（Claude Code / Cursor / Codex / Antigravity）零摩擦协作，定义统一可逆的 **`PatchIR`（`concir-patch/1`）**（支持 `.cir` AST 区域补丁、结构化锁重排补丁、以及 Rust `@hole` 局部补丁），并在 `concir-cli` 中提供 4 个专用修复原语：

| CLI / MCP 原语 | 职责 |
| :--- | :--- |
| `concir repair-auto <file.cir>` | 执行 Loop 0 确定性符号修复；成功则返回验证通过的 `.cir` Diff 与 `PreservationProof`，无解则直接返回结构化 `RepairAdvice`。 |
| `concir advise <report.json> --baseline <base.cir>` | 将任意 `UniPN` / `Refinement` / `SMT` / `MIR` 失败报告折叠为面向 LLM 的紧凑 `RepairAdvice`（含源码因果轨迹、定位、建议、`must_preserve` 与冻结掩码）。 |
| `concir validate-patch --baseline <base> --candidate <cand>` | 运行完整四道准入漏斗（冻结检查 + 需求不可削弱比对 + 防震荡 + 重验证 + 单调回归分析），返回 `Accept` 或携带精确拒收理由的下一轮 `RepairAdvice`。 |
| `concir diff-requirements <old.cir> <new.cir>` | 语义级比对两版 `.cir` 的 `spec` 与 `verify` 差异，分类为 `Preserved | Strengthened | Weakened | Dropped`，为 `RequirementPreservationGuard` 与人审重确认门提供确定性真源。 |

---

## 7. Clean-Slate Workspace 拓扑设计

全新的无环分层 Cargo Workspace（与 `UniPN` 清晰解耦）：

```mermaid
flowchart LR
    UNIPN["unipn (外部基础库: unipn-ir / POR / Temporal / Refinement / PNML)"]

    CORE["concir-core (Arena IR / Type / CoreExpr / FusedLoc / Interfaces / PassManager)"]
    DIAL["concir-dialects (req / conc / scf / cf / cs / spec / mir 方言与 Verifier)"]
    DSL["concir-dsl (.cir Parser / Printer / Formatter / JSON-AST / 诊断)"]
    PASS["concir-passes (Lowering 管线 / 静态分析 / 区域重写)"]
    PNB["concir-pn (pn 方言桥接 UniPN / Profile 转换 / 统一 Refinement / ModelCheck)"]
    SMT["concir-smt (cs + spec -> SMT-LIB2 / Z3 / cvc5)"]
    CG["concir-codegen (conc + scf -> Anchor Safe Rust + ProvenanceMap)"]
    REP["concir-repair (PatchIR / 确定性修复 / RepairAdvisor / PreservationGuard)"]
    MIR["concir-mir (独立 Nightly rustc_driver -> pn + cs + MirFacts)"]
    CLI["concir-cli (统一 concir / concverify 二进制 + MCP JSON 协议)"]

    CORE --> DIAL
    DIAL --> DSL
    DIAL --> PASS
    PASS --> PNB
    UNIPN --> PNB
    PASS --> SMT
    PASS --> CG
    DIAL --> MIR
    DSL --> REP
    PNB --> REP
    SMT --> REP
    CG --> REP
    REP --> CLI
    MIR --> CLI
```

各 Crate 规模控制原则：
- **单文件上限 ≤ 800 行**（杜绝再次出现 5,550 行的巨型胶水文件）。
- **核心 Crate（`concir-core` / `concir-dialects` / `concir-dsl`）零重依赖**：手写递归下降解析器 + 仅依赖 `serde`/`serde_json`，保持毫秒级编译与离线可用。
- **`concir-mir` 独立工具链隔离**：仅该 Crate 依赖 `nightly` `rustc_driver`，通过稳定序列化 `concir-ir/2`（`pn` + `cs`）与稳定版 `concir-cli` 通信。

---

## 8. 端到端实施路线图（M0 – M6）

每个里程碑均可独立编译、测试、交付闭环：

### M0：IR 基座与统一表达式（`concir-core`）
- **交付物**：Arena IR 容器、`Region`/`Block`、`FusedLoc`、`Type`（含 `BoundedInt`、`Opaque`）、统一 `CoreExpr`（含解析/打印/类型检查/求值）、六大 `OpInterface` Trait（含 `RepairableRegionInterface`）、`PassManager` + 自动方言 Verifier。
- **验收门禁**：`CoreExpr` 覆盖 `&&`/`||`/`!`/裸布尔/`pre()`/`done()`/`held()`/`checked_*`，单元测试与属性测试（round-trip）100% 通过。

### M1：六大方言定义与表面语言（`concir-dialects` + `concir-dsl`）
- **交付物**：`req` / `conc` / `scf` / `cf` / `cs` / `spec` 方言数据结构与 Verifier；`.cir` 完整词法/语法解析器、带行列号与 `fix_hint` 的编译器级错误提示、`concir fmt`、`.cir ↔ AST JSON` 无损互转、以及初版 `diff-requirements` 语义需求比对器。
- **验收门禁**：用 `.cir` 重写 `ConcPlanVerify` 全部 6 个标杆案例（`account_transfer`, `batch_barrier`, `config_cache`, `connection_pool`, `task_handoff`, `visit_counter`），代码行数较旧 JSON 缩减 ≥ 70%，`parse -> fmt -> parse` 严格幂等。

### M2：统一 Petri 网交换层（`unipn-ir/1` + `concir-pn`）
- **交付物**：在 `UniPN` 中落地 `unipn-ir/1`（`pt`/`color`/`data`/`time` Profile、`DegradationReport`、PNML & DOT 双向编解码）；在 `concir-passes` 实现 `LowerReqToPn` 与 `LowerConcToScf -> LowerScfToCf -> LowerCfToPn`。
- **验收门禁**：
  - `N_req` 自检 + Witness 动画跑通；
  - `N_design` POR + CTL/LTL + 非空真性 + `BugKind` 跑通；
  - 跨 Profile 转换（`color+data -> pt`）严格产出 `DegradationReport`，且永不把 `UNKNOWN` 降为 `PASS`。

### M3：统一 Stuttering Refinement、确定性修复与 `RepairAdvice` 核心（`concir-repair`）
- **交付物**：单一泛型 `check_pn_refinement` 引擎；`VerifyDesignRefinement` 管线（$N_{\text{req}} \sqsubseteq N_{\text{design}}$ + `glue` 状态粘合 + 里程碑活性）；`concir-repair` 核心（`PatchIR`、Loop 0 `RepairLockOrder` 回打 `.cir`、`FusedLoc` 因果反例折叠、`RepairAdvice` 生成器、以及 `CheckRequirementPreservation` 四道准入漏斗）。
- **验收门禁**：
  - 精化对抗测试：正确精化、里程碑乱序、漏里程碑、持锁发散、截断 `UNKNOWN` 不误判；
  - **修复与反作弊对抗测试**：ABBA 自动修复回放通过；模拟 LLM 企图删除不变量、弱化边界、让里程碑不可达（空真绕过）、修改冻结区、或触发 `A -> B -> A` 震荡时，均被准入漏斗 100% 确定性拦截并输出明确 `RepairAdvice`。

### M4：统一临界区 SMT 验证（`concir-smt`）与 Anchor Safe Rust 生成（`concir-codegen`）
- **交付物**：`ExtractDesignCs` Pass + `concir-smt`（Z3/cvc5 驱动，证明 `Init` + `Normal/Err/Drop/Unwind`）；`EmitAnchorRust` Pass（生成 `#![forbid(unsafe_code)]`、`Mutex<Guarded_*>`、`TypeHole`、`@fn_begin` 锚点及 `FusedLoc` 映射表）；扩展 `RepairAdvisor` 覆盖五类 SMT 退出路径（`Init`/`Normal`/`EarlyReturnErr`/`DropExit`/`UnwindExit`）的定向修复建议。
- **验收门禁**：6 个标杆案例从 `.cir` 一键生成可编译 Anchor Rust 工程，设计期 SMT 能捕获故意破坏守恒/越界的错误并产出精确 `.cir` 级 `RepairAdvice`。

### M5：Nightly MIR 抽取器接入、代码精化与 Loop 1/2 跨层升级修复（`concir-mir`）
- **交付物**：`concir-mir` 直接发射 `unipn-ir/1`（同步网 $N_{\text{impl}}$）+ `cs`（`CriticalSectionIr`、`InitState`、`MirFacts`：`O1`/`O3`/`lock_across_await`/`toctou`/`soundness_boundary`）；对接 M3 的**同一套** `check_pn_refinement`、M4 的**同一套** `concir-smt`，并打通 `RepairAdvisor` 对代码级故障（Loop 1 局部修复 vs Loop 2 协议升级）的自动路由与 `validate-patch` 回归对比。
- **验收门禁**：4-way Differential Testing（`N_req` / `N_design` / `N_impl` / 真实运行轨迹一致性）通过；Track A（代码直审→修复闭环）与 Track B（Stage 4 精化验证→局部修洞或升级重设计）全链路通过。

### M6：统一 CLI / MCP 协议与 `ConcPlanVerify` 全面切换
- **交付物**：`concir-cli` 暴露完整确定性子命令（`fmt`, `check`, `lower`, `export-pn`, `verify-req`, `verify-design`, `verify-domain`, `repair-auto`, `advise`, `validate-patch`, `diff-requirements`, `codegen`, `analyze-crate`, `verify-refinement`）；替换 `ConcPlanVerify/backends/concverify/` 与 Python/MCP Prompt 模板。
- **验收门禁**：对比重构前后 LLM 在 6 个标杆场景（含人工注入死锁、守恒破坏、跨 await 持锁、TOCTOU 故障）上的四项指标：**首轮语法通过率、自动/LLM 修复成功率、需求零漂移保持率、Token 消耗**。

---

## 9. 关键风险与工程护栏

> [!WARNING]
> **风险 1：把 MLIR 写成“重型框架”而非“清晰编译器”**
> - **对策**：严禁引入动态字符串注册表或代码生成宏黑魔法；所有方言 Op 使用强类型 Rust `enum` + `OpInterface` Trait 组织，只在序列化和 Pass 管线边界使用泛型抽象。

> [!WARNING]
> **风险 2：`pn` 跨模型转换出现静默健全性漏洞**
> - **对策**：在类型系统层强制 `LoweredNet` 携带 `ApproximationKind` 与 `SoundnessBoundary`，`Verdict::Pass` 的构造函数设为私有且校验 `complete == true && approximation_sound_for(property)`，从编译期杜绝 `UNKNOWN` 误报 `PASS`。

> [!WARNING]
> **风险 3：真实 Rust MIR 存在非词法锁模式（如手递手加锁、分支提前 `drop(guard)`）**
> - **对策**：表面语言 `.cir` 默认鼓励词法 `lock { ... }`，同时提供可选显式 `unlock g` 逃生舱；而 `cf` 与 `pn` 方言原生表达非词法 `acquire`/`release` 边，因此 Track A 对任意合法 Rust 代码的建模能力不受表面语法词法化限制。

> [!WARNING]
> **风险 4：LLM 交互修复引发“静默需求漂移”或“修 A 破 B 震荡”**
> - **对策**：把 `spec` 与 `verify` 设为基线不可变输入，所有候选补丁强制经过 `CheckRequirementPreservation` 四道准入漏斗（`diff-requirements` + 冻结作用域 + 规范哈希防震荡 + 反空真/里程碑活性/精化不变性）；唯有用户显式批准，系统才允许在 Loop 3 更新需求基线。
