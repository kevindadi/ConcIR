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

    /// Resolve a direct field projection on `Shared` (`((*_s).idx)`).
    pub fn resolve_shared_field(
        &self,
        place: &str,
        meta: &SourceMeta,
    ) -> Option<(String, String)> {
        let (local_id, field_idx) = parse_deref_field(place)?;
        if !self.shared_locals.contains(&local_id) {
            return None;
        }
        let fields = meta.structs.get("Shared")?;
        let field = fields.iter().find(|f| f.index == field_idx)?;
        Some((field.name.clone(), field.ty.clone()))
    }
}

/// Parse `((*_N).K: Ty)` / `(*_N).K` / `copy ((*_N).K: Ty)` into `(N, K)`.
pub fn parse_deref_field(raw: &str) -> Option<(u32, usize)> {
    let mut s = raw
        .trim()
        .strip_prefix("copy ")
        .or_else(|| raw.trim().strip_prefix("move "))
        .unwrap_or(raw.trim());
    while let Some(inner) = s.strip_prefix('(').and_then(|x| x.strip_suffix(')')) {
        s = inner.trim();
    }
    // Strip optional trailing `: Type` inside parens.
    let s = s.split(':').next().unwrap_or(s).trim();
    let star_pos = s.find("(*_")?;
    let after_star = &s[star_pos + 3..];
    let num_s: String = after_star.chars().take_while(|c| c.is_ascii_digit()).collect();
    let local_id = num_s.parse::<u32>().ok()?;
    let rest = &after_star[num_s.len()..];
    let dot_pos = rest.find(").")?;
    let idx_part = &rest[dot_pos + 2..];
    let idx_s: String = idx_part.chars().take_while(|c| c.is_ascii_digit()).collect();
    let field_idx = idx_s.parse::<usize>().ok()?;
    Some((local_id, field_idx))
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

    // Coroutine fields carry captured `Arc<Shared>` inside `variant#3` projections.
    for (local_id, ty) in &mir_fn.locals {
        let compact = ty.replace(' ', "");
        if compact == "Arc<Shared>"
            || compact == "std::sync::Arc<Shared>"
            || compact == "&Shared"
            || compact == "&mutShared"
        {
            al.shared_locals.insert(*local_id);
        }
    }

    for _ in 0..4 {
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
                } else if func.contains("Result::") && (func.contains("::unwrap") || func.contains("::expect"))
                    || func.contains("::unwrap")
                    || func.contains("::expect")
                {
                    if let Some(arg0) = args.first().and_then(|a| parse_local_id(a))
                        && let Some(info) = al.pending_guard_results.get(&arg0).cloned()
                        && al.guard_locals.insert(dest_id, info).is_none()
                    {
                        changed = true;
                    }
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
                    } else if let Some((res, field)) = aliases.resolve_guarded_field(rhs, meta) {
                        o3_data_guards.push(DataGuardFact {
                            field: format!("{res}.{field}"),
                            access_kind: AccessKind::Read,
                            required_lock: Some(res),
                            definitely_held_locks: held.clone(),
                            loc: loc.clone(),
                        });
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
                let ak = if func.contains("set") || func.contains("borrow_mut") || func.contains("get") {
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
    }

    // 4. `O1` hole purity checks against all `@hole_begin .. @hole_end` regions.
    for hole in &meta.holes {
        let mut chain = Vec::new();
        for mir_fn in mir_fns {
            if mir_fn.name.contains("CountingSemaphore") {
                continue;
            }
            for bb in mir_fn.blocks.values() {
                if bb.is_cleanup {
                    continue;
                }
                if let MirTerm::Call { func, loc, .. } = &bb.terminator
                    && loc_in_region(loc, &hole.file, hole.start_line, hole.end_line)
                    && is_sync_or_async_call(func)
                {
                    let short = func.split('<').next().unwrap_or(func).trim().to_string();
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

    let soundness_boundary = if meta.boundary_reasons.is_empty() {
        SoundnessBoundary::complete()
    } else {
        SoundnessBoundary::incomplete(meta.boundary_reasons.clone())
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
