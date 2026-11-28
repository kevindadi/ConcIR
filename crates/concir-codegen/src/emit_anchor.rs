//! Idiomatic Safe-Rust Anchor codegen (`#![forbid(unsafe_code)]`, cohesive
//! `Mutex<Payload>`/`RwLock<Payload>`, `std::sync::mpsc`, `TypeHole`s, and
//! `@fn_begin(...)` anchors filled by an LLM and verified by `rustc` + `spn` + `O3`).

use std::collections::BTreeMap;

use concir_sem::ids::{ModuleId, ResourceId, SlotRef};
use concir_sem::program::{ResKind, SemFunction, SemOp, SemProgram};

use crate::{
    default_expr, program_name, program_needs_domain, sanitize, CodegenMap, CodegenResource,
    FnHole, Gen, Generated, O3Obligation,
};

pub(crate) fn collect_o3_obligations(
    program: &SemProgram,
    g: &mut Gen<'_>,
    anchor_mode: bool,
) -> Vec<O3Obligation> {
    let mut out = Vec::new();
    let mut seq = 0usize;
    for func in program.functions() {
        let mod_name = program.module_name(func.module).to_string();
        let fn_anchor = format!("fn_{}_{}", sanitize(&mod_name), sanitize(&func.name));
        for stmt in &func.body {
            if let SemOp::SeqHole {
                id,
                updates_modeled,
                req,
                ..
            } = &stmt.op
            {
                let eff_req = if req.is_empty() {
                    stmt.req.clone()
                } else {
                    req.clone()
                };
                for u in updates_modeled {
                    if let SlotRef::Shared(rid) = u.target {
                        seq += 1;
                        let r = program.resource(rid);
                        let target_res = g.resource_fqn(rid);
                        let mut expr = g.render_expr(&mod_name, &func.name, &stmt.sid, &u.expr);
                        if anchor_mode {
                            for res in program.resources() {
                                let rd = g.render_shared_read(res.id);
                                expr = expr.replace(&rd, &sanitize(&res.name));
                            }
                        }
                        out.push(O3Obligation {
                            id: format!("o3_{seq}"),
                            anchor_id: if anchor_mode {
                                fn_anchor.clone()
                            } else {
                                id.clone()
                            },
                            module: mod_name.clone(),
                            function: func.name.clone(),
                            sid: stmt.sid.clone(),
                            target_resource: target_res,
                            target_field: sanitize(&r.name),
                            expr,
                            req: eff_req.clone(),
                        });
                    }
                }
            }
        }
    }
    out
}

fn format_protocol_line(program: &SemProgram, op: &SemOp) -> Option<String> {
    let rname = |rid: ResourceId| {
        let r = program.resource(rid);
        format!("{}::{}", program.module_name(r.module), r.name)
    };
    Some(match op {
        SemOp::MutexLock { resource } => format!("mutex_lock({})", rname(*resource)),
        SemOp::MutexUnlock { resource } => format!("mutex_unlock({})", rname(*resource)),
        SemOp::RwLockRead { resource } => format!("rwlock_read({})", rname(*resource)),
        SemOp::RwLockWrite { resource } => format!("rwlock_write({})", rname(*resource)),
        SemOp::RwLockUnlock { resource } => format!("rwlock_unlock({})", rname(*resource)),
        SemOp::CondvarWait { condvar, lock } => {
            format!("condvar_wait({}, {})", rname(*condvar), rname(*lock))
        }
        SemOp::CondvarNotify { condvar } => format!("condvar_notify({})", rname(*condvar)),
        SemOp::CondvarNotifyAll { condvar } => format!("condvar_notify_all({})", rname(*condvar)),
        SemOp::ChannelSend { channel, .. } => format!("channel_send({})", rname(*channel)),
        SemOp::ChannelRecv { channel, .. } => format!("channel_recv({})", rname(*channel)),
        SemOp::SemaphoreAcquire { resource, count } => {
            format!("semaphore_acquire({}, {count})", rname(*resource))
        }
        SemOp::SemaphoreRelease { resource, count } => {
            format!("semaphore_release({}, {count})", rname(*resource))
        }
        SemOp::AtomicLoad { resource, ordering, .. } => {
            format!("atomic_load({}, {:?})", rname(*resource), ordering)
        }
        SemOp::AtomicStore { resource, ordering, .. } => {
            format!("atomic_store({}, {:?})", rname(*resource), ordering)
        }
        SemOp::AtomicCas { resource, ordering, .. } => {
            format!("atomic_cas({}, {:?})", rname(*resource), ordering)
        }
        SemOp::Spawn { func, handle } => {
            let cf = program.function(*func);
            format!("spawn({}::{} as {handle})", program.module_name(cf.module), cf.name)
        }
        SemOp::Scope { funcs } => {
            let names: Vec<String> = funcs
                .iter()
                .map(|fid| {
                    let cf = program.function(*fid);
                    format!("{}::{}", program.module_name(cf.module), cf.name)
                })
                .collect();
            format!("scope([{}])", names.join(", "))
        }
        SemOp::Join { handle } => format!("join({handle})"),
        SemOp::Call { func, .. } => {
            let cf = program.function(*func);
            format!("call({}::{})", program.module_name(cf.module), cf.name)
        }
        SemOp::SeqHole {
            id,
            desc,
            updates_modeled,
            ..
        } => {
            let upds: Vec<String> = updates_modeled
                .iter()
                .filter_map(|u| match u.target {
                    SlotRef::Shared(rid) => Some(program.resource(rid).name.clone()),
                    _ => None,
                })
                .collect();
            format!("seq_hole({id}: {desc}; updates={})", upds.join(", "))
        }
        _ => return None,
    })
}

fn entry_is_pure_spawner(func: &SemFunction) -> bool {
    !func.body.is_empty()
        && func.body.iter().all(|s| {
            matches!(
                s.op,
                SemOp::Nop
                    | SemOp::AssignLocal { .. }
                    | SemOp::Spawn { .. }
                    | SemOp::Scope { .. }
                    | SemOp::Join { .. }
                    | SemOp::Call { .. }
                    | SemOp::Goto { .. }
                    | SemOp::Return { .. }
            )
        })
}

fn emit_pure_entry_body(program: &SemProgram, g: &mut Gen<'_>, func: &SemFunction, indent: &str) {
    let mod_name = program.module_name(func.module).to_string();
    let fn_name = format!("cf_{}", sanitize(&func.name));
    g.emit(format!("{indent}pub(crate) fn {fn_name}(shared: std::sync::Arc<crate::Shared>) {{"));
    let mut has_stmt = false;
    for stmt in &func.body {
        match &stmt.op {
            SemOp::Scope { funcs } => {
                has_stmt = true;
                g.emit(format!("{indent}    let mut __hs = Vec::new();"));
                for fid in funcs {
                    let cf = g.fn_ref(*fid);
                    g.emit(format!("{indent}    {{"));
                    g.emit(format!("{indent}        let __sh = shared.clone();"));
                    g.emit(format!(
                        "{indent}        __hs.push(std::thread::spawn(move || {cf}(__sh)));"
                    ));
                    g.emit(format!("{indent}    }}"));
                }
                g.emit(format!("{indent}    for __h in __hs {{ __h.join().unwrap(); }}"));
            }
            SemOp::Spawn { func: child, handle } => {
                has_stmt = true;
                let cf = g.fn_ref(*child);
                let h = format!("_h_{}", sanitize(handle));
                g.emit(format!("{indent}    let {h} = {{"));
                g.emit(format!("{indent}        let __sh = shared.clone();"));
                g.emit(format!(
                    "{indent}        std::thread::spawn(move || {cf}(__sh))"
                ));
                g.emit(format!("{indent}    }};"));
            }
            SemOp::Join { handle } => {
                has_stmt = true;
                let h = format!("_h_{}", sanitize(handle));
                g.emit(format!("{indent}    {h}.join().unwrap();"));
            }
            SemOp::Call { func: callee, .. } => {
                has_stmt = true;
                let cf = g.fn_ref(*callee);
                g.emit(format!("{indent}    {cf}(shared.clone());"));
            }
            _ => {}
        }
    }
    if !has_stmt {
        g.emit(format!("{indent}    let _ = &shared;"));
    }
    let _ = mod_name;
    g.emit(format!("{indent}}}"));
    g.emit("");
}

fn emit_anchor_function(
    program: &SemProgram,
    g: &mut Gen<'_>,
    func: &SemFunction,
    fn_holes: &mut Vec<FnHole>,
    indent: &str,
) -> Result<(), String> {
    let mod_name = program.module_name(func.module).to_string();
    let s_fn = sanitize(&func.name);
    let anchor_id = format!("fn_{}_{}", sanitize(&mod_name), s_fn);
    let fqn_str = format!("{mod_name}::{}", func.name);

    let mut params_sig = vec!["shared: std::sync::Arc<crate::Shared>".to_string()];
    for p in &func.params {
        let rt = g.resolve_rust_ty(func.module, Some(&p.raw_ty), &p.ty, false)?;
        params_sig.push(format!("_p_{}: {rt}", sanitize(&p.name)));
    }
    let ret_sig = match &func.returns {
        Some(ret) => {
            let rt = g.resolve_rust_ty(func.module, Some(&ret.raw_ty), &ret.ty, false)?;
            format!(" -> {rt}")
        }
        None => String::new(),
    };
    let ret_body = match &func.returns {
        Some(ret) => {
            let rt = g.resolve_rust_ty(func.module, Some(&ret.raw_ty), &ret.ty, false)?;
            format!("    {};", default_expr(&rt))
        }
        None => String::new(),
    };
    let signature = format!("pub(crate) fn cf_{s_fn}({}){ret_sig}", params_sig.join(", "));

    let mut protocol_steps = Vec::new();
    let mut fn_req: Vec<String> = func.body.iter().flat_map(|s| s.req.clone()).collect();
    fn_req.sort();
    fn_req.dedup();
    for stmt in &func.body {
        if let Some(step) = format_protocol_line(program, &stmt.op) {
            protocol_steps.push(format!("{}: {step}", stmt.sid));
        }
    }

    g.emit(format!("{indent}/* @fn_begin({anchor_id}) */"));
    let start_line = g.lines.len();
    g.emit(format!("{indent}{signature} {{"));
    if protocol_steps.is_empty() {
        g.emit(format!("{indent}    // @concir-protocol: pure_step"));
    } else {
        for p in &protocol_steps {
            g.emit(format!("{indent}    // @concir-protocol: {p}"));
        }
    }
    g.emit(format!("{indent}    let _ = &shared;"));
    if !ret_body.is_empty() {
        g.emit(format!("{indent}{ret_body}"));
    }
    g.emit(format!("{indent}}}"));
    g.emit(format!("{indent}/* @fn_end({anchor_id}) */"));
    let end_line = g.lines.len();
    g.emit("");

    fn_holes.push(FnHole {
        id: anchor_id,
        module: mod_name,
        function: func.name.clone(),
        fqn: fqn_str,
        file: g.current_file.clone(),
        start_line,
        end_line,
        signature,
        protocol_steps,
        req: fn_req,
    });
    Ok(())
}

pub(crate) fn generate_anchor(program: &SemProgram) -> Result<Generated, String> {
    let mut g = Gen::new(program);
    let needs_domain = program_needs_domain(program);
    let multi_file = program.module_names().len() > 1;
    let entry_module = program.entry_module();
    let has_channels = program
        .resources()
        .iter()
        .any(|r| r.kind == ResKind::Channel);
    let has_semaphores = program
        .resources()
        .iter()
        .any(|r| r.kind == ResKind::Semaphore);

    // Group Var resources by their protecting Mutex/RwLock for cohesive Safe Rust payloads.
    let mut lock_vars: BTreeMap<ResourceId, Vec<ResourceId>> = BTreeMap::new();
    for (&var_id, &lock_id) in program.protection() {
        lock_vars.entry(lock_id).or_default().push(var_id);
    }
    for vars in lock_vars.values_mut() {
        vars.sort_by_key(|r| r.0);
    }

    g.emit("#![forbid(unsafe_code)]");
    g.emit("// Generated by `concir-backend codegen --mode anchor`.");
    if needs_domain {
        g.emit("pub(crate) mod domain;");
    }
    g.emit("use std::sync::Arc;");
    g.emit("");

    if has_channels {
        g.emit("#[allow(dead_code)]");
        g.emit("pub(crate) struct MpscChannel<T> {");
        g.emit("    pub tx: std::sync::mpsc::SyncSender<T>,");
        g.emit("    pub rx: std::sync::Mutex<std::sync::mpsc::Receiver<T>>,");
        g.emit("}");
        g.emit("impl<T> MpscChannel<T> {");
        g.emit("    pub(crate) fn new(cap: usize) -> Self {");
        g.emit("        let (tx, rx) = std::sync::mpsc::sync_channel(cap);");
        g.emit("        Self { tx, rx: std::sync::Mutex::new(rx) }");
        g.emit("    }");
        g.emit("    pub(crate) fn send(&self, val: T) { let _ = self.tx.send(val); }");
        g.emit("    pub(crate) fn recv(&self) -> Result<T, std::sync::mpsc::RecvError> { self.rx.lock().unwrap().recv() }");
        g.emit("}");
        g.emit("");
    }

    if has_semaphores {
        g.emit("#[allow(dead_code)]");
        g.emit("pub(crate) struct CountingSemaphore {");
        g.emit("    permits: std::sync::Mutex<usize>,");
        g.emit("    cv: std::sync::Condvar,");
        g.emit("}");
        g.emit("impl CountingSemaphore {");
        g.emit("    pub(crate) fn new(permits: usize) -> Self {");
        g.emit("        Self { permits: std::sync::Mutex::new(permits), cv: std::sync::Condvar::new() }");
        g.emit("    }");
        g.emit("    pub(crate) fn acquire(&self, n: usize) {");
        g.emit("        let mut count = self.cv.wait_while(self.permits.lock().unwrap(), |p| *p < n).unwrap();");
        g.emit("        *count -= n;");
        g.emit("    }");
        g.emit("    pub(crate) fn release(&self, n: usize) {");
        g.emit("        *self.permits.lock().unwrap() += n;");
        g.emit("        self.cv.notify_all();");
        g.emit("    }");
        g.emit("}");
        g.emit("");
    }

    // Cohesive Guarded_<lock> payload structs for protected Vars.
    let mut guarded_structs: BTreeMap<ResourceId, (String, Vec<(String, String, String)>)> =
        BTreeMap::new();
    for (&lock_id, var_ids) in &lock_vars {
        let lk = program.resource(lock_id);
        let struct_name = format!("Guarded_{}", g.field(lock_id));
        let mut fields = Vec::new();
        if let Some(bt) = &lk.ty {
            let rt = g.resolve_rust_ty(lk.module, lk.raw_ty.as_ref(), bt, false)?;
            fields.push(("payload".to_string(), rt.clone(), default_expr(&rt)));
        }
        for &vid in var_ids {
            let v = program.resource(vid);
            let bt = v.ty.as_ref().ok_or("protected Var missing type")?;
            let rt = g.resolve_rust_ty(v.module, v.raw_ty.as_ref(), bt, false)?;
            let init = match &v.init {
                Some(val) => g.render_value_typed(val, v.module, v.raw_ty.as_ref(), bt)?,
                None => default_expr(&rt),
            };
            fields.push((sanitize(&v.name), rt, init));
        }
        g.emit("#[allow(dead_code)]");
        g.emit("#[derive(Clone, Debug, Default, PartialEq)]");
        g.emit(format!("pub(crate) struct {struct_name} {{"));
        for (fname, rt, _) in &fields {
            g.emit(format!("    pub {fname}: {rt},"));
        }
        g.emit("}");
        g.emit("");
        guarded_structs.insert(lock_id, (struct_name, fields));
    }

    // Shared container with resource anchor attributes for SPN.
    g.emit("#[allow(dead_code)]");
    g.emit("pub(crate) struct Shared {");
    let mut codegen_resources = Vec::new();
    let mut shared_inits = Vec::new();
    for r in program.resources() {
        let f = g.field(r.id);
        let fqn_str = g.resource_fqn(r.id);
        let kind_str = match r.kind {
            ResKind::Mutex => "Mutex",
            ResKind::Condvar => "Condvar",
            ResKind::Semaphore => "Semaphore",
            ResKind::Channel => "Channel",
            ResKind::RwLock => "RwLock",
            ResKind::Var => "Var",
            ResKind::Atomic => "Atomic",
        };
        codegen_resources.push(CodegenResource {
            fqn: fqn_str.clone(),
            field: f.clone(),
            kind: kind_str.to_string(),
        });

        let (ty, init_expr) = match r.kind {
            ResKind::Mutex => {
                if let Some((sname, fields)) = guarded_structs.get(&r.id) {
                    let inits: Vec<String> = fields
                        .iter()
                        .map(|(k, _, v)| format!("{k}: {v}"))
                        .collect();
                    (
                        format!("Arc<std::sync::Mutex<{sname}>>"),
                        format!("Arc::new(std::sync::Mutex::new({sname} {{ {} }}))", inits.join(", ")),
                    )
                } else if let Some(bt) = &r.ty {
                    let rt = g.resolve_rust_ty(r.module, r.raw_ty.as_ref(), bt, false)?;
                    let v = default_expr(&rt);
                    (
                        format!("Arc<std::sync::Mutex<{rt}>>"),
                        format!("Arc::new(std::sync::Mutex::new({v}))"),
                    )
                } else {
                    (
                        "Arc<std::sync::Mutex<()>>".to_string(),
                        "Arc::new(std::sync::Mutex::new(()))".to_string(),
                    )
                }
            }
            ResKind::RwLock => {
                if let Some((sname, fields)) = guarded_structs.get(&r.id) {
                    let inits: Vec<String> = fields
                        .iter()
                        .map(|(k, _, v)| format!("{k}: {v}"))
                        .collect();
                    (
                        format!("Arc<std::sync::RwLock<{sname}>>"),
                        format!("Arc::new(std::sync::RwLock::new({sname} {{ {} }}))", inits.join(", ")),
                    )
                } else if let Some(bt) = &r.ty {
                    let rt = g.resolve_rust_ty(r.module, r.raw_ty.as_ref(), bt, false)?;
                    let v = default_expr(&rt);
                    (
                        format!("Arc<std::sync::RwLock<{rt}>>"),
                        format!("Arc::new(std::sync::RwLock::new({v}))"),
                    )
                } else {
                    (
                        "Arc<std::sync::RwLock<()>>".to_string(),
                        "Arc::new(std::sync::RwLock::new(()))".to_string(),
                    )
                }
            }
            ResKind::Condvar => (
                "Arc<std::sync::Condvar>".to_string(),
                "Arc::new(std::sync::Condvar::new())".to_string(),
            ),
            ResKind::Semaphore => (
                "Arc<crate::CountingSemaphore>".to_string(),
                format!("Arc::new(crate::CountingSemaphore::new({}))", r.permits),
            ),
            ResKind::Channel => {
                let bt = r.ty.as_ref().ok_or("channel resource without a base type")?;
                let rt = g.resolve_rust_ty(r.module, r.raw_ty.as_ref(), bt, false)?;
                (
                    format!("Arc<crate::MpscChannel<{rt}>>"),
                    format!("Arc::new(crate::MpscChannel::new({}))", r.capacity),
                )
            }
            ResKind::Var => {
                if program.protection_lock(r.id).is_some() {
                    // Protected Vars live cohesively inside their Guarded_<lock> Mutex/RwLock.
                    continue;
                }
                let bt = r.ty.as_ref().ok_or("value resource without a type")?;
                let rt = g.resolve_rust_ty(r.module, r.raw_ty.as_ref(), bt, false)?;
                let v = match &r.init {
                    Some(val) => g.render_value_typed(val, r.module, r.raw_ty.as_ref(), bt)?,
                    None => default_expr(&rt),
                };
                (
                    format!("Arc<std::sync::Mutex<{rt}>>"),
                    format!("Arc::new(std::sync::Mutex::new({v}))"),
                )
            }
            ResKind::Atomic => {
                let bt = r.ty.as_ref().ok_or("atomic resource without a type")?;
                let rt = g.resolve_rust_ty(r.module, r.raw_ty.as_ref(), bt, false)?;
                let v = match &r.init {
                    Some(val) => g.render_value_typed(val, r.module, r.raw_ty.as_ref(), bt)?,
                    None => default_expr(&rt),
                };
                match rt.as_str() {
                    "i64" => (
                        "Arc<std::sync::atomic::AtomicI64>".to_string(),
                        format!("Arc::new(std::sync::atomic::AtomicI64::new({v}))"),
                    ),
                    "bool" => (
                        "Arc<std::sync::atomic::AtomicBool>".to_string(),
                        format!("Arc::new(std::sync::atomic::AtomicBool::new({v}))"),
                    ),
                    _ => (
                        format!("Arc<std::sync::Mutex<{rt}>>"),
                        format!("Arc::new(std::sync::Mutex::new({v}))"),
                    ),
                }
            }
        };
        g.emit(format!("    #[doc = \"concir:resource={fqn_str}\"]"));
        g.emit(format!("    pub(crate) {f}: {ty},"));
        shared_inits.push((f, init_expr));
    }
    g.emit("}");
    g.emit("");

    // Emit modules & anchored functions.
    let mut module_order: Vec<ModuleId> = Vec::new();
    for f in program.functions() {
        if !module_order.contains(&f.module) {
            module_order.push(f.module);
        }
    }
    let mut module_files: BTreeMap<String, String> = BTreeMap::new();
    let mut fn_holes: Vec<FnHole> = Vec::new();
    let entry_id = program.entry();

    for m in module_order {
        let mod_name = program.module_name(m).to_string();
        let s_mod = sanitize(&mod_name);
        if multi_file && m != entry_module {
            let rel_file = format!("src/{s_mod}.rs");
            g.emit(format!("#[path = \"{s_mod}.rs\"]"));
            g.emit(format!("pub(crate) mod {s_mod};"));
            g.emit("");

            let saved_lines = std::mem::take(&mut g.lines);
            let saved_file = std::mem::replace(&mut g.current_file, rel_file.clone());
            g.emit(format!("// Module `{mod_name}` (`{rel_file}`)."));
            g.emit("");
            for func in program.functions().iter().filter(|f| f.module == m) {
                if func.id == entry_id && entry_is_pure_spawner(func) {
                    emit_pure_entry_body(program, &mut g, func, "");
                } else {
                    emit_anchor_function(program, &mut g, func, &mut fn_holes, "")?;
                }
            }
            module_files.insert(rel_file, g.lines.join("\n") + "\n");
            g.lines = saved_lines;
            g.current_file = saved_file;
        } else {
            g.emit("#[allow(dead_code)]");
            g.emit(format!("pub(crate) mod {s_mod} {{"));
            for func in program.functions().iter().filter(|f| f.module == m) {
                if func.id == entry_id && entry_is_pure_spawner(func) {
                    emit_pure_entry_body(program, &mut g, func, "    ");
                } else {
                    emit_anchor_function(program, &mut g, func, &mut fn_holes, "    ")?;
                }
            }
            g.emit("}");
            g.emit("");
        }
    }

    let entry = program.function(entry_id);
    let entry_name = format!(
        "crate::{}::cf_{}",
        sanitize(program.module_name(entry.module)),
        sanitize(&entry.name)
    );
    g.emit("fn main() {");
    g.emit("    let shared = Arc::new(Shared {");
    for (f, init_expr) in shared_inits {
        g.emit(format!("        {f}: {init_expr},"));
    }
    g.emit("    });");
    g.emit(format!("    {entry_name}(shared);"));
    g.emit("}");

    let domain_rs = g.build_domain_rs()?;
    let o3_obligations = collect_o3_obligations(program, &mut g, true);

    let map = CodegenMap {
        mode: "anchor".to_string(),
        program: program_name(program),
        sids: BTreeMap::new(),
        holes: Vec::new(),
        hole_ranges: BTreeMap::new(),
        fn_holes,
        fn_hole_ranges: BTreeMap::new(),
        type_holes: g.type_holes.clone(),
        type_hole_ranges: BTreeMap::new(),
        o3_obligations,
        tags: Vec::new(),
        resources: codegen_resources,
    };

    Ok(Generated {
        cargo_toml: "[package]\nname = \"cir_generated\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n".to_string(),
        main_rs: g.lines.join("\n") + "\n",
        trace_rs: None,
        domain_rs,
        module_files,
        map,
    })
}
