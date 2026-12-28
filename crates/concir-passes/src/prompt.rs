//! Agent Implementation Prompt & Contract emitter (`concir-agent-prompt/1`).
//!
//! Replaces template-based Rust skeleton generation with a compact, verified
//! implementation contract that guides an LLM or coding agent to write
//! idiomatic `#![forbid(unsafe_code)]` Rust and close the verification loop via
//! `concir verify-refinement`, `concir analyze-crate`, and `concir advise`.

use std::collections::BTreeSet;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use concir_core::interfaces::VerifiableObligationInterface;
use concir_core::ty::Type;
use concir_dialects::conc::{
    AwaitTarget, Block, DesignDecl, FnBody, HoleEffectKind, HoleSpec, LetInit, LockMode,
    ResourceDecl, ResourceKind, SelectArm, Stmt,
};
use concir_dialects::req::SpecDecl;
use concir_dialects::spec::VerifyBlock;
use concir_dialects::ConcUnit;
use serde::{Deserialize, Serialize};

/// Wire schema version for emitted Agent Implementation Prompt contracts.
pub const PROMPT_SCHEMA: &str = "concir-agent-prompt/1";

/// Shared synchronization or state resource required by the design.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptResource {
    pub name: String,
    pub kind: String,
    pub detail: String,
    pub is_async: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque_fields: Vec<String>,
}

/// Required nesting order edge between two locks (`outer` must be acquired before `inner`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct PromptLockEdge {
    pub outer: String,
    pub inner: String,
}

/// Sequential implementation hole (`@hole`) that may optionally be annotated in Rust.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptHole {
    pub id: String,
    pub desc: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effects: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emit: Option<String>,
}

/// Concurrent task or entry contract derived from a `task` / `entry` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptTask {
    pub name: String,
    pub is_async: bool,
    pub is_entry: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound: Option<usize>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<PromptHole>,
}

/// Helper function contract derived from a `fn` declaration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptFunction {
    pub name: String,
    pub is_async: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returns: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_locks: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sync_actions: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub milestones: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holes: Vec<PromptHole>,
}

/// Verification obligation carried over from `spec`, `design`, or top-level `verify` blocks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptObligation {
    pub source: String,
    pub id: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req_ids: Vec<String>,
    pub explanation: String,
}

/// Structured implementation contract and rendered Markdown prompt for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentImplementationPrompt {
    pub schema: String,
    pub design: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refines: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crate_dir: Option<String>,
    pub resources: Vec<PromptResource>,
    pub lock_order: Vec<PromptLockEdge>,
    pub glues: Vec<String>,
    pub tasks: Vec<PromptTask>,
    pub functions: Vec<PromptFunction>,
    pub obligations: Vec<PromptObligation>,
    pub safety_rules: Vec<String>,
    pub verification_commands: Vec<String>,
    pub markdown: String,
}

/// Build an [`AgentImplementationPrompt`] from the first `design` in `unit`.
pub fn emit_agent_prompt(
    unit: &ConcUnit,
    spec_path: Option<&str>,
    crate_dir: Option<&str>,
) -> Result<AgentImplementationPrompt, String> {
    let design = unit
        .designs
        .first()
        .ok_or_else(|| "no design block found in compilation unit".to_string())?;
    let refines = design.refines.as_ref().map(|p| p.join("::"));
    let refined_spec = refines.as_deref().and_then(|target| {
        let tail = target.rsplit("::").next().unwrap_or(target);
        unit.specs
            .iter()
            .find(|s| s.name == target || s.name == tail)
    });

    let resources: Vec<PromptResource> = design.resources.iter().map(summarize_resource).collect();
    let glues: Vec<String> = design.glues.iter().map(|g| g.expr.to_string()).collect();

    let mut lock_edges: BTreeSet<PromptLockEdge> = BTreeSet::new();
    let mut tasks = Vec::with_capacity(design.tasks.len());
    for task in &design.tasks {
        let mut collector = BlockCollector::default();
        collector.visit_block(&task.body, &mut Vec::new());
        lock_edges.extend(collector.lock_edges);
        tasks.push(PromptTask {
            name: task.name.clone(),
            is_async: task.is_async,
            is_entry: task.is_entry,
            bound: task.bound,
            sync_actions: collector.sync_actions,
            milestones: collector.milestones,
            holes: collector.holes,
        });
    }

    let mut functions = Vec::with_capacity(design.functions.len());
    for func in &design.functions {
        let mut collector = BlockCollector::default();
        let mut lock_stack = func.requires_locks.clone();
        match &func.body {
            FnBody::Block(block) => collector.visit_block(block, &mut lock_stack),
            FnBody::Hole(hole) => collector.record_hole(hole, &mut lock_stack),
        }
        lock_edges.extend(collector.lock_edges);
        functions.push(PromptFunction {
            name: func.name.clone(),
            is_async: func.is_async,
            params: func
                .params
                .iter()
                .map(|p| format!("{}: {}", p.name, p.ty))
                .collect(),
            returns: func.returns.as_ref().map(ToString::to_string),
            requires_locks: func.requires_locks.clone(),
            sync_actions: collector.sync_actions,
            milestones: collector.milestones,
            holes: collector.holes,
        });
    }

    let mut obligations = Vec::new();
    if let Some(spec) = refined_spec {
        collect_obligations(&format!("spec:{}", spec.name), &spec.verifies, &mut obligations);
    }
    collect_obligations(
        &format!("design:{}", design.name),
        &design.verifies,
        &mut obligations,
    );
    collect_obligations("unit", &unit.verifies, &mut obligations);

    let lock_order: Vec<PromptLockEdge> = lock_edges.into_iter().collect();
    let safety_rules = build_safety_rules(&lock_order);
    let verification_commands = build_verification_commands(spec_path, crate_dir);

    let mut prompt = AgentImplementationPrompt {
        schema: PROMPT_SCHEMA.to_string(),
        design: design.name.clone(),
        refines,
        spec_path: spec_path.map(ToString::to_string),
        crate_dir: crate_dir.map(ToString::to_string),
        resources,
        lock_order,
        glues,
        tasks,
        functions,
        obligations,
        safety_rules,
        verification_commands,
        markdown: String::new(),
    };
    prompt.markdown = render_prompt_markdown(&prompt, design, refined_spec);
    Ok(prompt)
}

/// Write prompt artifacts to disk.
///
/// - Paths ending in `.md` write rendered Markdown only.
/// - Paths ending in `.json` write pretty-printed contract JSON only.
/// - Any other path is treated as a directory receiving `AGENT_PROMPT.md` and `contract.json`.
pub fn write_prompt_artifacts(
    prompt: &AgentImplementationPrompt,
    out: &Path,
) -> std::io::Result<Vec<PathBuf>> {
    if out.is_dir() {
        fs::create_dir_all(out)?;
        let md_path = out.join("AGENT_PROMPT.md");
        let json_path = out.join("contract.json");
        let json = serde_json::to_string_pretty(prompt)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&md_path, &prompt.markdown)?;
        fs::write(&json_path, format!("{json}\n"))?;
        return Ok(vec![md_path, json_path]);
    }
    let ext = out
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    match ext.as_deref() {
        Some("md") => {
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(out, &prompt.markdown)?;
            Ok(vec![out.to_path_buf()])
        }
        Some("json") => {
            if let Some(parent) = out.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            let json = serde_json::to_string_pretty(prompt)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            fs::write(out, format!("{json}\n"))?;
            Ok(vec![out.to_path_buf()])
        }
        _ => {
            fs::create_dir_all(out)?;
            let md_path = out.join("AGENT_PROMPT.md");
            let json_path = out.join("contract.json");
            let json = serde_json::to_string_pretty(prompt)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
            fs::write(&md_path, &prompt.markdown)?;
            fs::write(&json_path, format!("{json}\n"))?;
            Ok(vec![md_path, json_path])
        }
    }
}

fn collect_opaque_notes(path: &str, ty: &Type, out: &mut Vec<String>) {
    match ty {
        Type::Opaque { description } => out.push(format!("{path}: {description}")),
        Type::Struct { fields } => {
            for (fname, fty) in fields {
                collect_opaque_notes(&format!("{path}.{fname}"), fty, out);
            }
        }
        Type::Array { elem, .. } => collect_opaque_notes(&format!("{path}[]"), elem, out),
        _ => {}
    }
}

fn summarize_resource(res: &ResourceDecl) -> PromptResource {
    let mut opaque_fields = Vec::new();
    let (kind, detail, is_async) = match &res.kind {
        ResourceKind::Mutex { is_async, fields } => {
            let parts = summarize_fields(fields, &mut opaque_fields);
            ("mutex".to_string(), parts, *is_async)
        }
        ResourceKind::RwLock { is_async, fields } => {
            let parts = summarize_fields(fields, &mut opaque_fields);
            ("rwlock".to_string(), parts, *is_async)
        }
        ResourceKind::Condvar { on_lock } => (
            "condvar".to_string(),
            format!("on {}", on_lock.join("::")),
            false,
        ),
        ResourceKind::Channel { elem_ty, capacity } => {
            collect_opaque_notes(&res.name, elem_ty, &mut opaque_fields);
            (
                "channel".to_string(),
                format!("{elem_ty}[{capacity}]"),
                false,
            )
        }
        ResourceKind::Semaphore { permits } => (
            "semaphore".to_string(),
            format!("permits={permits}"),
            false,
        ),
        ResourceKind::Atomic { ty, init } => {
            collect_opaque_notes(&res.name, ty, &mut opaque_fields);
            ("atomic".to_string(), format!("{ty} = {init}"), false)
        }
        ResourceKind::Var { ty, init } => {
            collect_opaque_notes(&res.name, ty, &mut opaque_fields);
            ("var".to_string(), format!("{ty} = {init}"), false)
        }
    };
    PromptResource {
        name: res.name.clone(),
        kind,
        detail,
        is_async,
        opaque_fields,
    }
}

fn summarize_fields(
    fields: &[concir_dialects::conc::FieldInit],
    opaque_fields: &mut Vec<String>,
) -> String {
    let mut parts = Vec::with_capacity(fields.len());
    for f in fields {
        collect_opaque_notes(&f.name, &f.ty, opaque_fields);
        match &f.init {
            Some(init) => parts.push(format!("{}: {} = {init}", f.name, f.ty)),
            None => parts.push(format!("{}: {}", f.name, f.ty)),
        }
    }
    parts.join(", ")
}

#[derive(Default)]
struct BlockCollector {
    lock_edges: BTreeSet<PromptLockEdge>,
    sync_actions: Vec<String>,
    milestones: Vec<String>,
    holes: Vec<PromptHole>,
}

impl BlockCollector {
    fn push_sync(&mut self, action: String) {
        if !self.sync_actions.contains(&action) {
            self.sync_actions.push(action);
        }
    }

    fn push_milestone(&mut self, ms: String) {
        if !self.milestones.contains(&ms) {
            self.milestones.push(ms);
        }
    }

    fn record_hole(&mut self, hole: &HoleSpec, lock_stack: &mut Vec<String>) {
        let effects = hole
            .effects
            .iter()
            .map(|e| {
                let kind = match e.kind {
                    HoleEffectKind::Reads => "reads",
                    HoleEffectKind::Writes => "writes",
                };
                format!("{kind}({})", e.target)
            })
            .collect();
        self.holes.push(PromptHole {
            id: hole.id.clone(),
            desc: hole.desc.clone(),
            effects,
            emit: hole.emit.clone(),
        });
        if let Some(ms) = &hole.emit {
            self.push_milestone(ms.clone());
        }
        if let Some(body) = &hole.modeled_body {
            self.visit_block(body, lock_stack);
        }
    }

    fn visit_block(&mut self, block: &Block, lock_stack: &mut Vec<String>) {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Lock {
                    mode,
                    resource,
                    body,
                    ..
                } => {
                    let target = resource.join("::");
                    let op = match mode {
                        LockMode::Mutex => "lock",
                        LockMode::RwRead => "read",
                        LockMode::RwWrite => "write",
                    };
                    self.push_sync(format!("{op}({target})"));
                    for outer in lock_stack.iter() {
                        if outer != &target {
                            self.lock_edges.insert(PromptLockEdge {
                                outer: outer.clone(),
                                inner: target.clone(),
                            });
                        }
                    }
                    lock_stack.push(target);
                    self.visit_block(body, lock_stack);
                    lock_stack.pop();
                }
                Stmt::Unlock { guard, .. } => {
                    self.push_sync(format!("unlock({guard})"));
                }
                Stmt::WaitWhile {
                    condvar, body, ..
                } => {
                    self.push_sync(format!("wait({condvar})"));
                    if let Some(b) = body {
                        self.visit_block(b, lock_stack);
                    }
                }
                Stmt::Notify { condvar, all, .. } => {
                    let op = if *all { "notify_all" } else { "notify" };
                    self.push_sync(format!("{op}({condvar})"));
                }
                Stmt::SemOp {
                    resource, acquire, ..
                } => {
                    let op = if *acquire { "acquire" } else { "release" };
                    self.push_sync(format!("{op}({resource})"));
                }
                Stmt::Send { channel, .. } => {
                    self.push_sync(format!("send({channel})"));
                }
                Stmt::AtomicStore { resource, .. } => {
                    self.push_sync(format!("atomic_store({resource})"));
                }
                Stmt::Let { init, .. } => match init {
                    LetInit::Recv { channel } => self.push_sync(format!("recv({channel})")),
                    LetInit::AtomicLoad { resource, .. } => {
                        self.push_sync(format!("atomic_load({resource})"))
                    }
                    LetInit::AtomicCas { resource, .. } => {
                        self.push_sync(format!("atomic_cas({resource})"))
                    }
                    LetInit::Spawn { func, .. } => {
                        self.push_sync(format!("spawn({})", func.join("::")))
                    }
                    LetInit::Expr(_) | LetInit::Call { .. } => {}
                },
                Stmt::If {
                    then_body,
                    else_body,
                    ..
                } => {
                    self.visit_block(then_body, lock_stack);
                    if let Some(eb) = else_body {
                        self.visit_block(eb, lock_stack);
                    }
                }
                Stmt::While { body, .. } => self.visit_block(body, lock_stack),
                Stmt::Match { arms, .. } => {
                    for arm in arms {
                        self.visit_block(&arm.body, lock_stack);
                    }
                }
                Stmt::Select { arms, .. } => {
                    for arm in arms {
                        match arm {
                            SelectArm::Recv { channel, body, .. } => {
                                self.push_sync(format!("recv({channel})"));
                                self.visit_block(body, lock_stack);
                            }
                            SelectArm::Wait { condvar, body, .. } => {
                                self.push_sync(format!("wait({condvar})"));
                                self.visit_block(body, lock_stack);
                            }
                            SelectArm::Acquire {
                                semaphore, body, ..
                            } => {
                                self.push_sync(format!("acquire({semaphore})"));
                                self.visit_block(body, lock_stack);
                            }
                            SelectArm::Default { body, .. } => {
                                self.visit_block(body, lock_stack);
                            }
                        }
                    }
                }
                Stmt::Scope { tasks, .. } => {
                    self.push_sync(format!("scope({})", tasks.join(", ")));
                }
                Stmt::Join { handle, .. } => {
                    self.push_sync(format!("join({handle})"));
                }
                Stmt::Await { target, .. } => match target {
                    AwaitTarget::Handle(h) => self.push_sync(format!("await({h})")),
                    AwaitTarget::Call { func, .. } => {
                        self.push_sync(format!("await({})", func.join("::")))
                    }
                },
                Stmt::Hole(hole) => self.record_hole(hole, lock_stack),
                Stmt::Emit { milestone, .. } => self.push_milestone(milestone.clone()),
                Stmt::Assign { .. } | Stmt::CallStmt { .. } | Stmt::Return { .. } => {}
            }
        }
    }
}

fn collect_obligations(source: &str, blocks: &[VerifyBlock], out: &mut Vec<PromptObligation>) {
    for block in blocks {
        for rule in &block.rules {
            let req_ids = rule
                .req_tags()
                .into_iter()
                .map(ToString::to_string)
                .collect();
            out.push(PromptObligation {
                source: source.to_string(),
                id: rule.obligation_id().to_string(),
                kind: rule.kind.variant_name().to_string(),
                req_ids,
                explanation: rule.explain_nl(),
            });
        }
    }
}

fn build_safety_rules(lock_order: &[PromptLockEdge]) -> Vec<String> {
    let mut rules = vec![
        "Add `#![forbid(unsafe_code)]` at the crate root and avoid raw pointers or dynamic lock collections (`Vec<Mutex<_>>`, `HashMap<_, Mutex<_>>`).".to_string(),
        "Keep every shared mutable field owned inside its declared `std::sync` / `tokio::sync` lock guard to prevent unguarded interior mutability (`O3`).".to_string(),
        "Never hold a blocking lock guard across `.await`, and never split a check-then-act invariant across separate lock acquisitions (`TOCTOU`).".to_string(),
        "Align public container and entry names with `concir-mir` extraction: define `struct Shared` (with `Shared::new()`), pass `Arc<Shared>`, name concurrent tasks `task_<name>` (and entry `task_main`), and spawn bounded worker counts via `std::thread::scope`.".to_string(),
        "Optional scoped verification: wrap pure sequential domain logic inside `// @hole_begin(<id>: <desc>) .. // @hole_end(<id>)` with zero sync/async calls inside (`O1`).".to_string(),
    ];
    if !lock_order.is_empty() {
        let edges = lock_order
            .iter()
            .map(|e| format!("{} -> {}", e.outer, e.inner))
            .collect::<Vec<_>>()
            .join(", ");
        rules.insert(
            1,
            format!("Strictly preserve the acyclic lock acquisition order across every path: {edges}."),
        );
    }
    rules
}

fn quote_cli_arg(arg: &str) -> String {
    if arg.chars().any(char::is_whitespace) {
        format!("\"{arg}\"")
    } else {
        arg.to_string()
    }
}

fn build_verification_commands(spec_path: Option<&str>, crate_dir: Option<&str>) -> Vec<String> {
    let spec = quote_cli_arg(spec_path.unwrap_or("<spec.cir>"));
    let krate = quote_cli_arg(crate_dir.unwrap_or("<crate_dir>"));
    vec![
        format!("concir verify-refinement --spec {spec} --crate-dir {krate} --solver auto"),
        format!("concir analyze-crate {krate} --contract {spec} --require-init --solver auto"),
        format!("concir advise <report.json> --baseline {spec} --format markdown"),
    ]
}

fn render_prompt_markdown(
    prompt: &AgentImplementationPrompt,
    _design: &DesignDecl,
    refined_spec: Option<&SpecDecl>,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Implementation Contract: `{}`", prompt.design);
    let _ = writeln!(out);
    if let Some(refines) = &prompt.refines {
        let _ = writeln!(out, "- **Refines**: `{refines}`");
    }
    let _ = writeln!(out, "- **Schema**: `{}`", prompt.schema);
    if let Some(spec) = &prompt.spec_path {
        let _ = writeln!(out, "- **Specification**: `{spec}`");
    }
    if let Some(krate) = &prompt.crate_dir {
        let _ = writeln!(out, "- **Target Crate**: `{krate}`");
    }
    let _ = writeln!(out);
    out.push_str(
        "Write idiomatic, compilable Rust implementing this verified concurrency contract. \
         ConcIR does not generate skeleton code; you own the implementation structure as long \
         as it preserves every resource boundary, lock order, synchronization step, milestone, \
         and invariant below.\n\n",
    );

    out.push_str("## 1. Shared Resources\n\n");
    if prompt.resources.is_empty() {
        out.push_str("No shared resources declared.\n\n");
    } else {
        out.push_str("| Name | Kind | Async | Modeled Shape |\n");
        out.push_str("| :--- | :--- | :---: | :--- |\n");
        for r in &prompt.resources {
            let _ = writeln!(
                out,
                "| `{}` | `{}` | {} | `{}` |",
                r.name,
                r.kind,
                if r.is_async { "yes" } else { "no" },
                r.detail
            );
        }
        let opaque: Vec<&str> = prompt
            .resources
            .iter()
            .flat_map(|r| r.opaque_fields.iter().map(String::as_str))
            .collect();
        if !opaque.is_empty() {
            out.push_str("\n### Domain Data Notes (`opaque` Fields)\n\n");
            out.push_str(
                "Choose idiomatic Rust types for these sequential domain fields (they are abstracted out of model checking):\n",
            );
            for note in opaque {
                let _ = writeln!(out, "- {note}");
            }
        }
        out.push('\n');
    }

    out.push_str("## 2. Required Lock Order\n\n");
    if prompt.lock_order.is_empty() {
        out.push_str("No nested lock acquisitions required.\n\n");
    } else {
        for edge in &prompt.lock_order {
            let _ = writeln!(out, "- Acquire `{}` before `{}`", edge.outer, edge.inner);
        }
        out.push('\n');
    }

    if !prompt.glues.is_empty() {
        out.push_str("## 3. State Gluing Invariants\n\n");
        for glue in &prompt.glues {
            let _ = writeln!(out, "- `{glue}`");
        }
        out.push('\n');
    }

    out.push_str("## 4. Tasks & Synchronization Protocol\n\n");
    for task in &prompt.tasks {
        let mut tags = Vec::new();
        if task.is_entry {
            tags.push("entry".to_string());
        }
        if task.is_async {
            tags.push("async".to_string());
        }
        if let Some(bound) = task.bound {
            tags.push(format!("bound={bound}"));
        }
        let suffix = if tags.is_empty() {
            String::new()
        } else {
            format!(" ({})", tags.join(", "))
        };
        let heading = if task.name.starts_with("task_") {
            task.name.clone()
        } else {
            format!("task_{}", task.name)
        };
        let _ = writeln!(out, "### `{heading}`{suffix}");
        if !task.sync_actions.is_empty() {
            let _ = writeln!(out, "- Sync actions: `{}`", task.sync_actions.join("`, `"));
        }
        if !task.milestones.is_empty() {
            let _ = writeln!(out, "- Milestones: `{}`", task.milestones.join("`, `"));
        }
        for hole in &task.holes {
            render_hole_bullet(&mut out, hole);
        }
        out.push('\n');
    }

    if !prompt.functions.is_empty() {
        out.push_str("## 5. Helper Functions\n\n");
        for func in &prompt.functions {
            let async_kw = if func.is_async { "async " } else { "" };
            let ret = func
                .returns
                .as_deref()
                .map(|r| format!(" -> {r}"))
                .unwrap_or_default();
            let _ = writeln!(
                out,
                "### `{async_kw}fn {}({}){ret}`",
                func.name,
                func.params.join(", ")
            );
            if !func.requires_locks.is_empty() {
                let _ = writeln!(
                    out,
                    "- Requires locks held: `{}`",
                    func.requires_locks.join("`, `")
                );
            }
            if !func.sync_actions.is_empty() {
                let _ = writeln!(
                    out,
                    "- Sync actions: `{}`",
                    func.sync_actions.join("`, `")
                );
            }
            if !func.milestones.is_empty() {
                let _ = writeln!(out, "- Milestones: `{}`", func.milestones.join("`, `"));
            }
            for hole in &func.holes {
                render_hole_bullet(&mut out, hole);
            }
            out.push('\n');
        }
    }

    out.push_str("## 6. Verification Obligations\n\n");
    if let Some(spec) = refined_spec
        && !spec.milestones.is_empty()
    {
        let names = spec
            .milestones
            .iter()
            .map(|m| m.name.as_str())
            .collect::<Vec<_>>()
            .join("`, `");
        let _ = writeln!(out, "Observable spec milestones: `{names}`.\n");
    }
    if prompt.obligations.is_empty() {
        out.push_str("No verification obligations declared.\n\n");
    } else {
        for ob in &prompt.obligations {
            let req = if ob.req_ids.is_empty() {
                String::new()
            } else {
                format!(" [{}]", ob.req_ids.join(", "))
            };
            let _ = writeln!(
                out,
                "- `{}` (`{}` from `{}`){req}: {}",
                ob.id, ob.kind, ob.source, ob.explanation
            );
        }
        out.push('\n');
    }

    out.push_str("## 7. Rust Safety & MIR Alignment Rules\n\n");
    for rule in &prompt.safety_rules {
        let _ = writeln!(out, "- {rule}");
    }
    out.push('\n');

    out.push_str("## 8. Self-Check & Repair Loop\n\n");
    out.push_str("Run these commands after writing the crate and iterate on any reported `RepairAdvice`:\n\n");
    out.push_str("```bash\n");
    for cmd in &prompt.verification_commands {
        let _ = writeln!(out, "{cmd}");
    }
    out.push_str("```\n");
    out
}

fn render_hole_bullet(out: &mut String, hole: &PromptHole) {
    let eff = if hole.effects.is_empty() {
        String::new()
    } else {
        format!(" [{}]", hole.effects.join(", "))
    };
    let emit = hole
        .emit
        .as_deref()
        .map(|m| format!(" -> emits `{m}`"))
        .unwrap_or_default();
    let _ = writeln!(
        out,
        "- Optional region `@hole {}`: {}{eff}{emit}",
        hole.id, hole.desc
    );
}
