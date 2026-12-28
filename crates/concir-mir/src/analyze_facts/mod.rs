//! Alias resolution & static MIR facts extraction:
//! - `O1` hole purity (`@hole_begin .. @hole_end`)
//! - `O3` data-guard verification (forward must-hold lock dataflow)
//! - `lock_across_await` (coroutine `Suspend*` variant guard check)
//! - `toctou_splits` (drop-and-reacquire carried variable check)
//! - `soundness_boundary` (source + MIR raw-pointer checks)

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use concir_core::loc::Location;
use concir_core::verdict::SoundnessBoundary;
use concir_dialects::conc::LockMode;
use concir_dialects::cs::{
    AccessKind, AwaitSuspensionFact, DataGuardFact, MirFacts, PurityFact, ToctouSplitFact,
};

use crate::mir_parser::{parse_local_id, MirFn, MirStmt, MirTerm};
use crate::source_meta::SourceMeta;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardInfo {
    pub resource: String,
    pub mode: LockMode,
    pub inner_struct: Option<String>,
    pub is_chan_rx: bool,
}

#[derive(Debug, Clone, Default)]
pub struct FunctionAliases {
    pub shared_locals: BTreeSet<u32>,
    pub shared_field_ptrs: BTreeMap<u32, (String, String)>, // local -> (field_name, field_ty)
    pub standalone_locks: BTreeMap<u32, (String, String)>,  // local -> (resource, ty)
    pub pending_guard_results: BTreeMap<u32, GuardInfo>,
    pub guard_locals: BTreeMap<u32, GuardInfo>,
    pub deref_locals: BTreeMap<u32, GuardInfo>,
    pub sem_locals: BTreeMap<u32, String>,
    pub cv_locals: BTreeMap<u32, String>,
    pub tx_locals: BTreeMap<u32, String>,
    pub rx_locals: BTreeMap<u32, String>,
    pub atomic_locals: BTreeMap<u32, String>,
}

impl FunctionAliases {
    /// Resolve a field projection expression like `((*_5).0: i64)` or `(*_5).0`
    /// into `(resource_name, field_name)` if `_5` derefs a known lock guard.
    pub fn resolve_guarded_field(
        &self,
        place: &str,
        meta: &SourceMeta,
    ) -> Option<(String, String)> {
        let (local_id, field_idx) = parse_deref_field(place)?;
        let g = self.deref_locals.get(&local_id)?;
        let sname = g.inner_struct.as_deref()?;
        let fields = meta.structs.get(sname)?;
        let field = fields.iter().find(|f| f.index == field_idx)?;
        Some((g.resource.clone(), field.name.clone()))
    }

    /// Resolve a direct field projection on `Shared` (`((*_s).idx)` or `&((*_s).idx)`).
    pub fn resolve_shared_field(
        &self,
        place: &str,
        meta: &SourceMeta,
    ) -> Option<(String, String)> {
        let (local_id, field_idx) = parse_ref_deref_field(place)?;
        if !self.shared_locals.contains(&local_id) {
            return None;
        }
        let fields = meta.structs.get("Shared")?;
        let field = fields.iter().find(|f| f.index == field_idx)?;
        Some((field.name.clone(), field.ty.clone()))
    }
}

fn strip_balanced_outer_parens(mut s: &str) -> &str {
    loop {
        s = s.trim();
        let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) else {
            return s;
        };
        let bytes = s.as_bytes();
        let mut depth = 0i32;
        let mut wraps_all = true;
        for (i, &b) in bytes.iter().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 && i + 1 < bytes.len() {
                        wraps_all = false;
                        break;
                    }
                }
                _ => {}
            }
        }
        if wraps_all && depth == 0 {
            s = inner;
        } else {
            return s;
        }
    }
}

fn strip_trailing_type_annot(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'>' if i.checked_sub(1).map(|p| bytes[p]) != Some(b'-') => depth -= 1,
            b':' if depth == 0 => {
                if bytes.get(i + 1) == Some(&b':') {
                    i += 2;
                    continue;
                }
                return s[..i].trim();
            }
            _ => {}
        }
        i += 1;
    }
    s.trim()
}

/// Strictly parse a standalone `((*_N).K: Ty)` / `(*_N).K` / `copy ((*_N).K: Ty)` into `(N, K)`.
pub fn parse_deref_field(raw: &str) -> Option<(u32, usize)> {
    let mut s = raw
        .trim()
        .strip_prefix("copy ")
        .or_else(|| raw.trim().strip_prefix("move "))
        .unwrap_or(raw.trim());
    s = strip_balanced_outer_parens(s);
    s = strip_trailing_type_annot(s);
    s = strip_balanced_outer_parens(s);
    let after_star = s.strip_prefix("(*_")?;
    let num_len = after_star.bytes().take_while(|b| b.is_ascii_digit()).count();
    if num_len == 0 {
        return None;
    }
    let local_id = after_star[..num_len].parse::<u32>().ok()?;
    let after_idx_prefix = after_star[num_len..].strip_prefix(").")?;
    let idx_len = after_idx_prefix
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if idx_len == 0 || idx_len != after_idx_prefix.len() {
        return None;
    }
    let field_idx = after_idx_prefix.parse::<usize>().ok()?;
    Some((local_id, field_idx))
}

/// Parse `&((*_N).K: Ty)`, `&mut (*_N).K`, `&raw const (*_N).K`, or bare `(*_N).K`.
pub fn parse_ref_deref_field(raw: &str) -> Option<(u32, usize)> {
    let t = raw.trim();
    let inner = t
        .strip_prefix("&raw const ")
        .or_else(|| t.strip_prefix("&raw mut "))
        .or_else(|| t.strip_prefix("&mut "))
        .or_else(|| t.strip_prefix('&'))
        .unwrap_or(t);
    parse_deref_field(inner)
}

/// Extract every `(*_N).K` projection occurring anywhere inside a compound MIR expression.
pub fn extract_all_deref_fields(raw: &str) -> Vec<(u32, usize)> {
    let mut out = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() {
        if &bytes[i..i + 3] == b"(*_" {
            let start = i + 3;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start && bytes.get(j) == Some(&b')') && bytes.get(j + 1) == Some(&b'.') {
                let k_start = j + 2;
                let mut k = k_start;
                while k < bytes.len() && bytes[k].is_ascii_digit() {
                    k += 1;
                }
                if k > k_start
                    && let Ok(local_id) = raw[start..j].parse::<u32>()
                    && let Ok(field_idx) = raw[k_start..k].parse::<usize>()
                {
                    out.push((local_id, field_idx));
                    i = k;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Build local-to-resource alias table by running a fixed-point pass over `mir_fn`.
pub fn resolve_function_aliases(mir_fn: &MirFn, meta: &SourceMeta) -> FunctionAliases {
    let mut al = FunctionAliases::default();

    for (id, ty) in &mir_fn.params {
        let compact = ty.replace(' ', "");
        if compact.contains("Shared") {
            al.shared_locals.insert(*id);
        } else if compact.contains("Mutex<") || compact.contains("RwLock<") {
            let name = mir_fn
                .debug_names
                .get(id)
                .cloned()
                .unwrap_or_else(|| format!("lock_{id}"));
            al.standalone_locks.insert(*id, (name, ty.clone()));
        }
    }

    // Coroutine fields and closure captures carry `Arc<Shared>` / `&Arc<Shared>`.
    for (local_id, ty) in &mir_fn.locals {
        let compact = ty.replace(' ', "");
        if compact.contains("Arc<Shared>")
            || compact == "&Shared"
            || compact == "&mutShared"
            || compact == "Shared"
        {
            al.shared_locals.insert(*local_id);
        }
    }

    for _ in 0..64 {
        let mut changed = false;
        for bb in mir_fn.blocks.values() {
            if bb.is_cleanup {
                continue;
            }
            for stmt in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, .. } = stmt {
                    let Some(dst) = parse_local_id(lhs) else {
                        continue;
                    };
                    if let Some(src_local) = parse_ref_or_copy_local(rhs) {
                        if al.shared_locals.contains(&src_local)
                            && al.shared_locals.insert(dst)
                        {
                            changed = true;
                        }
                        if let Some(v) = al.shared_field_ptrs.get(&src_local).cloned()
                            && al.shared_field_ptrs.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.standalone_locks.get(&src_local).cloned()
                            && al.standalone_locks.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.pending_guard_results.get(&src_local).cloned()
                            && al.pending_guard_results.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.guard_locals.get(&src_local).cloned()
                            && al.guard_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.deref_locals.get(&src_local).cloned()
                            && al.deref_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.sem_locals.get(&src_local).cloned()
                            && al.sem_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.cv_locals.get(&src_local).cloned()
                            && al.cv_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.tx_locals.get(&src_local).cloned()
                            && al.tx_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.rx_locals.get(&src_local).cloned()
                            && al.rx_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                        if let Some(v) = al.atomic_locals.get(&src_local).cloned()
                            && al.atomic_locals.insert(dst, v).is_none()
                        {
                            changed = true;
                        }
                    }
                    // Downcast projections from `Result::Ok` / `ControlFlow::Continue` / `variant#0`.
                    if let Some(src_local) = extract_downcast_ok_local(rhs)
                        && let Some(info) = al.pending_guard_results.get(&src_local).cloned()
                        && al.guard_locals.insert(dst, info).is_none()
                    {
                        changed = true;
                    }
                    // Field pointer projection `&((*_s).k: Ty)`
                    if let Some((fname, fty)) = al.resolve_shared_field(rhs, meta) {
                        let compact = fty.replace(' ', "");
                        if al
                            .shared_field_ptrs
                            .insert(dst, (fname.clone(), fty.clone()))
                            .is_none()
                        {
                            changed = true;
                        }
                        if compact.contains("CountingSemaphore") {
                            al.sem_locals.insert(dst, fname);
                        } else if compact.contains("Condvar") {
                            al.cv_locals.insert(dst, fname);
                        } else if compact.contains("SyncSender<") || compact.contains("Sender<") {
                            let ch = fname.strip_suffix("_tx").unwrap_or(&fname).to_string();
                            al.tx_locals.insert(dst, ch);
                        } else if compact.contains("Atomic") {
                            al.atomic_locals.insert(dst, fname);
                        }
                    }
                    // Coroutine variant projection for `g`: `(((*_22) as variant#3).1: MutexGuard<...>)`
                    if rhs.contains("as variant#")
                        && let Some(ty) = mir_fn.locals.get(&dst)
                        && let Some(g) = parse_guard_from_rhs_local(ty)
                        && al.guard_locals.insert(dst, g).is_none()
                    {
                        changed = true;
                    }
                }
            }
            if let MirTerm::Call {
                dest, func, args, ..
            } = &bb.terminator
            {
                let Some(dest_id) = dest.as_deref().and_then(parse_local_id) else {
                    // Track coroutine field assignments like `(((*_22) as variant#3).1: MutexGuard<...>) = unwrap(...)`
                    if let Some(dest_s) = dest.as_deref()
                        && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                        && (func.contains("unwrap") || func.contains("expect"))
                        && let Some(g) = al.pending_guard_results.get(&arg0).cloned()
                        && let Some(key) = extract_variant_field_local(dest_s)
                    {
                        // Store synthetic negative-free key inside debug? Handled by lock_across_await directly.
                        let _ = (key, g);
                    }
                    continue;
                };
                if func.contains("Arc<Shared> as Deref>::deref")
                    || func.contains("Arc::<Shared> as Deref>::deref")
                    || func.contains("Deref>::deref")
                    || func.contains("DerefMut>::deref_mut")
                {
                    if let Some(arg0) = args.first().and_then(|a| parse_local_id(a)) {
                        if al.shared_locals.contains(&arg0) && al.shared_locals.insert(dest_id) {
                            changed = true;
                        }
                        if let Some(g) = al.guard_locals.get(&arg0).cloned()
                            && al.deref_locals.insert(dest_id, g).is_none()
                        {
                            changed = true;
                        }
                    }
                } else if is_lock_acquire(func) {
                    let mode = lock_mode_from_func(func);
                    if let Some(arg0) = args.first().and_then(|a| parse_local_id(a)) {
                        let resolved = al
                            .shared_field_ptrs
                            .get(&arg0)
                            .cloned()
                            .or_else(|| al.standalone_locks.get(&arg0).cloned());
                        if let Some((rname, rty)) = resolved {
                            let is_rx = rty.contains("Receiver<") && rname.ends_with("_rx");
                            let inner_struct = extract_inner_struct(&rty);
                            let info = GuardInfo {
                                resource: if is_rx {
                                    rname.strip_suffix("_rx").unwrap_or(&rname).to_string()
                                } else {
                                    rname
                                },
                                mode,
                                inner_struct,
                                is_chan_rx: is_rx,
                            };
                            if al.pending_guard_results.insert(dest_id, info).is_none() {
                                changed = true;
                            }
                        }
                    }
                } else if func.contains("Try>::branch")
                    && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                    && let Some(info) = al.pending_guard_results.get(&arg0).cloned()
                    && al.pending_guard_results.insert(dest_id, info).is_none()
                {
                    changed = true;
                } else if (func.contains("::unwrap")
                    || func.contains("::expect")
                    || func.contains("PoisonError::into_inner")
                    || func.contains("unwrap_or_else"))
                    && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                    && let Some(info) = al.pending_guard_results.get(&arg0).cloned()
                    && al.guard_locals.insert(dest_id, info).is_none()
                {
                    changed = true;
                } else if func.contains("Condvar::wait")
                    && let Some(arg1) = args.get(1).and_then(|a| parse_local_id(a))
                    && let Some(info) = al.guard_locals.get(&arg1).cloned()
                    && al.pending_guard_results.insert(dest_id, info).is_none()
                {
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    al
}

/// Analyze all [`MirFacts`] across the parsed MIR bodies and source metadata.
pub fn analyze_mir_facts(mir_fns: &[MirFn], meta: &SourceMeta) -> (MirFacts, bool) {
    let mut o1_purity = Vec::new();
    let mut o3_data_guards = Vec::new();
    let mut lock_across_await = Vec::new();
    let mut toctou_splits = Vec::new();
    let mut raw_ptr_seen = false;
    let mut dynamic_lock_reasons = Vec::new();
    let mut fn_aliases_map: BTreeMap<String, FunctionAliases> = BTreeMap::new();

    for mir_fn in mir_fns {
        // Detect raw pointer MIR patterns (skip safe compiler-generated coroutine Context transmutes).
        for bb in mir_fn.blocks.values() {
            for stmt in &bb.stmts {
                if let MirStmt::Assign { rhs, .. } = stmt
                    && rhs.contains("(PtrToPtr)")
                {
                    raw_ptr_seen = true;
                }
            }
        }
        // Detect dynamic lock collections in MIR local types.
        for ty in mir_fn.locals.values() {
            if is_dynamic_lock_collection_type(ty) {
                dynamic_lock_reasons.push(concir_core::verdict::BoundaryReason {
                    kind: "dynamic_lock_collection".into(),
                    detail: format!(
                        "MIR local in '{}' has dynamic lock collection type `{ty}`",
                        mir_fn.name
                    ),
                    loc: Location::Named {
                        label: mir_fn.name.clone(),
                        child: Box::new(Location::Unknown),
                    },
                });
                break;
            }
        }

        // 1. `lock_across_await` via coroutine layout `Suspend*` variants.
        for (variant, fields) in &mir_fn.suspend_variants {
            for f in fields {
                if let Some(ty) = mir_fn.coroutine_fields.get(f) {
                    let is_std_guard = (ty.contains("MutexGuard")
                        || ty.contains("RwLockReadGuard")
                        || ty.contains("RwLockWriteGuard"))
                        && !ty.contains("tokio::sync::")
                        && !ty.contains("async_lock::");
                    if is_std_guard {
                        let resource = extract_inner_struct(ty).unwrap_or_else(|| variant.clone());
                        lock_across_await.push(AwaitSuspensionFact {
                            fn_name: mir_fn.name.clone(),
                            held_guard_type: ty.clone(),
                            resource,
                            loc: Location::Named {
                            label: format!("{}::{variant}", mir_fn.name),
                            child: Box::new(Location::Unknown),
                        },
                        });
                    }
                }
            }
        }

        // Skip internal helper impls (`CountingSemaphore::*`, `Shared::new`).
        if mir_fn.name.contains("CountingSemaphore") || is_constructor_fn(&mir_fn.name) {
            continue;
        }

        let aliases = resolve_function_aliases(mir_fn, meta);
        let (in_held, out_held) = compute_must_hold_locks(mir_fn, &aliases);

        // 2. `O3` data-guard checks across non-cleanup basic blocks.
        for (bid, bb) in &mir_fn.blocks {
            if bb.is_cleanup {
                continue;
            }
            let held = in_held.get(bid).cloned().unwrap_or_default();
            for stmt in &bb.stmts {
                if let MirStmt::Assign { lhs, rhs, loc } = stmt {
                    if let Some((res, field)) = aliases.resolve_guarded_field(lhs, meta) {
                        o3_data_guards.push(DataGuardFact {
                            field: format!("{res}.{field}"),
                            access_kind: AccessKind::Write,
                            required_lock: Some(res),
                            definitely_held_locks: held.clone(),
                            loc: loc.clone(),
                        });
                    }
                    for (lid, fidx) in extract_all_deref_fields(rhs) {
                        if let Some(g) = aliases.deref_locals.get(&lid)
                            && let Some(sname) = g.inner_struct.as_deref()
                            && let Some(fields) = meta.structs.get(sname)
                            && let Some(field) = fields.iter().find(|f| f.index == fidx)
                        {
                            o3_data_guards.push(DataGuardFact {
                                field: format!("{}.{}", g.resource, field.name),
                                access_kind: AccessKind::Read,
                                required_lock: Some(g.resource.clone()),
                                definitely_held_locks: held.clone(),
                                loc: loc.clone(),
                            });
                        }
                    }
                    // Check unguarded plain/Cell/RefCell/UnsafeCell field accesses on `Shared`.
                    if let Some((fname, _)) = aliases.resolve_shared_field(lhs, meta)
                        && meta.unguarded_shared_fields.iter().any(|(_, f, _, _)| f == &fname)
                    {
                        o3_data_guards.push(DataGuardFact {
                            field: format!("Shared.{fname}"),
                            access_kind: AccessKind::Write,
                            required_lock: Some("Shared::unguarded".into()),
                            definitely_held_locks: held.clone(),
                            loc: loc.clone(),
                        });
                    }
                }
            }
            if let MirTerm::Call {
                func, args, loc, ..
            } = &bb.terminator
                && (func.contains("Cell::") || func.contains("RefCell::") || func.contains("UnsafeCell::"))
                && let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                && let Some((fname, _)) = aliases.shared_field_ptrs.get(&arg0)
                && meta.unguarded_shared_fields.iter().any(|(_, f, _, _)| f == fname)
            {
                let ak = if func.contains("UnsafeCell::")
                    || func.contains("set")
                    || func.contains("borrow_mut")
                    || func.contains("replace")
                    || func.contains("swap")
                    || func.contains("take")
                    || func.contains("get_mut")
                {
                    AccessKind::Write
                } else {
                    AccessKind::Read
                };
                o3_data_guards.push(DataGuardFact {
                    field: format!("Shared.{fname}"),
                    access_kind: ak,
                    required_lock: Some("Shared::unguarded".into()),
                    definitely_held_locks: held.clone(),
                    loc: loc.clone(),
                });
            }
        }

        // 3. `toctou_splits`: taint locals from a guarded field read, check reuse after release+reacquire.
        detect_toctou(mir_fn, &aliases, meta, &in_held, &out_held, &mut toctou_splits);
        fn_aliases_map.insert(mir_fn.name.clone(), aliases);
    }

    // 4. `O1` hole purity checks (transitive call graph) against all `@hole_begin .. @hole_end` regions.
    let mut impure_fns: BTreeSet<String> = BTreeSet::new();
    for mir_fn in mir_fns {
        if mir_fn.name.contains("CountingSemaphore") {
            continue;
        }
        let aliases = fn_aliases_map.get(&mir_fn.name);
        let direct_impure = mir_fn.blocks.values().any(|bb| {
            !bb.is_cleanup
                && matches!(&bb.terminator, MirTerm::Call { func, args, .. }
                    if is_sync_or_async_call(func) || is_guard_drop_call(func, args, aliases))
        });
        if direct_impure {
            impure_fns.insert(mir_fn.name.clone());
        }
    }
    loop {
        let mut changed = false;
        for mir_fn in mir_fns {
            if mir_fn.name.contains("CountingSemaphore") || impure_fns.contains(&mir_fn.name) {
                continue;
            }
            let calls_impure = mir_fn.blocks.values().any(|bb| {
                !bb.is_cleanup
                    && matches!(&bb.terminator, MirTerm::Call { func, .. }
                        if impure_fns.contains(normalize_callee_name(func)))
            });
            if calls_impure && impure_fns.insert(mir_fn.name.clone()) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    // MITIGATION(temporary, #11/#19): disallow ALL crate-local helper calls inside @hole
    // pending a final purity design.
    let local_fn_names: BTreeSet<&str> = mir_fns.iter().map(|f| f.name.as_str()).collect();

    for hole in &meta.holes {
        let mut chain = Vec::new();
        for mir_fn in mir_fns {
            if mir_fn.name.contains("CountingSemaphore") {
                continue;
            }
            let aliases = fn_aliases_map.get(&mir_fn.name);
            for bb in mir_fn.blocks.values() {
                if bb.is_cleanup {
                    continue;
                }
                if let MirTerm::Call { func, args, loc, .. } = &bb.terminator
                    && loc_in_region(loc, &hole.file, hole.start_line, hole.end_line)
                    && (is_sync_or_async_call(func)
                        || is_guard_drop_call(func, args, aliases)
                        || impure_fns.contains(normalize_callee_name(func))
                        || local_fn_names.contains(normalize_callee_name(func)))
                {
                    let short = normalize_callee_name(func).to_string();
                    if !chain.contains(&short) {
                        chain.push(short);
                    }
                }
            }
        }
        o1_purity.push(PurityFact {
            hole_id: hole.id.clone(),
            pure: chain.is_empty(),
            chain,
            loc: Location::RustSpan {
                file: hole.file.clone(),
                line: hole.start_line,
                col: 1,
                end_line: hole.end_line,
                end_col: 1,
            },
        });
    }

    let mut all_reasons = meta.boundary_reasons.clone();
    all_reasons.extend(dynamic_lock_reasons);
    let soundness_boundary = if all_reasons.is_empty() {
        SoundnessBoundary::complete()
    } else {
        SoundnessBoundary::incomplete(all_reasons)
    };

    (
        MirFacts {
            o1_purity,
            o3_data_guards,
            lock_across_await,
            toctou_splits,
            soundness_boundary,
        },
        raw_ptr_seen,
    )
}


mod toctou;
pub use toctou::*;
