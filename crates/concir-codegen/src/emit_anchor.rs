//! Anchor Safe Rust emitter (`#![forbid(unsafe_code)]`, `Guarded_<lock>`, `TypeHole_*`,
//! `@fn_begin`, `@hole_begin`, and `provenance_map.json`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::fs;
use std::path::Path;

use concir_core::expr::{BinaryOp, CoreExpr, Literal, UnaryOp};
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_dialects::conc::{
    Block, DesignDecl, FnBody, LetInit, LockMode, MemoryOrder, ResourceKind, SelectArm, Stmt,
};
use serde::{Deserialize, Serialize};

pub const PROVENANCE_SCHEMA: &str = "concir-provenance/2";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceEntry {
    pub anchor_id: String,
    pub kind: String,
    pub name: String,
    #[serde(default)]
    pub loc: Location,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub req_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvenanceMap {
    pub schema: String,
    pub design: String,
    pub entries: Vec<ProvenanceEntry>,
}

/// In-memory generated Safe Rust Cargo crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedCrate {
    pub crate_name: String,
    pub files: BTreeMap<String, String>,
    pub provenance: ProvenanceMap,
}

fn san(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect::<String>()
        .to_ascii_lowercase()
}

fn rust_type(ty: &Type, hole_name: Option<&str>) -> String {
    match ty {
        Type::Unit => "()".into(),
        Type::Bool => "bool".into(),
        Type::Int | Type::BoundedInt { .. } => "i64".into(),
        Type::Opaque { .. } => hole_name
            .map(|h| format!("domain::{h}"))
            .unwrap_or_else(|| "()".into()),
        Type::Array { elem, len } => format!("[{}; {len}]", rust_type(elem, None)),
        _ => "i64".into(),
    }
}

fn rust_default(ty: &Type, hole_name: Option<&str>) -> String {
    match ty {
        Type::Unit => "()".into(),
        Type::Bool => "false".into(),
        Type::Int | Type::BoundedInt { .. } => "0".into(),
        Type::Opaque { .. } => hole_name
            .map(|h| format!("domain::{h}::default()"))
            .unwrap_or_else(|| "()".into()),
        _ => "0".into(),
    }
}

fn render_expr(expr: &CoreExpr, guards: &BTreeMap<String, String>, shared_atomics: &BTreeSet<String>) -> String {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => b.to_string(),
        CoreExpr::Lit(Literal::Int(n)) => n.to_string(),
        CoreExpr::Lit(Literal::Str(s)) => format!("{s:?}.to_string()"),
        CoreExpr::Ident(n) => {
            if shared_atomics.contains(n) {
                format!("shared.{}.load(std::sync::atomic::Ordering::SeqCst)", san(n))
            } else {
                san(n)
            }
        }
        CoreExpr::Path(segs) => segs.join("::"),
        CoreExpr::Field { base, field } => {
            if let CoreExpr::Ident(root) = base.as_ref()
                && let Some(gvar) = guards.get(root)
            {
                return format!("{gvar}.{}", san(field));
            }
            format!("{}.{}", render_expr(base, guards, shared_atomics), san(field))
        }
        CoreExpr::Unary { op, operand } => {
            let sym = match op {
                UnaryOp::Neg => "-",
                UnaryOp::Not => "!",
            };
            format!("({sym}{})", render_expr(operand, guards, shared_atomics))
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let l = render_expr(lhs, guards, shared_atomics);
            let r = render_expr(rhs, guards, shared_atomics);
            match op {
                BinaryOp::CheckedAdd => format!("({l}).checked_add({r}).expect(\"overflow\")"),
                BinaryOp::CheckedSub => format!("({l}).checked_sub({r}).expect(\"underflow\")"),
                BinaryOp::SaturatingAdd => format!("({l}).saturating_add({r})"),
                BinaryOp::SaturatingSub => format!("({l}).saturating_sub({r})"),
                _ => format!("({l} {} {r})", op.symbol()),
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "if {} {{ {} }} else {{ {} }}",
            render_expr(cond, guards, shared_atomics),
            render_expr(then_br, guards, shared_atomics),
            render_expr(else_br, guards, shared_atomics)
        ),
        _ => "0".into(),
    }
}

fn rust_ord(ord: Option<MemoryOrder>, is_failure: bool) -> &'static str {
    let o = ord.unwrap_or(MemoryOrder::SeqCst);
    match (o, is_failure) {
        (MemoryOrder::AcqRel, true) => "std::sync::atomic::Ordering::Acquire",
        (MemoryOrder::Release, true) => "std::sync::atomic::Ordering::Relaxed",
        (MemoryOrder::Relaxed, _) => "std::sync::atomic::Ordering::Relaxed",
        (MemoryOrder::Acquire, _) => "std::sync::atomic::Ordering::Acquire",
        (MemoryOrder::Release, _) => "std::sync::atomic::Ordering::Release",
        (MemoryOrder::AcqRel, false) => "std::sync::atomic::Ordering::AcqRel",
        (MemoryOrder::SeqCst, _) => "std::sync::atomic::Ordering::SeqCst",
    }
}

/// Generate a complete, zero-dependency, `#![forbid(unsafe_code)]` Anchor Safe Rust crate.
pub fn emit_anchor_crate(design: &DesignDecl) -> GeneratedCrate {
    let crate_name = san(&design.name);
    let mut files = BTreeMap::new();
    let mut entries = Vec::new();

    let mut domain_holes: Vec<(String, String)> = Vec::new();
    let mut has_semaphore = false;
    let mut cv_locks: BTreeMap<String, String> = BTreeMap::new();
    let mut shared_atomics: BTreeSet<String> = BTreeSet::new();
    let mut task_bounds: BTreeMap<String, usize> = BTreeMap::new();

    for t in &design.tasks {
        if !t.is_entry {
            task_bounds.insert(t.name.clone(), t.bound.unwrap_or(1));
        }
    }

    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                for f in fields {
                    if let Type::Opaque { description } = &f.ty {
                        let ty_name = format!("TypeHole_{}_{}", san(&res.name), san(&f.name));
                        domain_holes.push((ty_name, description.clone()));
                    }
                }
            }
            ResourceKind::Semaphore { .. } => has_semaphore = true,
            ResourceKind::Condvar { on_lock } => {
                cv_locks.insert(res.name.clone(), on_lock.join("::"));
            }
            ResourceKind::Atomic { .. } => {
                shared_atomics.insert(res.name.clone());
            }
            _ => {}
        }
    }

    let cargo_toml = format!(
        "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n"
    );
    files.insert("Cargo.toml".into(), cargo_toml);

    if !domain_holes.is_empty() {
        let mut dom = String::from("//! Domain TypeHole placeholders generated from `opaque(...)` fields.\n\n");
        for (name, desc) in &domain_holes {
            let _ = writeln!(dom, "/// TypeHole: {desc}");
            let _ = writeln!(dom, "#[derive(Debug, Clone, Default)]");
            let _ = writeln!(dom, "#[allow(non_camel_case_types)]");
            let _ = writeln!(dom, "pub struct {name};\n");
            entries.push(ProvenanceEntry {
                anchor_id: name.clone(),
                kind: "type_hole".into(),
                name: name.clone(),
                loc: Location::Unknown,
                req_ids: Vec::new(),
            });
        }
        files.insert("src/domain.rs".into(), dom);
    }

    let mut lib = String::new();
    lib.push_str("#![forbid(unsafe_code)]\n");
    lib.push_str("#![allow(dead_code, unused_variables, unused_mut, non_camel_case_types, clippy::all)]\n\n");
    if !domain_holes.is_empty() {
        lib.push_str("pub mod domain;\n\n");
    }

    if has_semaphore {
        lib.push_str(
            "pub struct CountingSemaphore {\n    state: std::sync::Mutex<usize>,\n    cv: std::sync::Condvar,\n}\n\n\
             impl CountingSemaphore {\n    pub fn new(permits: usize) -> Self {\n        Self { state: std::sync::Mutex::new(permits), cv: std::sync::Condvar::new() }\n    }\n    \
             pub fn acquire(&self, n: usize) {\n        let mut g = self.state.lock().unwrap();\n        g = self.cv.wait_while(g, |p| *p < n).unwrap();\n        *g -= n;\n    }\n    \
             pub fn release(&self, n: usize) {\n        let mut g = self.state.lock().unwrap();\n        *g += n;\n        self.cv.notify_all();\n    }\n}\n\n",
        );
    }

    // Emit Guarded_<lock> structs.
    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                let sname = format!("Guarded_{}", san(&res.name));
                let _ = writeln!(lib, "#[derive(Debug, Clone)]");
                let _ = writeln!(lib, "pub struct {sname} {{");
                for f in fields {
                    let hname = matches!(f.ty, Type::Opaque { .. })
                        .then(|| format!("TypeHole_{}_{}", san(&res.name), san(&f.name)));
                    let _ = writeln!(lib, "    pub {}: {},", san(&f.name), rust_type(&f.ty, hname.as_deref()));
                }
                lib.push_str("}\n\n");
            }
            _ => {}
        }
    }

    // Emit Shared struct + new().
    lib.push_str("pub struct Shared {\n");
    for res in &design.resources {
        let fname = san(&res.name);
        match &res.kind {
            ResourceKind::Mutex { .. } => {
                let _ = writeln!(lib, "    pub {fname}: std::sync::Mutex<Guarded_{fname}>,");
            }
            ResourceKind::RwLock { .. } => {
                let _ = writeln!(lib, "    pub {fname}: std::sync::RwLock<Guarded_{fname}>,");
            }
            ResourceKind::Condvar { .. } => {
                let _ = writeln!(lib, "    pub {fname}: std::sync::Condvar,");
            }
            ResourceKind::Channel { .. } => {
                let _ = writeln!(lib, "    pub {fname}_tx: std::sync::mpsc::SyncSender<i64>,");
                let _ = writeln!(lib, "    pub {fname}_rx: std::sync::Mutex<std::sync::mpsc::Receiver<i64>>,");
            }
            ResourceKind::Semaphore { .. } => {
                let _ = writeln!(lib, "    pub {fname}: CountingSemaphore,");
            }
            ResourceKind::Atomic { ty, .. } => {
                let aty = if ty.is_bool() {
                    "std::sync::atomic::AtomicBool"
                } else {
                    "std::sync::atomic::AtomicI64"
                };
                let _ = writeln!(lib, "    pub {fname}: {aty},");
            }
            ResourceKind::Var { ty, .. } => {
                let _ = writeln!(lib, "    pub {fname}: std::sync::Mutex<{}>,", rust_type(ty, None));
            }
        }
    }
    lib.push_str("}\n\nimpl Default for Shared {\n    fn default() -> Self { Self::new() }\n}\n\n");
    lib.push_str("impl Shared {\n    pub fn new() -> Self {\n");
    for res in &design.resources {
        if let ResourceKind::Channel { capacity, .. } = &res.kind {
            let fname = san(&res.name);
            let cap = (*capacity).max(1);
            let _ = writeln!(
                lib,
                "        let ({fname}_tx, {fname}_rx_inner) = std::sync::mpsc::sync_channel({cap});"
            );
        }
    }
    lib.push_str("        Self {\n");
    let empty_map = BTreeMap::new();
    let empty_set = BTreeSet::new();
    for res in &design.resources {
        let fname = san(&res.name);
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                let wrapper = if matches!(res.kind, ResourceKind::Mutex { .. }) {
                    "std::sync::Mutex"
                } else {
                    "std::sync::RwLock"
                };
                let _ = writeln!(lib, "            {fname}: {wrapper}::new(Guarded_{fname} {{");
                for f in fields {
                    let hname = matches!(f.ty, Type::Opaque { .. })
                        .then(|| format!("TypeHole_{}_{}", san(&res.name), san(&f.name)));
                    let init = f
                        .init
                        .as_ref()
                        .map(|e| render_expr(e, &empty_map, &empty_set))
                        .unwrap_or_else(|| rust_default(&f.ty, hname.as_deref()));
                    let _ = writeln!(lib, "                {}: {init},", san(&f.name));
                }
                lib.push_str("            }),\n");
            }
            ResourceKind::Condvar { .. } => {
                let _ = writeln!(lib, "            {fname}: std::sync::Condvar::new(),");
            }
            ResourceKind::Channel { .. } => {
                let _ = writeln!(lib, "            {fname}_tx,");
                let _ = writeln!(lib, "            {fname}_rx: std::sync::Mutex::new({fname}_rx_inner),");
            }
            ResourceKind::Semaphore { permits } => {
                let _ = writeln!(lib, "            {fname}: CountingSemaphore::new({permits}),");
            }
            ResourceKind::Atomic { ty, init } => {
                let aty = if ty.is_bool() {
                    "std::sync::atomic::AtomicBool"
                } else {
                    "std::sync::atomic::AtomicI64"
                };
                let _ = writeln!(
                    lib,
                    "            {fname}: {aty}::new({}),",
                    render_expr(init, &empty_map, &empty_set)
                );
            }
            ResourceKind::Var { init, .. } => {
                let _ = writeln!(
                    lib,
                    "            {fname}: std::sync::Mutex::new({}),",
                    render_expr(init, &empty_map, &empty_set)
                );
            }
        }
    }
    lib.push_str("        }\n    }\n}\n\n");

    // Emit tasks & entry.
    for task in &design.tasks {
        let fn_name = format!("task_{}", san(&task.name));
        let _ = writeln!(lib, "// @fn_begin({})", task.name);
        let _ = writeln!(lib, "pub fn {fn_name}(shared: std::sync::Arc<Shared>) {{");
        entries.push(ProvenanceEntry {
            anchor_id: fn_name.clone(),
            kind: if task.is_entry { "entry".into() } else { "task".into() },
            name: task.name.clone(),
            loc: task.loc.clone(),
            req_ids: task.loc.req_ids().into_iter().map(str::to_string).collect(),
        });
        let mut guards = BTreeMap::new();
        emit_block(
            &task.body,
            &mut lib,
            1,
            &mut guards,
            &cv_locks,
            &shared_atomics,
            &task_bounds,
            &mut entries,
        );
        lib.push_str("}\n");
        let _ = writeln!(lib, "// @fn_end({})\n", task.name);
    }

    // Emit helper functions.
    for func in &design.functions {
        if let FnBody::Block(block) = &func.body {
            let fn_name = format!("fn_{}", san(&func.name));
            let _ = writeln!(lib, "pub fn {fn_name}(shared: std::sync::Arc<Shared>) {{");
            let mut guards = BTreeMap::new();
            emit_block(
                block,
                &mut lib,
                1,
                &mut guards,
                &cv_locks,
                &shared_atomics,
                &task_bounds,
                &mut entries,
            );
            lib.push_str("}\n\n");
        }
    }

    if let Some(entry) = design.tasks.iter().find(|t| t.is_entry) {
        let _ = writeln!(
            lib,
            "pub fn run_entry() {{\n    let shared = std::sync::Arc::new(Shared::new());\n    task_{}(shared);\n}}",
            san(&entry.name)
        );
    }

    files.insert("src/lib.rs".into(), lib);

    let provenance = ProvenanceMap {
        schema: PROVENANCE_SCHEMA.to_string(),
        design: design.name.clone(),
        entries,
    };
    if let Ok(json) = serde_json::to_string_pretty(&provenance) {
        files.insert("provenance_map.json".into(), json);
    }

    GeneratedCrate {
        crate_name,
        files,
        provenance,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_block(
    block: &Block,
    out: &mut String,
    indent: usize,
    guards: &mut BTreeMap<String, String>,
    cv_locks: &BTreeMap<String, String>,
    shared_atomics: &BTreeSet<String>,
    task_bounds: &BTreeMap<String, usize>,
    entries: &mut Vec<ProvenanceEntry>,
) {
    let pad = "    ".repeat(indent);
    for stmt in &block.stmts {
        match stmt {
            Stmt::Lock {
                mode,
                resource,
                body,
                ..
            } => {
                let rname = resource.join("::");
                let gvar = format!("__g_{}", san(&rname));
                let acq = match mode {
                    LockMode::Mutex => format!("let mut {gvar} = shared.{}.lock().unwrap();", san(&rname)),
                    LockMode::RwRead => format!("let {gvar} = shared.{}.read().unwrap();", san(&rname)),
                    LockMode::RwWrite => format!("let mut {gvar} = shared.{}.write().unwrap();", san(&rname)),
                };
                let _ = writeln!(out, "{pad}{{");
                let _ = writeln!(out, "{pad}    {acq}");
                let prev = guards.insert(rname.clone(), gvar);
                emit_block(body, out, indent + 1, guards, cv_locks, shared_atomics, task_bounds, entries);
                if let Some(p) = prev {
                    guards.insert(rname, p);
                } else {
                    guards.remove(&rname);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::WaitWhile { condvar, cond, .. } => {
                if let Some(lock_name) = cv_locks.get(condvar)
                    && let Some(gvar) = guards.get(lock_name)
                {
                    let mut cv_guards = guards.clone();
                    cv_guards.insert(lock_name.clone(), "__s".to_string());
                    let c = render_expr(cond, &cv_guards, shared_atomics);
                    let _ = writeln!(
                        out,
                        "{pad}{gvar} = shared.{}.wait_while({gvar}, |__s| {c}).unwrap();",
                        san(condvar)
                    );
                }
            }
            Stmt::Notify { condvar, all, .. } => {
                let m = if *all { "notify_all" } else { "notify_one" };
                let _ = writeln!(out, "{pad}shared.{}.{m}();", san(condvar));
            }
            Stmt::SemOp {
                resource,
                acquire,
                count,
                ..
            } => {
                let n = count.unwrap_or(1);
                let m = if *acquire { "acquire" } else { "release" };
                let _ = writeln!(out, "{pad}shared.{}.{m}({n});", san(resource));
            }
            Stmt::Send { channel, value, .. } => {
                let v = render_expr(value, guards, shared_atomics);
                let _ = writeln!(out, "{pad}let _ = shared.{}_tx.send({v});", san(channel));
            }
            Stmt::Let {
                is_mut,
                name,
                init,
                ..
            } => {
                let mk = if *is_mut { "mut " } else { "" };
                let rhs = match init {
                    LetInit::Expr(e) => render_expr(e, guards, shared_atomics),
                    LetInit::Recv { channel } => {
                        format!("shared.{}_rx.lock().unwrap().recv().unwrap()", san(channel))
                    }
                    LetInit::AtomicLoad { resource, ordering } => format!(
                        "shared.{}.load({})",
                        san(resource),
                        rust_ord(*ordering, false)
                    ),
                    LetInit::AtomicCas {
                        resource,
                        expected,
                        desired,
                        ordering,
                    } => {
                        let exp = render_expr(expected, guards, shared_atomics);
                        let des = render_expr(desired, guards, shared_atomics);
                        format!(
                            "match shared.{}.compare_exchange({exp}, {des}, {}, {}) {{ Ok(v) | Err(v) => v }}",
                            san(resource),
                            rust_ord(*ordering, false),
                            rust_ord(*ordering, true)
                        )
                    }
                    _ => "0".into(),
                };
                let _ = writeln!(out, "{pad}let {mk}{} = {rhs};", san(name));
            }
            Stmt::AtomicStore {
                resource,
                value,
                ordering,
                ..
            } => {
                let v = render_expr(value, guards, shared_atomics);
                let _ = writeln!(
                    out,
                    "{pad}shared.{}.store({v}, {});",
                    san(resource),
                    rust_ord(*ordering, false)
                );
            }
            Stmt::Assign { target, value, .. } => {
                let t = render_expr(target, guards, shared_atomics);
                let v = render_expr(value, guards, shared_atomics);
                let _ = writeln!(out, "{pad}{t} = {v};");
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                let c = render_expr(cond, guards, shared_atomics);
                let _ = writeln!(out, "{pad}if {c} {{");
                emit_block(then_body, out, indent + 1, guards, cv_locks, shared_atomics, task_bounds, entries);
                if let Some(eb) = else_body {
                    let _ = writeln!(out, "{pad}}} else {{");
                    emit_block(eb, out, indent + 1, guards, cv_locks, shared_atomics, task_bounds, entries);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::While { cond, body, .. } => {
                let c = render_expr(cond, guards, shared_atomics);
                let _ = writeln!(out, "{pad}while {c} {{");
                emit_block(body, out, indent + 1, guards, cv_locks, shared_atomics, task_bounds, entries);
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Scope { tasks, .. } => {
                let _ = writeln!(out, "{pad}std::thread::scope(|__s| {{");
                for t in tasks {
                    let bound = task_bounds.get(t).copied().unwrap_or(1);
                    let _ = writeln!(out, "{pad}    for _ in 0..{bound} {{");
                    let _ = writeln!(out, "{pad}        let __sh = std::sync::Arc::clone(&shared);");
                    let _ = writeln!(out, "{pad}        __s.spawn(move || task_{}(__sh));", san(t));
                    let _ = writeln!(out, "{pad}    }}");
                }
                let _ = writeln!(out, "{pad}}});");
            }
            Stmt::Hole(h) => {
                let _ = writeln!(out, "{pad}// @hole_begin({}: {})", h.id, h.desc);
                entries.push(ProvenanceEntry {
                    anchor_id: h.id.clone(),
                    kind: "hole".into(),
                    name: h.id.clone(),
                    loc: h.loc.clone(),
                    req_ids: h.loc.req_ids().into_iter().map(str::to_string).collect(),
                });
                if let Some(body) = &h.modeled_body {
                    emit_block(body, out, indent, guards, cv_locks, shared_atomics, task_bounds, entries);
                }
                let _ = writeln!(out, "{pad}// @hole_end({})", h.id);
            }
            Stmt::Emit { milestone, .. } => {
                let _ = writeln!(out, "{pad}// @milestone({milestone})");
            }
            Stmt::Select { arms, .. } => {
                for arm in arms {
                    if let SelectArm::Default { body, .. } = arm {
                        emit_block(body, out, indent, guards, cv_locks, shared_atomics, task_bounds, entries);
                    }
                }
            }
            Stmt::Return { .. } => {
                let _ = writeln!(out, "{pad}return;");
            }
            _ => {}
        }
    }
}

/// Write every file of a [`GeneratedCrate`] to `out_dir`.
pub fn write_crate_to_dir(generated: &GeneratedCrate, out_dir: &Path) -> std::io::Result<()> {
    for (rel, content) in &generated.files {
        let full = out_dir.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(full, content)?;
    }
    Ok(())
}
