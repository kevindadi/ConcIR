# ConcIR 使用指南（MLIR 风格多方言并发验证与修复基础设施）

ConcIR 是一套从零设计的 MLIR 风格 Rust 原生并发中间表示与验证后端，服务于 **ConcPlanVerify**（从需求分析 → 并发设计 → Anchor Safe Rust 生成 → MIR 反向验证 → LLM 交互修复闭环），并以 **UniPN (`unipn-ir/1`)** 作为统一 Petri 网交换层。

> 完整设计方案与里程碑见 [v2-refactor-plan.md](file:///E:/local-repos/ConcIR/doc/v2-refactor-plan.md)。

## 1. 架构与 Crate 分层（10 个 Crate）

| Crate | 职责 |
| :--- | :--- |
| `concir-core` | Arena IR、`Id<T>`、`FusedLoc`、`Type`、`CoreExpr`（解析/打印/类型检查/求值）、`OpInterface`、`PassManager`、三值 soundness `Verdict::sound_pass` |
| `concir-dialects` | 六大方言：`req`（需求网）、`conc`（所有权优先并发设计）、`scf`/`cf`（结构化/控制流）、`cs`（临界区 SSA + `InitState` + `MirFacts`）、`spec`（统一规约）、静态检查 `C101–C501`/`R001–R007` 与 `diff_requirements` |
| `concir-dsl` | `.cir`（ConcDSL）手写词法/语法解析器、4 空格幂等格式化、JSON AST 无损互转 |
| `concir-pn` | `unipn-ir/1` 桥接、`Profile::{Pt,Color,Data,Time}`、`DegradationReport`、PNML/DOT 双向导出、状态空间探索、CTL/LTL 与统一 `check_pn_refinement` |
| `concir-passes` | `lower_req_to_pn`、`lower_design_to_pn`（`RwLock` 64 权重、`BroadcastIn`/`BroadcastOut` 条件变量、`scope` 任务多重度）、路径敏感 `extract_design_cs` |
| `concir-smt` | SMT-LIB2 编码器（`InitState` + `Normal`/`EarlyReturnErr`/`DropExit`/`UnwindExit`）、Z3/cvc5 驱动、Track A 单锁作用域标识符自动限定 |
| `concir-codegen` | `#![forbid(unsafe_code)]` Anchor Safe Rust 生成（`Guarded_<lock>`、`TypeHole_*`、`CountingSemaphore`、`mpsc`、`@fn_begin`/`@hole_begin`、`provenance_map.json`） |
| `concir-mir` | 基于 `rustc --edition 2024 --emit=mir -Z mir-include-spans` 的编译器级 MIR 抽取器（无需 `rustc-dev`），直接发射 `impl_net: PnModule`、`cs: CsModule` 与 `MirFacts` |
| `concir-repair` | `PatchIR` (`concir-patch/1`)、Loop 0 ABBA 锁序自动修复、`RepairAdvice` (`concir-repair-advice/2`)、四道需求保持准入漏斗（`RepairSession`）、`analyze_rust_crate`、`verify_code_refinement`、`validate_rust_hole_patch` |
| `concir-cli` | 统一命令行 `concir`（15 个确定性子命令 + MCP 清单，退出码 `0=PASS, 1=FAIL, 2=ERROR, 3=UNKNOWN`） |

## 2. 两条端到端工作流

### Track A：代码直审（Code-First）
直接针对已有 Rust Crate 运行 MIR 抽取、静态并发缺陷分析（`O1`/`O3`/`lock_across_await`/`toctou_splits`/`soundness_boundary`）与可选 `.cir` 合约（如 [audit_contract.cir](file:///E:/local-repos/ConcIR/examples/audit_contract.cir)）SMT 验证：

```bash
concir analyze-crate <crate_dir> --contract examples/audit_contract.cir --require-init --solver auto
```

### Track B：需求 → 设计 → Anchor Safe Rust → MIR 精化验证（Design-First）
1. `concir check examples/account_transfer.cir`
2. `concir verify-req examples/account_transfer.cir`
3. `concir verify-design examples/account_transfer.cir --solver auto`
4. `concir codegen examples/account_transfer.cir --out <out_dir>`
5. `concir verify-refinement --spec examples/account_transfer.cir --crate-dir <out_dir> --solver auto`

## 3. `concir` CLI 全部 15 个子命令

| 命令 | 说明 |
| :--- | :--- |
| `fmt <file.cir>` | 规范化 4 空格格式化（`parse -> fmt -> parse` 严格幂等） |
| `check <file.cir>` | 静态方言检查（锁所有权、条件变量、`await`、`@hole` 纯度等） |
| `lower <file.cir> [--target req\|design\|all]` | 发射规范化 `concir-ir/2` JSON（`pn_req` / `pn_design` / `cs`） |
| `export-pn <file.cir> [--format json\|dot\|pnml] [--profile pt\|full] [--target req\|design]` | 导出 `unipn-ir/1` Petri 网与显式 `DegradationReport` |
| `verify-req <file.cir>` | 检验需求网 $N_{\text{req}}$ 死锁自由与性质 |
| `verify-design <file.cir> [--solver auto\|z3\|cvc5]` | 检验 $N_{\text{design}}$ 协议、$N_{\text{req}} \sqsubseteq N_{\text{design}}$ 精化与设计期 SMT |
| `verify-domain <file.cir> [--solver auto\|z3\|cvc5]` | 单独运行 `InitState` 与临界区退出路径 SMT 验证 |
| `repair-auto <file.cir>` | Loop 0 确定性 ABBA 锁序自动修复与回放验证 |
| `advise <report.json> --baseline <base.cir> [--format json\|markdown]` | 将失败报告压缩为面向 LLM 的 `concir-repair-advice/2` |
| `validate-patch --baseline <base.cir> --candidate <cand.cir> [--freeze <task>]` | 运行四道需求保持准入漏斗 |
| `diff-requirements <old.cir> <new.cir>` | 语义级需求差异分类（`Preserved`/`Strengthened`/`Weakened`/`Dropped`） |
| `codegen <file.cir> --out <dir>` | 生成 `#![forbid(unsafe_code)]` Anchor Safe Rust 工程与 `provenance_map.json` |
| `analyze-crate <crate_dir> [--contract <verify.cir>] [--require-init] [--solver auto\|z3\|cvc5]` | Track A Rust Crate MIR 审计 |
| `verify-refinement --spec <design.cir> --crate-dir <dir> [--solver auto\|z3\|cvc5]` | Track B Stage 4 代码对设计 stuttering refinement（`O1 + O2 + O3 + SMT`） |
| `mcp-schema` | 输出 `concir-mcp-manifest/2` JSON 清单供 `ConcPlanVerify` 集成 |

## 4. 四层修复路由与需求保持不变量

- **Loop 0 (`Loop0Auto`)**：确定性 ABBA 锁序环修复。
- **Loop 1 (`Loop1LocalCode`)**：`O1`、`O3`、`lock_across_await`、`toctou_split`、`DomainInvariantFail(ExitKind)`、`SoundnessBoundaryIncomplete`（冻结协议骨架与规约，只允许修补 `@hole` 或局部函数）。
- **Loop 2 (`Loop2DesignEscalation`)**：代码与设计同步行为失配（`RefinementSyncMismatch` / 协议死锁）——严禁在 Rust 层硬打锁补丁，升级回 `.cir` 设计层。
- **Loop 3 (`Loop3UserReqClarification`)**：需求自身冲突，交由用户确认。
- **三值健全性**：`SoundnessBoundary.complete == false`（如 `unsafe`、裸指针、`static mut`、`extern`、动态锁集合）或对活性/精化性质存在 `OverApprox` 时，`concir` 返回退出码 `3` (`UNKNOWN`)，永不误报 `PASS`。

## 5. 示例文件

[examples/](file:///E:/local-repos/ConcIR/examples) 包含 8 个 `.cir` 示例（6 个完整自包含并发标杆 + Track A 合约 + 异步流水线）。6 个完整标杆均同时内嵌 `spec` + `design` + `glue` + `verify`，平均 **67.7 行 / 1.8 KB**。

## 6. 测试与验证命令

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```
