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

fn san_raw(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' { c } else { '_' })
        .collect()
}

fn san(s: &str) -> String {
    let mut cleaned = san_raw(s);
    if cleaned.is_empty() {
        return "_empty".to_string();
    }
    if cleaned.as_bytes()[0].is_ascii_digit() {
        cleaned.insert(0, '_');
    }
    match cleaned.as_str() {
        "as" | "async" | "await" | "break" | "const" | "continue" | "dyn" | "else" | "enum"
        | "extern" | "false" | "fn" | "for" | "gen" | "if" | "impl" | "in" | "let" | "loop"
        | "match" | "mod" | "move" | "mut" | "pub" | "ref" | "return" | "static" | "struct"
        | "trait" | "true" | "type" | "unsafe" | "use" | "where" | "while" | "abstract"
        | "become" | "box" | "do" | "final" | "macro" | "override" | "priv" | "try" | "typeof"
        | "unsized" | "virtual" | "yield" => format!("r#{cleaned}"),
        "self" | "super" | "crate" | "Self" | "_" => format!("_id_{cleaned}"),
        _ => cleaned,
    }
}

fn san_crate_name(s: &str) -> String {
    let mut out = san_raw(s).to_ascii_lowercase();
    if out.is_empty() || out.as_bytes()[0].is_ascii_digit() {
        out.insert_str(0, "c_");
    }
    out
}

fn clean_comment(s: &str) -> String {
    s.chars()
        .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
        .collect()
}

#[derive(Default)]
struct EmitCtx {
    needs_tokio: bool,
    in_async: bool,
    has_rt: bool,
    async_tasks: BTreeSet<String>,
    async_fns: BTreeSet<String>,
    async_handles: BTreeSet<String>,
    guard_modes: BTreeMap<String, LockMode>, // rust_var -> LockMode
    guards: BTreeMap<String, String>,
    named_guards: BTreeMap<String, (String, String)>, // cir_guard -> (rust_var, lock_name)
    cond_unlocked: BTreeSet<String>,                  // rust_var wrapped in Option<...>
    locals: BTreeSet<String>,
    shared_atomics: BTreeSet<String>,
    shared_vars: BTreeSet<String>,
    cv_locks: BTreeMap<String, String>,
    task_bounds: BTreeMap<String, usize>,
    fn_sigs: BTreeMap<String, (Vec<String>, usize)>, // fn_name -> (requires_locks, params_len)
    enum_types: BTreeMap<Vec<String>, String>,       // variants -> Rust enum name
    enum_variants: BTreeMap<String, String>,         // variant -> EnumName::Variant
    hole_types: BTreeMap<(String, String), String>,  // (res, field) -> TypeHole name
    chan_hole_types: BTreeMap<String, String>,       // chan -> TypeHole name
}

fn await_expr(expr: String, ctx: &EmitCtx) -> String {
    if ctx.in_async {
        format!("{expr}.await")
    } else if ctx.has_rt {
        format!("__rt.block_on({expr})")
    } else {
        expr
    }
}

fn block_needs_tokio(block: &Block) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Await { .. } => true,
        Stmt::Select { arms, .. } => {
            let recv_count = arms
                .iter()
                .filter(|a| matches!(a, SelectArm::Recv { .. }))
                .count();
            let has_default = arms
                .iter()
                .any(|a| matches!(a, SelectArm::Default { .. }));
            let has_other_blocking = arms
                .iter()
                .any(|a| matches!(a, SelectArm::Wait { .. } | SelectArm::Acquire { .. }));
            if recv_count >= 2
                || (!has_default && arms.len() > 1)
                || (has_other_blocking && !has_default)
            {
                return true;
            }
            arms.iter().any(|a| match a {
                SelectArm::Recv { body, .. }
                | SelectArm::Wait { body, .. }
                | SelectArm::Acquire { body, .. }
                | SelectArm::Default { body, .. } => block_needs_tokio(body),
            })
        }
        Stmt::Lock { body, .. } | Stmt::While { body, .. } => block_needs_tokio(body),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            block_needs_tokio(then_body)
                || else_body.as_ref().is_some_and(block_needs_tokio)
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| block_needs_tokio(&a.body)),
        Stmt::WaitWhile { body: Some(b), .. } => block_needs_tokio(b),
        Stmt::Hole(h) => h.modeled_body.as_ref().is_some_and(block_needs_tokio),
        _ => false,
    })
}

fn design_needs_tokio(design: &DesignDecl) -> bool {
    design.resources.iter().any(|r| r.kind.is_async_lock())
        || design
            .tasks
            .iter()
            .any(|t| t.is_async || block_needs_tokio(&t.body))
        || design.functions.iter().any(|f| {
            f.is_async
                || match &f.body {
                    FnBody::Block(b) => block_needs_tokio(b),
                    FnBody::Hole(h) => h.modeled_body.as_ref().is_some_and(block_needs_tokio),
                }
        })
}

fn block_uses_tokio_runtime(block: &Block, ctx: &EmitCtx) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Await { .. }
        | Stmt::Lock { .. }
        | Stmt::WaitWhile { .. }
        | Stmt::Send { .. }
        | Stmt::Select { .. } => true,
        Stmt::SemOp { acquire: true, .. } => true,
        Stmt::Let { init, .. } => match init {
            LetInit::Recv { .. } => true,
            LetInit::Spawn { func, .. } => ctx.async_tasks.contains(&func.join("::")),
            LetInit::Call { func, .. } => ctx.async_fns.contains(&func.join("::")),
            _ => false,
        },
        Stmt::CallStmt { func, .. } => ctx.async_fns.contains(&func.join("::")),
        Stmt::Join { handle, .. } => ctx.async_handles.contains(handle),
        Stmt::Scope { tasks, .. } => tasks.iter().any(|t| ctx.async_tasks.contains(t)),
        Stmt::While { body, .. } => block_uses_tokio_runtime(body, ctx),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            block_uses_tokio_runtime(then_body, ctx)
                || else_body
                    .as_ref()
                    .is_some_and(|b| block_uses_tokio_runtime(b, ctx))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| block_uses_tokio_runtime(&a.body, ctx)),
        Stmt::Hole(h) => h
            .modeled_body
            .as_ref()
            .is_some_and(|b| block_uses_tokio_runtime(b, ctx)),
        _ => false,
    })
}

fn rust_type(ty: &Type, hole_name: Option<&str>, enum_types: &BTreeMap<Vec<String>, String>) -> String {
    match ty {
        Type::Unit => "()".into(),
        Type::Bool => "bool".into(),
        Type::Int | Type::BoundedInt { .. } => "i64".into(),
        Type::Opaque { .. } => hole_name
            .map(|h| format!("domain::{h}"))
            .unwrap_or_else(|| "()".into()),
        Type::Array { elem, len } => format!("[{}; {len}]", rust_type(elem, None, enum_types)),
        Type::Enum { variants } => enum_types
            .get(variants)
            .cloned()
            .unwrap_or_else(|| "i64".into()),
        _ => "i64".into(),
    }
}

fn rust_default(ty: &Type, hole_name: Option<&str>, enum_types: &BTreeMap<Vec<String>, String>) -> String {
    match ty {
        Type::Unit => "()".into(),
        Type::Bool => "false".into(),
        Type::Int => "0".into(),
        Type::BoundedInt { lo, .. } => lo.to_string(),
        Type::Opaque { .. } => hole_name
            .map(|h| format!("domain::{h}::default()"))
            .unwrap_or_else(|| "()".into()),
        Type::Array { elem, len } => {
            let inner = rust_default(elem, None, enum_types);
            if matches!(elem.as_ref(), Type::Opaque { .. } | Type::Array { .. }) {
                format!("std::array::from_fn(|_| {inner})")
            } else {
                format!("[{inner}; {len}]")
            }
        }
        Type::Enum { variants } => {
            if let (Some(ename), Some(first)) = (enum_types.get(variants), variants.first()) {
                format!("{ename}::{}", san(first))
            } else {
                "0".into()
            }
        }
        _ => "0".into(),
    }
}

fn render_expr(expr: &CoreExpr, ctx: &EmitCtx) -> String {
    match expr {
        CoreExpr::Lit(Literal::Bool(b)) => b.to_string(),
        CoreExpr::Lit(Literal::Int(n)) => n.to_string(),
        CoreExpr::Lit(Literal::Str(s)) => format!("{s:?}.to_string()"),
        CoreExpr::Ident(n) => {
            if ctx.locals.contains(n) {
                return san(n);
            }
            if let Some(qualified) = ctx.enum_variants.get(n) {
                return qualified.clone();
            }
            if ctx.shared_atomics.contains(n) {
                return format!("shared.{}.load(std::sync::atomic::Ordering::SeqCst)", san(n));
            }
            if ctx.shared_vars.contains(n) {
                if ctx.needs_tokio {
                    return format!("*{}", await_expr(format!("shared.{}.lock()", san(n)), ctx));
                }
                return format!("*shared.{}.lock().unwrap()", san(n));
            }
            san(n)
        }
        CoreExpr::Path(segs) => segs.iter().map(|s| san(s)).collect::<Vec<_>>().join("::"),
        CoreExpr::Field { base, field } => {
            if let CoreExpr::Ident(root) = base.as_ref()
                && !ctx.locals.contains(root)
                && let Some(gvar) = ctx.guards.get(root)
            {
                if ctx.cond_unlocked.contains(gvar) {
                    return format!("{gvar}.as_mut().unwrap().{}", san(field));
                }
                return format!("{gvar}.{}", san(field));
            }
            format!("{}.{}", render_expr(base, ctx), san(field))
        }
        CoreExpr::Unary { op, operand } => {
            let sym = match op {
                UnaryOp::Neg => "-",
                UnaryOp::Not => "!",
            };
            format!("({sym}{})", render_expr(operand, ctx))
        }
        CoreExpr::Binary { op, lhs, rhs } => {
            let l = render_expr(lhs, ctx);
            let r = render_expr(rhs, ctx);
            match op {
                BinaryOp::CheckedAdd => format!("i64::checked_add({l}, {r}).expect(\"overflow\")"),
                BinaryOp::CheckedSub => format!("i64::checked_sub({l}, {r}).expect(\"underflow\")"),
                BinaryOp::SaturatingAdd => format!("i64::saturating_add({l}, {r})"),
                BinaryOp::SaturatingSub => format!("i64::saturating_sub({l}, {r})"),
                _ => format!("({l} {} {r})", op.symbol()),
            }
        }
        CoreExpr::If {
            cond,
            then_br,
            else_br,
        } => format!(
            "if {} {{ {} }} else {{ {} }}",
            render_expr(cond, ctx),
            render_expr(then_br, ctx),
            render_expr(else_br, ctx)
        ),
        _ => "0".into(),
    }
}

fn rust_load_ord(ord: Option<MemoryOrder>) -> &'static str {
    match ord.unwrap_or(MemoryOrder::SeqCst) {
        MemoryOrder::Relaxed => "std::sync::atomic::Ordering::Relaxed",
        MemoryOrder::Acquire => "std::sync::atomic::Ordering::Acquire",
        MemoryOrder::Release | MemoryOrder::AcqRel | MemoryOrder::SeqCst => {
            "std::sync::atomic::Ordering::SeqCst"
        }
    }
}

fn rust_store_ord(ord: Option<MemoryOrder>) -> &'static str {
    match ord.unwrap_or(MemoryOrder::SeqCst) {
        MemoryOrder::Relaxed => "std::sync::atomic::Ordering::Relaxed",
        MemoryOrder::Release => "std::sync::atomic::Ordering::Release",
        MemoryOrder::Acquire | MemoryOrder::AcqRel | MemoryOrder::SeqCst => {
            "std::sync::atomic::Ordering::SeqCst"
        }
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

fn register_enum_type(ty: &Type, ctx: &mut EmitCtx) {
    match ty {
        Type::Enum { variants } => {
            if !ctx.enum_types.contains_key(variants) {
                let idx = ctx.enum_types.len();
                let name = format!("Enum_{idx}");
                ctx.enum_types.insert(variants.clone(), name.clone());
                for v in variants {
                    ctx.enum_variants
                        .entry(v.clone())
                        .or_insert_with(|| format!("{name}::{}", san(v)));
                }
            }
        }
        Type::Struct { fields } => {
            for t in fields.values() {
                register_enum_type(t, ctx);
            }
        }
        Type::Array { elem, .. } => register_enum_type(elem, ctx),
        _ => {}
    }
}

fn guard_is_unlocked_in(block: &Block, guard_name: &str) -> bool {
    block.stmts.iter().any(|s| match s {
        Stmt::Unlock { guard, .. } => guard == guard_name,
        Stmt::Lock { body, .. } | Stmt::While { body, .. } => guard_is_unlocked_in(body, guard_name),
        Stmt::If {
            then_body,
            else_body,
            ..
        } => {
            guard_is_unlocked_in(then_body, guard_name)
                || else_body
                    .as_ref()
                    .is_some_and(|b| guard_is_unlocked_in(b, guard_name))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| guard_is_unlocked_in(&a.body, guard_name)),
        Stmt::Select { arms, .. } => arms.iter().any(|a| match a {
            SelectArm::Recv { body, .. }
            | SelectArm::Wait { body, .. }
            | SelectArm::Acquire { body, .. }
            | SelectArm::Default { body, .. } => guard_is_unlocked_in(body, guard_name),
        }),
        Stmt::WaitWhile { body: Some(b), .. } => guard_is_unlocked_in(b, guard_name),
        _ => false,
    })
}

/// Generate an Anchor Safe Rust crate with `#![forbid(unsafe_code)]`.
///
/// Sync-only designs emit a zero-dependency `std::sync` crate. Designs using `async`
/// locks/tasks/functions, `await`, or blocking multi-arm `select` emit an optional
/// `tokio = { version = "1", features = ["full"] }` dependency with `tokio::sync::*`.
pub fn emit_anchor_crate(design: &DesignDecl) -> GeneratedCrate {
    let crate_name = san_crate_name(&design.name);
    let mut files = BTreeMap::new();
    let mut entries = Vec::new();
    let needs_tokio = design_needs_tokio(design);
    let mut ctx = EmitCtx {
        needs_tokio,
        ..Default::default()
    };

    let mut domain_holes: Vec<(String, String)> = Vec::new();
    let mut used_hole_names: BTreeSet<String> = BTreeSet::new();
    let mut alloc_hole = |base: String, desc: String| -> String {
        let mut candidate = base.clone();
        let mut suffix = 2usize;
        while !used_hole_names.insert(candidate.clone()) {
            candidate = format!("{base}_{suffix}");
            suffix += 1;
        }
        domain_holes.push((candidate.clone(), desc));
        candidate
    };
    let mut has_semaphore = false;

    for t in &design.tasks {
        if !t.is_entry {
            ctx.task_bounds.insert(t.name.clone(), t.bound.unwrap_or(1));
        }
        if t.is_async {
            ctx.async_tasks.insert(t.name.clone());
        }
    }
    for func in &design.functions {
        if func.is_async {
            ctx.async_fns.insert(func.name.clone());
        }
        ctx.fn_sigs
            .insert(func.name.clone(), (func.requires_locks.clone(), func.params.len()));
        for p in &func.params {
            register_enum_type(&p.ty, &mut ctx);
        }
        if let Some(ret) = &func.returns {
            register_enum_type(ret, &mut ctx);
        }
    }

    for res in &design.resources {
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                for f in fields {
                    register_enum_type(&f.ty, &mut ctx);
                    if let Type::Opaque { description } = &f.ty {
                        let base = format!("TypeHole_{}_{}", san_raw(&res.name), san_raw(&f.name));
                        let ty_name = alloc_hole(base, description.clone());
                        ctx.hole_types
                            .insert((res.name.clone(), f.name.clone()), ty_name);
                    }
                }
            }
            ResourceKind::Semaphore { .. } => has_semaphore = true,
            ResourceKind::Condvar { on_lock } => {
                ctx.cv_locks.insert(res.name.clone(), on_lock.join("::"));
            }
            ResourceKind::Channel { elem_ty, .. } => {
                register_enum_type(elem_ty, &mut ctx);
                if let Type::Opaque { description } = elem_ty {
                    let base = format!("TypeHole_ch_{}", san_raw(&res.name));
                    let ty_name = alloc_hole(base, description.clone());
                    ctx.chan_hole_types.insert(res.name.clone(), ty_name);
                }
            }
            ResourceKind::Atomic { ty, .. } => {
                register_enum_type(ty, &mut ctx);
                ctx.shared_atomics.insert(res.name.clone());
            }
            ResourceKind::Var { ty, .. } => {
                register_enum_type(ty, &mut ctx);
                ctx.shared_vars.insert(res.name.clone());
            }
        }
    }

    let deps = if needs_tokio {
        "tokio = { version = \"1\", features = [\"full\"] }\n"
    } else {
        ""
    };
    let cargo_toml = format!(
        "[package]\nname = \"{crate_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[dependencies]\n{deps}"
    );
    files.insert("Cargo.toml".into(), cargo_toml);

    if !domain_holes.is_empty() {
        let mut dom = String::from("//! Domain TypeHole placeholders generated from `opaque(...)` fields.\n\n");
        for (name, desc) in &domain_holes {
            let _ = writeln!(dom, "/// TypeHole: {}", clean_comment(desc));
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
    lib.push_str("#![allow(dead_code, unused_variables, unused_mut, non_camel_case_types, non_snake_case, clippy::all)]\n\n");
    if !domain_holes.is_empty() {
        lib.push_str("pub mod domain;\n\n");
    }

    // Emit Rust enums for modeled `Type::Enum` types.
    for (variants, ename) in &ctx.enum_types {
        let _ = writeln!(lib, "#[derive(Debug, Clone, Copy, PartialEq, Eq)]");
        let _ = writeln!(lib, "pub enum {ename} {{");
        for v in variants {
            let _ = writeln!(lib, "    {},", san(v));
        }
        lib.push_str("}\n\n");
    }

    if has_semaphore && !needs_tokio {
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
                let sname = format!("Guarded_{}", san_raw(&res.name));
                let _ = writeln!(lib, "#[derive(Debug, Clone)]");
                let _ = writeln!(lib, "pub struct {sname} {{");
                for f in fields {
                    let hname = ctx
                        .hole_types
                        .get(&(res.name.clone(), f.name.clone()))
                        .map(String::as_str);
                    let _ = writeln!(
                        lib,
                        "    pub {}: {},",
                        san(&f.name),
                        rust_type(&f.ty, hname, &ctx.enum_types)
                    );
                }
                lib.push_str("}\n\n");
            }
            _ => {}
        }
    }

    // Emit Shared struct + new().
    lib.push_str("pub struct Shared {\n");
    for res in &design.resources {
        let fname = san_raw(&res.name);
        let fident = san(&res.name);
        match &res.kind {
            ResourceKind::Mutex { .. } => {
                let mty = if needs_tokio {
                    "tokio::sync::Mutex"
                } else {
                    "std::sync::Mutex"
                };
                let _ = writeln!(lib, "    pub {fident}: {mty}<Guarded_{fname}>,");
            }
            ResourceKind::RwLock { .. } => {
                let rty = if needs_tokio {
                    "tokio::sync::RwLock"
                } else {
                    "std::sync::RwLock"
                };
                let _ = writeln!(lib, "    pub {fident}: {rty}<Guarded_{fname}>,");
            }
            ResourceKind::Condvar { .. } => {
                let cty = if needs_tokio {
                    "tokio::sync::Notify"
                } else {
                    "std::sync::Condvar"
                };
                let _ = writeln!(lib, "    pub {fident}: {cty},");
            }
            ResourceKind::Channel { elem_ty, .. } => {
                let hname = ctx.chan_hole_types.get(&res.name).map(String::as_str);
                let cty = rust_type(elem_ty, hname, &ctx.enum_types);
                if needs_tokio {
                    let _ = writeln!(lib, "    pub {fname}_tx: tokio::sync::mpsc::Sender<{cty}>,");
                    let _ = writeln!(
                        lib,
                        "    pub {fname}_rx: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<{cty}>>,"
                    );
                } else {
                    let _ = writeln!(lib, "    pub {fname}_tx: std::sync::mpsc::SyncSender<{cty}>,");
                    let _ = writeln!(
                        lib,
                        "    pub {fname}_rx: std::sync::Mutex<std::sync::mpsc::Receiver<{cty}>>,"
                    );
                }
            }
            ResourceKind::Semaphore { .. } => {
                let sty = if needs_tokio {
                    "tokio::sync::Semaphore"
                } else {
                    "CountingSemaphore"
                };
                let _ = writeln!(lib, "    pub {fident}: {sty},");
            }
            ResourceKind::Atomic { ty, .. } => {
                let aty = if ty.is_bool() {
                    "std::sync::atomic::AtomicBool"
                } else {
                    "std::sync::atomic::AtomicI64"
                };
                let _ = writeln!(lib, "    pub {fident}: {aty},");
            }
            ResourceKind::Var { ty, .. } => {
                let mty = if needs_tokio {
                    "tokio::sync::Mutex"
                } else {
                    "std::sync::Mutex"
                };
                let _ = writeln!(
                    lib,
                    "    pub {fident}: {mty}<{}>,",
                    rust_type(ty, None, &ctx.enum_types)
                );
            }
        }
    }
    lib.push_str("}\n\nimpl Default for Shared {\n    fn default() -> Self { Self::new() }\n}\n\n");
    lib.push_str("impl Shared {\n    pub fn new() -> Self {\n");
    for res in &design.resources {
        if let ResourceKind::Channel { capacity, .. } = &res.kind {
            let fname = san_raw(&res.name);
            let cap = (*capacity).max(1);
            let ctor = if needs_tokio {
                "tokio::sync::mpsc::channel"
            } else {
                "std::sync::mpsc::sync_channel"
            };
            let _ = writeln!(
                lib,
                "        let ({fname}_tx, {fname}_rx_inner) = {ctor}({cap});"
            );
        }
    }
    lib.push_str("        Self {\n");
    let empty_ctx = EmitCtx {
        enum_types: ctx.enum_types.clone(),
        enum_variants: ctx.enum_variants.clone(),
        ..Default::default()
    };
    for res in &design.resources {
        let fname = san_raw(&res.name);
        let fident = san(&res.name);
        match &res.kind {
            ResourceKind::Mutex { fields, .. } | ResourceKind::RwLock { fields, .. } => {
                let wrapper = match (&res.kind, needs_tokio) {
                    (ResourceKind::Mutex { .. }, true) => "tokio::sync::Mutex",
                    (ResourceKind::Mutex { .. }, false) => "std::sync::Mutex",
                    (_, true) => "tokio::sync::RwLock",
                    (_, false) => "std::sync::RwLock",
                };
                let _ = writeln!(lib, "            {fident}: {wrapper}::new(Guarded_{fname} {{");
                for f in fields {
                    let hname = ctx
                        .hole_types
                        .get(&(res.name.clone(), f.name.clone()))
                        .map(String::as_str);
                    let init = f
                        .init
                        .as_ref()
                        .map(|e| render_expr(e, &empty_ctx))
                        .unwrap_or_else(|| rust_default(&f.ty, hname, &ctx.enum_types));
                    let _ = writeln!(lib, "                {}: {init},", san(&f.name));
                }
                lib.push_str("            }),\n");
            }
            ResourceKind::Condvar { .. } => {
                let cv = if needs_tokio {
                    "tokio::sync::Notify::new()"
                } else {
                    "std::sync::Condvar::new()"
                };
                let _ = writeln!(lib, "            {fident}: {cv},");
            }
            ResourceKind::Channel { .. } => {
                let mty = if needs_tokio {
                    "tokio::sync::Mutex"
                } else {
                    "std::sync::Mutex"
                };
                let _ = writeln!(lib, "            {fname}_tx,");
                let _ = writeln!(
                    lib,
                    "            {fname}_rx: {mty}::new({fname}_rx_inner),"
                );
            }
            ResourceKind::Semaphore { permits } => {
                let sty = if needs_tokio {
                    "tokio::sync::Semaphore"
                } else {
                    "CountingSemaphore"
                };
                let _ = writeln!(lib, "            {fident}: {sty}::new({permits}),");
            }
            ResourceKind::Atomic { ty, init } => {
                let aty = if ty.is_bool() {
                    "std::sync::atomic::AtomicBool"
                } else {
                    "std::sync::atomic::AtomicI64"
                };
                let _ = writeln!(
                    lib,
                    "            {fident}: {aty}::new({}),",
                    render_expr(init, &empty_ctx)
                );
            }
            ResourceKind::Var { init, .. } => {
                let mty = if needs_tokio {
                    "tokio::sync::Mutex"
                } else {
                    "std::sync::Mutex"
                };
                let _ = writeln!(
                    lib,
                    "            {fident}: {mty}::new({}),",
                    render_expr(init, &empty_ctx)
                );
            }
        }
    }
    lib.push_str("        }\n    }\n}\n\n");

    // Emit tasks & entry.
    for task in &design.tasks {
        let fn_name = format!("task_{}", san_raw(&task.name));
        let async_kw = if task.is_async { "async " } else { "" };
        let _ = writeln!(lib, "// @fn_begin({})", clean_comment(&task.name));
        let _ = writeln!(
            lib,
            "pub {async_kw}fn {fn_name}(shared: std::sync::Arc<Shared>) {{"
        );
        entries.push(ProvenanceEntry {
            anchor_id: fn_name.clone(),
            kind: if task.is_entry { "entry".into() } else { "task".into() },
            name: task.name.clone(),
            loc: task.loc.clone(),
            req_ids: task.loc.req_ids().into_iter().map(str::to_string).collect(),
        });
        ctx.in_async = task.is_async;
        ctx.has_rt = needs_tokio && !task.is_async;
        if ctx.has_rt {
            lib.push_str("    let __rt = tokio::runtime::Runtime::new().unwrap();\n");
        }
        ctx.async_handles.clear();
        ctx.guard_modes.clear();
        ctx.guards.clear();
        ctx.named_guards.clear();
        ctx.cond_unlocked.clear();
        ctx.locals.clear();
        emit_block(&task.body, &mut lib, 1, &mut ctx, &mut entries);
        lib.push_str("}\n");
        let _ = writeln!(lib, "// @fn_end({})\n", clean_comment(&task.name));
    }

    // Emit helper functions with full params, return type, requires_locks, and FnBody::Hole.
    for func in &design.functions {
        let fn_name = format!("fn_{}", san_raw(&func.name));
        let async_kw = if func.is_async { "async " } else { "" };
        let mut sig_parts = vec!["shared: std::sync::Arc<Shared>".to_string()];
        ctx.in_async = func.is_async;
        ctx.has_rt = false;
        ctx.async_handles.clear();
        ctx.guard_modes.clear();
        ctx.guards.clear();
        ctx.named_guards.clear();
        ctx.cond_unlocked.clear();
        ctx.locals.clear();
        for lk in &func.requires_locks {
            let gvar = format!("__g_{}", san_raw(lk));
            sig_parts.push(format!("{gvar}: &mut Guarded_{}", san_raw(lk)));
            ctx.guards.insert(lk.clone(), gvar);
        }
        for p in &func.params {
            let pname = san(&p.name);
            let pty = rust_type(&p.ty, None, &ctx.enum_types);
            sig_parts.push(format!("{pname}: {pty}"));
            ctx.locals.insert(p.name.clone());
        }
        let ret_clause = func
            .returns
            .as_ref()
            .map(|t| format!(" -> {}", rust_type(t, None, &ctx.enum_types)))
            .unwrap_or_default();
        let _ = writeln!(
            lib,
            "pub {async_kw}fn {fn_name}({}){ret_clause} {{",
            sig_parts.join(", ")
        );
        match &func.body {
            FnBody::Block(block) => {
                if needs_tokio && !func.is_async && block_uses_tokio_runtime(block, &ctx) {
                    ctx.has_rt = true;
                    lib.push_str("    let __rt = tokio::runtime::Runtime::new().unwrap();\n");
                }
                emit_block(block, &mut lib, 1, &mut ctx, &mut entries);
            }
            FnBody::Hole(hole) => {
                let _ = writeln!(
                    lib,
                    "    // @hole_begin({}: {})",
                    clean_comment(&hole.id),
                    clean_comment(&hole.desc)
                );
                entries.push(ProvenanceEntry {
                    anchor_id: hole.id.clone(),
                    kind: "hole".into(),
                    name: hole.id.clone(),
                    loc: hole.loc.clone(),
                    req_ids: hole.loc.req_ids().into_iter().map(str::to_string).collect(),
                });
                if let Some(body) = &hole.modeled_body {
                    if needs_tokio && !func.is_async && block_uses_tokio_runtime(body, &ctx) {
                        ctx.has_rt = true;
                        lib.push_str("    let __rt = tokio::runtime::Runtime::new().unwrap();\n");
                    }
                    emit_block(body, &mut lib, 1, &mut ctx, &mut entries);
                }
                if let Some(ret_ty) = &func.returns {
                    let _ = writeln!(
                        lib,
                        "    {}",
                        rust_default(ret_ty, None, &ctx.enum_types)
                    );
                }
                let _ = writeln!(lib, "    // @hole_end({})", clean_comment(&hole.id));
            }
        }
        lib.push_str("}\n\n");
    }

    if let Some(entry) = design.tasks.iter().find(|t| t.is_entry) {
        if entry.is_async {
            let _ = writeln!(
                lib,
                "pub fn run_entry() {{\n    let __rt = tokio::runtime::Runtime::new().unwrap();\n    let shared = std::sync::Arc::new(Shared::new());\n    __rt.block_on(task_{}(shared));\n}}",
                san_raw(&entry.name)
            );
        } else {
            let _ = writeln!(
                lib,
                "pub fn run_entry() {{\n    let shared = std::sync::Arc::new(Shared::new());\n    task_{}(shared);\n}}",
                san_raw(&entry.name)
            );
        }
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

fn emit_block(
    block: &Block,
    out: &mut String,
    indent: usize,
    ctx: &mut EmitCtx,
    entries: &mut Vec<ProvenanceEntry>,
) {
    let pad = "    ".repeat(indent);
    for stmt in &block.stmts {
        match stmt {
            Stmt::Lock {
                mode,
                guard,
                resource,
                body,
                ..
            } => {
                let rname = resource.join("::");
                let gvar = match guard {
                    Some(g) => format!("__g_{}_{}", san_raw(&rname), san_raw(g)),
                    None => format!("__g_{}", san_raw(&rname)),
                };
                let is_opt = guard
                    .as_deref()
                    .is_some_and(|gn| guard_is_unlocked_in(body, gn));
                let acq_expr = if ctx.needs_tokio {
                    match mode {
                        LockMode::Mutex => await_expr(format!("shared.{}.lock()", san(&rname)), ctx),
                        LockMode::RwRead => await_expr(format!("shared.{}.read()", san(&rname)), ctx),
                        LockMode::RwWrite => await_expr(format!("shared.{}.write()", san(&rname)), ctx),
                    }
                } else {
                    match mode {
                        LockMode::Mutex => format!("shared.{}.lock().unwrap()", san(&rname)),
                        LockMode::RwRead => format!("shared.{}.read().unwrap()", san(&rname)),
                        LockMode::RwWrite => format!("shared.{}.write().unwrap()", san(&rname)),
                    }
                };
                let _ = writeln!(out, "{pad}{{");
                if is_opt {
                    let _ = writeln!(out, "{pad}    let mut {gvar} = Some({acq_expr});");
                    ctx.cond_unlocked.insert(gvar.clone());
                } else {
                    let mk = if matches!(mode, LockMode::RwRead) {
                        ""
                    } else {
                        "mut "
                    };
                    let _ = writeln!(out, "{pad}    let {mk}{gvar} = {acq_expr};");
                }
                let prev_mode = ctx.guard_modes.insert(gvar.clone(), *mode);
                let prev = ctx.guards.insert(rname.clone(), gvar.clone());
                let prev_named = guard
                    .as_ref()
                    .and_then(|gn| ctx.named_guards.insert(gn.clone(), (gvar.clone(), rname.clone())));
                emit_block(body, out, indent + 1, ctx, entries);
                if let Some(gn) = guard {
                    if let Some(pn) = prev_named {
                        ctx.named_guards.insert(gn.clone(), pn);
                    } else {
                        ctx.named_guards.remove(gn);
                    }
                }
                ctx.cond_unlocked.remove(&gvar);
                if let Some(pm) = prev_mode {
                    ctx.guard_modes.insert(gvar, pm);
                } else {
                    ctx.guard_modes.remove(&gvar);
                }
                if let Some(p) = prev {
                    ctx.guards.insert(rname, p);
                } else {
                    ctx.guards.remove(&rname);
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Unlock { guard, .. } => {
                if let Some((gvar, rname)) = ctx.named_guards.remove(guard) {
                    if ctx.cond_unlocked.contains(&gvar) {
                        let _ = writeln!(out, "{pad}std::mem::drop({gvar}.take());");
                    } else {
                        let _ = writeln!(out, "{pad}std::mem::drop({gvar});");
                    }
                    ctx.guards.remove(&rname);
                }
            }
            Stmt::WaitWhile {
                condvar,
                cond,
                body,
                ..
            } => {
                if let Some(lock_name) = ctx.cv_locks.get(condvar).cloned()
                    && let Some(gvar) = ctx.guards.get(&lock_name).cloned()
                {
                    if ctx.needs_tokio {
                        let c = render_expr(cond, ctx);
                        let is_opt = ctx.cond_unlocked.contains(&gvar);
                        let method = match ctx.guard_modes.get(&gvar).copied().unwrap_or(LockMode::Mutex) {
                            LockMode::Mutex => "lock",
                            LockMode::RwRead => "read",
                            LockMode::RwWrite => "write",
                        };
                        let re_acq = await_expr(format!("shared.{}.{method}()", san(&lock_name)), ctx);
                        let await_notif = await_expr("__notified".to_string(), ctx);
                        let _ = writeln!(out, "{pad}while {c} {{");
                        if let Some(wb) = body {
                            emit_block(wb, out, indent + 1, ctx, entries);
                        }
                        let _ = writeln!(out, "{pad}    let __notified = shared.{}.notified();", san(condvar));
                        let _ = writeln!(out, "{pad}    tokio::pin!(__notified);");
                        let _ = writeln!(out, "{pad}    __notified.as_mut().enable();");
                        if is_opt {
                            let _ = writeln!(out, "{pad}    std::mem::drop({gvar}.take());");
                            let _ = writeln!(out, "{pad}    {await_notif};");
                            let _ = writeln!(out, "{pad}    {gvar} = Some({re_acq});");
                        } else {
                            let _ = writeln!(out, "{pad}    std::mem::drop({gvar});");
                            let _ = writeln!(out, "{pad}    {await_notif};");
                            let _ = writeln!(out, "{pad}    {gvar} = {re_acq};");
                        }
                        let _ = writeln!(out, "{pad}}}");
                    } else if let Some(wb) = body {
                        let c = render_expr(cond, ctx);
                        let _ = writeln!(out, "{pad}while {c} {{");
                        emit_block(wb, out, indent + 1, ctx, entries);
                        let _ = writeln!(
                            out,
                            "{pad}    {gvar} = shared.{}.wait({gvar}).unwrap();",
                            san(condvar)
                        );
                        let _ = writeln!(out, "{pad}}}");
                    } else {
                        let prev = ctx.guards.insert(lock_name.clone(), "__s".to_string());
                        let c = render_expr(cond, ctx);
                        if let Some(p) = prev {
                            ctx.guards.insert(lock_name, p);
                        }
                        let _ = writeln!(
                            out,
                            "{pad}{gvar} = shared.{}.wait_while({gvar}, |__s| {c}).unwrap();",
                            san(condvar)
                        );
                    }
                }
            }
            Stmt::Notify { condvar, all, .. } => {
                let m = if *all {
                    if ctx.needs_tokio {
                        "notify_waiters"
                    } else {
                        "notify_all"
                    }
                } else {
                    "notify_one"
                };
                let _ = writeln!(out, "{pad}shared.{}.{m}();", san(condvar));
            }
            Stmt::SemOp {
                resource,
                acquire,
                count,
                ..
            } => {
                let n = count.unwrap_or(1);
                if ctx.needs_tokio {
                    if *acquire {
                        let acq = await_expr(
                            format!("shared.{}.acquire_many({n})", san(resource)),
                            ctx,
                        );
                        let _ = writeln!(out, "{pad}{acq}.unwrap().forget();");
                    } else {
                        let _ = writeln!(out, "{pad}shared.{}.add_permits({n});", san(resource));
                    }
                } else {
                    let m = if *acquire { "acquire" } else { "release" };
                    let _ = writeln!(out, "{pad}shared.{}.{m}({n});", san(resource));
                }
            }
            Stmt::Send { channel, value, .. } => {
                let v = render_expr(value, ctx);
                if ctx.needs_tokio {
                    let snd = await_expr(format!("shared.{}_tx.send({v})", san_raw(channel)), ctx);
                    let _ = writeln!(out, "{pad}let _ = {snd};");
                } else {
                    let _ = writeln!(out, "{pad}let _ = shared.{}_tx.send({v});", san_raw(channel));
                }
            }
            Stmt::Let {
                is_mut,
                name,
                init,
                ..
            } => {
                let mk = if *is_mut { "mut " } else { "" };
                let rhs = match init {
                    LetInit::Expr(e) => render_expr(e, ctx),
                    LetInit::Recv { channel } => {
                        if ctx.needs_tokio {
                            if ctx.in_async {
                                format!(
                                    "shared.{}_rx.lock().await.recv().await.unwrap()",
                                    san_raw(channel)
                                )
                            } else {
                                format!(
                                    "__rt.block_on(async {{ shared.{}_rx.lock().await.recv().await.unwrap() }})",
                                    san_raw(channel)
                                )
                            }
                        } else {
                            format!(
                                "shared.{}_rx.lock().unwrap().recv().unwrap()",
                                san_raw(channel)
                            )
                        }
                    }
                    LetInit::Spawn { func, .. } => {
                        let raw_t = func.join("::");
                        let tname = san_raw(&raw_t);
                        if ctx.needs_tokio && ctx.async_tasks.contains(&raw_t) {
                            ctx.async_handles.insert(name.clone());
                            if ctx.in_async {
                                format!(
                                    "{{ let __sh = std::sync::Arc::clone(&shared); tokio::spawn(async move {{ task_{tname}(__sh).await }}) }}"
                                )
                            } else {
                                format!(
                                    "{{ let __sh = std::sync::Arc::clone(&shared); __rt.spawn(async move {{ task_{tname}(__sh).await }}) }}"
                                )
                            }
                        } else {
                            ctx.async_handles.remove(name);
                            format!(
                                "{{ let __sh = std::sync::Arc::clone(&shared); std::thread::spawn(move || task_{tname}(__sh)) }}"
                            )
                        }
                    }
                    LetInit::Call { func, args } => render_fn_call(func, args, ctx, true),
                    LetInit::AtomicLoad { resource, ordering } => format!(
                        "shared.{}.load({})",
                        san(resource),
                        rust_load_ord(*ordering)
                    ),
                    LetInit::AtomicCas {
                        resource,
                        expected,
                        desired,
                        ordering,
                    } => {
                        let exp = render_expr(expected, ctx);
                        let des = render_expr(desired, ctx);
                        format!(
                            "match shared.{}.compare_exchange({exp}, {des}, {}, {}) {{ Ok(v) | Err(v) => v }}",
                            san(resource),
                            rust_ord(*ordering, false),
                            rust_ord(*ordering, true)
                        )
                    }
                };
                ctx.locals.insert(name.clone());
                let _ = writeln!(out, "{pad}let {mk}{} = {rhs};", san(name));
            }
            Stmt::CallStmt { func, args, .. } => {
                let call = render_fn_call(func, args, ctx, true);
                let _ = writeln!(out, "{pad}{call};");
            }
            Stmt::Join { handle, .. } => {
                if ctx.async_handles.contains(handle) {
                    let awaited = await_expr(san(handle), ctx);
                    let _ = writeln!(out, "{pad}let _ = {awaited};");
                } else {
                    let _ = writeln!(out, "{pad}let _ = {}.join();", san(handle));
                }
            }
            Stmt::AtomicStore {
                resource,
                value,
                ordering,
                ..
            } => {
                let v = render_expr(value, ctx);
                let _ = writeln!(
                    out,
                    "{pad}shared.{}.store({v}, {});",
                    san(resource),
                    rust_store_ord(*ordering)
                );
            }
            Stmt::Assign { target, value, .. } => {
                let v = render_expr(value, ctx);
                if let CoreExpr::Ident(n) = target
                    && !ctx.locals.contains(n)
                {
                    if ctx.shared_atomics.contains(n) {
                        let _ = writeln!(
                            out,
                            "{pad}shared.{}.store({v}, std::sync::atomic::Ordering::SeqCst);",
                            san(n)
                        );
                        continue;
                    }
                    if ctx.shared_vars.contains(n) {
                        if ctx.needs_tokio {
                            let lck = await_expr(format!("shared.{}.lock()", san(n)), ctx);
                            let _ = writeln!(
                                out,
                                "{pad}{{ let __val = {v}; *{lck} = __val; }}"
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "{pad}{{ let __val = {v}; *shared.{}.lock().unwrap() = __val; }}",
                                san(n)
                            );
                        }
                        continue;
                    }
                }
                let t = render_expr(target, ctx);
                let _ = writeln!(out, "{pad}{t} = {v};");
            }
            Stmt::If {
                cond,
                then_body,
                else_body,
                ..
            } => {
                let c = render_expr(cond, ctx);
                let _ = writeln!(out, "{pad}if {c} {{");
                let saved = ctx.locals.clone();
                emit_block(then_body, out, indent + 1, ctx, entries);
                ctx.locals = saved;
                if let Some(eb) = else_body {
                    let _ = writeln!(out, "{pad}}} else {{");
                    let saved = ctx.locals.clone();
                    emit_block(eb, out, indent + 1, ctx, entries);
                    ctx.locals = saved;
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::While { cond, body, .. } => {
                let c = render_expr(cond, ctx);
                let _ = writeln!(out, "{pad}while {c} {{");
                let saved = ctx.locals.clone();
                emit_block(body, out, indent + 1, ctx, entries);
                ctx.locals = saved;
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Match {
                scrutinee, arms, ..
            } => {
                let s = render_expr(scrutinee, ctx);
                let _ = writeln!(out, "{pad}match {s} {{");
                for arm in arms {
                    let pat = match &arm.pattern {
                        concir_dialects::conc::MatchPattern::Wildcard => "_".to_string(),
                        concir_dialects::conc::MatchPattern::Bool(b) => b.to_string(),
                        concir_dialects::conc::MatchPattern::Int(n) => n.to_string(),
                        concir_dialects::conc::MatchPattern::Variant(v) => ctx
                            .enum_variants
                            .get(v)
                            .cloned()
                            .unwrap_or_else(|| san(v)),
                    };
                    let _ = writeln!(out, "{pad}    {pat} => {{");
                    let saved = ctx.locals.clone();
                    emit_block(&arm.body, out, indent + 2, ctx, entries);
                    ctx.locals = saved;
                    let _ = writeln!(out, "{pad}    }}");
                }
                let _ = writeln!(out, "{pad}}}");
            }
            Stmt::Scope { tasks, .. } => {
                if ctx.needs_tokio && tasks.iter().any(|t| ctx.async_tasks.contains(t)) {
                    let _ = writeln!(out, "{pad}{{");
                    let _ = writeln!(out, "{pad}    let mut __async_handles = Vec::new();");
                    let has_sync = tasks.iter().any(|t| !ctx.async_tasks.contains(t));
                    if has_sync {
                        let _ = writeln!(out, "{pad}    let mut __sync_handles = Vec::new();");
                    }
                    for t in tasks {
                        let bound = ctx.task_bounds.get(t).copied().unwrap_or(1);
                        let _ = writeln!(out, "{pad}    for _ in 0..{bound} {{");
                        let _ = writeln!(out, "{pad}        let __sh = std::sync::Arc::clone(&shared);");
                        if ctx.async_tasks.contains(t) {
                            let spawner = if ctx.in_async { "tokio::spawn" } else { "__rt.spawn" };
                            let _ = writeln!(
                                out,
                                "{pad}        __async_handles.push({spawner}(async move {{ task_{}(__sh).await }}));",
                                san_raw(t)
                            );
                        } else {
                            let _ = writeln!(
                                out,
                                "{pad}        __sync_handles.push(std::thread::spawn(move || task_{}(__sh)));",
                                san_raw(t)
                            );
                        }
                        let _ = writeln!(out, "{pad}    }}");
                    }
                    let _ = writeln!(out, "{pad}    for __h in __async_handles {{");
                    let awaited = await_expr("__h".to_string(), ctx);
                    let _ = writeln!(out, "{pad}        let _ = {awaited};");
                    let _ = writeln!(out, "{pad}    }}");
                    if has_sync {
                        let _ = writeln!(out, "{pad}    for __h in __sync_handles {{");
                        let _ = writeln!(out, "{pad}        let _ = __h.join();");
                        let _ = writeln!(out, "{pad}    }}");
                    }
                    let _ = writeln!(out, "{pad}}}");
                } else {
                    let _ = writeln!(out, "{pad}std::thread::scope(|__s| {{");
                    for t in tasks {
                        let bound = ctx.task_bounds.get(t).copied().unwrap_or(1);
                        let _ = writeln!(out, "{pad}    for _ in 0..{bound} {{");
                        let _ = writeln!(out, "{pad}        let __sh = std::sync::Arc::clone(&shared);");
                        let _ = writeln!(
                            out,
                            "{pad}        __s.spawn(move || task_{}(__sh));",
                            san_raw(t)
                        );
                        let _ = writeln!(out, "{pad}    }}");
                    }
                    let _ = writeln!(out, "{pad}}});");
                }
            }
            Stmt::Hole(h) => {
                let _ = writeln!(
                    out,
                    "{pad}// @hole_begin({}: {})",
                    clean_comment(&h.id),
                    clean_comment(&h.desc)
                );
                entries.push(ProvenanceEntry {
                    anchor_id: h.id.clone(),
                    kind: "hole".into(),
                    name: h.id.clone(),
                    loc: h.loc.clone(),
                    req_ids: h.loc.req_ids().into_iter().map(str::to_string).collect(),
                });
                if let Some(body) = &h.modeled_body {
                    emit_block(body, out, indent, ctx, entries);
                }
                let _ = writeln!(out, "{pad}// @hole_end({})", clean_comment(&h.id));
            }
            Stmt::Emit { milestone, .. } => {
                let _ = writeln!(out, "{pad}// @milestone({})", clean_comment(milestone));
            }
            Stmt::Select { arms, .. } => {
                let recv_arms: Vec<_> = arms
                    .iter()
                    .filter_map(|a| match a {
                        SelectArm::Recv {
                            channel,
                            binding,
                            body,
                            ..
                        } => Some((channel, binding, body)),
                        _ => None,
                    })
                    .collect();
                let default_arm = arms.iter().find_map(|a| match a {
                    SelectArm::Default { body, .. } => Some(body),
                    _ => None,
                });
                if recv_arms.len() == 1 && arms.len() <= 2 && (arms.len() == 1 || default_arm.is_some()) {
                    let (ch, binding, body) = recv_arms[0];
                    if ctx.needs_tokio {
                        let rx_lock = await_expr(format!("shared.{}_rx.lock()", san_raw(ch)), ctx);
                        let _ = writeln!(
                            out,
                            "{pad}let __sel = {{ let mut __rx = {rx_lock}; __rx.try_recv() }};"
                        );
                        let _ = writeln!(out, "{pad}match __sel {{");
                    } else {
                        let _ = writeln!(
                            out,
                            "{pad}match shared.{}_rx.lock().unwrap().try_recv() {{",
                            san_raw(ch)
                        );
                    }
                    let _ = writeln!(out, "{pad}    Ok({}) => {{", san(binding));
                    let saved = ctx.locals.clone();
                    ctx.locals.insert(binding.clone());
                    emit_block(body, out, indent + 2, ctx, entries);
                    ctx.locals = saved;
                    let _ = writeln!(out, "{pad}    }}");
                    let _ = writeln!(out, "{pad}    Err(_) => {{");
                    if let Some(def) = default_arm {
                        let saved = ctx.locals.clone();
                        emit_block(def, out, indent + 2, ctx, entries);
                        ctx.locals = saved;
                    }
                    let _ = writeln!(out, "{pad}    }}");
                    let _ = writeln!(out, "{pad}}}");
                } else if ctx.needs_tokio && default_arm.is_some() && !recv_arms.is_empty() {
                    let def = default_arm.unwrap();
                    for (idx, (ch, binding, body)) in recv_arms.iter().enumerate() {
                        let ip = format!("{pad}{}", "    ".repeat(idx));
                        let rx_lock = await_expr(format!("shared.{}_rx.lock()", san_raw(ch)), ctx);
                        let _ = writeln!(
                            out,
                            "{ip}let __sel_{idx} = {{ let mut __rx = {rx_lock}; __rx.try_recv() }};"
                        );
                        let _ = writeln!(out, "{ip}if let Ok({}) = __sel_{idx} {{", san(binding));
                        let saved = ctx.locals.clone();
                        ctx.locals.insert((*binding).clone());
                        emit_block(body, out, indent + idx + 1, ctx, entries);
                        ctx.locals = saved;
                        let _ = writeln!(out, "{ip}}} else {{");
                    }
                    let saved = ctx.locals.clone();
                    emit_block(def, out, indent + recv_arms.len(), ctx, entries);
                    ctx.locals = saved;
                    for idx in (0..recv_arms.len()).rev() {
                        let ip = format!("{pad}{}", "    ".repeat(idx));
                        let _ = writeln!(out, "{ip}}}");
                    }
                } else if ctx.needs_tokio && default_arm.is_none() && !arms.is_empty() {
                    let wrap_rt = !ctx.in_async;
                    let saved_in_async = ctx.in_async;
                    if wrap_rt {
                        let _ = writeln!(out, "{pad}__rt.block_on(async {{");
                        ctx.in_async = true;
                    }
                    let sp = if wrap_rt {
                        format!("{pad}    ")
                    } else {
                        pad.clone()
                    };
                    let si = if wrap_rt { indent + 1 } else { indent };
                    let _ = writeln!(out, "{sp}tokio::select! {{");
                    for arm in arms {
                        match arm {
                            SelectArm::Recv {
                                channel,
                                binding,
                                body,
                                ..
                            } => {
                                let _ = writeln!(
                                    out,
                                    "{sp}    Some({}) = async {{ shared.{}_rx.lock().await.recv().await }} => {{",
                                    san(binding),
                                    san_raw(channel)
                                );
                                let saved = ctx.locals.clone();
                                ctx.locals.insert(binding.clone());
                                emit_block(body, out, si + 2, ctx, entries);
                                ctx.locals = saved;
                                let _ = writeln!(out, "{sp}    }}");
                            }
                            SelectArm::Acquire {
                                semaphore,
                                count,
                                body,
                                ..
                            } => {
                                let n = count.unwrap_or(1);
                                let _ = writeln!(
                                    out,
                                    "{sp}    Ok(__permit) = shared.{}.acquire_many({n}) => {{",
                                    san(semaphore)
                                );
                                let _ = writeln!(out, "{sp}        __permit.forget();");
                                let saved = ctx.locals.clone();
                                emit_block(body, out, si + 2, ctx, entries);
                                ctx.locals = saved;
                                let _ = writeln!(out, "{sp}    }}");
                            }
                            SelectArm::Wait { condvar, body, .. } => {
                                let _ = writeln!(
                                    out,
                                    "{sp}    _ = shared.{}.notified() => {{",
                                    san(condvar)
                                );
                                let saved = ctx.locals.clone();
                                emit_block(body, out, si + 2, ctx, entries);
                                ctx.locals = saved;
                                let _ = writeln!(out, "{sp}    }}");
                            }
                            SelectArm::Default { .. } => {}
                        }
                    }
                    let _ = writeln!(out, "{sp}    else => {{}}");
                    let _ = writeln!(out, "{sp}}}");
                    if wrap_rt {
                        ctx.in_async = saved_in_async;
                        let _ = writeln!(out, "{pad}}});");
                    }
                } else if let Some(def) = default_arm {
                    emit_block(def, out, indent, ctx, entries);
                }
            }
            Stmt::Return { value, .. } => {
                if let Some(v) = value {
                    let rendered = render_expr(v, ctx);
                    let _ = writeln!(out, "{pad}return {rendered};");
                } else {
                    let _ = writeln!(out, "{pad}return;");
                }
            }
            Stmt::Await { target, .. } => match target {
                concir_dialects::conc::AwaitTarget::Handle(h) => {
                    let awaited = await_expr(san(h), ctx);
                    let _ = writeln!(out, "{pad}let _ = {awaited};");
                }
                concir_dialects::conc::AwaitTarget::Call { func, args } => {
                    let raw = render_fn_call(func, args, ctx, false);
                    let raw_name = func.join("::");
                    if ctx.async_fns.contains(&raw_name) {
                        let awaited = await_expr(raw, ctx);
                        let _ = writeln!(out, "{pad}let _ = {awaited};");
                    } else {
                        let _ = writeln!(out, "{pad}let _ = {raw};");
                    }
                }
            },
        }
    }
}

fn render_fn_call(func: &[String], args: &[CoreExpr], ctx: &EmitCtx, auto_await: bool) -> String {
    let raw_name = func.join("::");
    let mut call_args = vec!["std::sync::Arc::clone(&shared)".to_string()];
    if let Some((req_locks, _)) = ctx.fn_sigs.get(&raw_name) {
        for lk in req_locks {
            if let Some(gvar) = ctx.guards.get(lk) {
                if ctx.cond_unlocked.contains(gvar) {
                    call_args.push(format!("{gvar}.as_mut().unwrap()"));
                } else {
                    call_args.push(format!("&mut *{gvar}"));
                }
            }
        }
    }
    for a in args {
        call_args.push(render_expr(a, ctx));
    }
    let call = format!("fn_{}({})", san_raw(&raw_name), call_args.join(", "));
    if auto_await && ctx.needs_tokio && ctx.async_fns.contains(&raw_name) {
        await_expr(call, ctx)
    } else {
        call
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
