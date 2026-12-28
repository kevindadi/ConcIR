//! Extract `impl_net: PnModule` (`unipn-ir/1`) from compiled Rust MIR whose observable
//! `ActionLabel::Sync` and `ActionLabel::FnComplete` alphabet matches `lower_design_to_pn`
//! for unified `check_pn_refinement` verification.

use std::collections::{BTreeMap, BTreeSet};

use concir_core::expr::{BinaryOp, CoreExpr, Literal, UnaryOp};
use concir_core::interfaces::ActionLabel;
use concir_core::loc::Location;
use concir_core::ty::Type;
use concir_dialects::conc::LockMode;
use concir_dialects::cs::CsModule;
use concir_pn::{ArcDir, PlaceRole, PnModule, PnUpdate, Profile, RwFootprint};

use crate::analyze_facts::{
    is_constructor_fn, resolve_function_aliases, FunctionAliases,
};
use crate::build_cs::{parse_mir_rvalue, parse_mir_rvalue_with_fields};
use crate::mir_parser::{parse_local_id, MirFn, MirStmt, MirTerm};
use crate::source_meta::SourceMeta;

const RW_EXCLUSIVE_WEIGHT: usize = 64;

struct PendingNotify {
    tid: usize,
    condvar: String,
    all: bool,
    from_pid: usize,
    to_pid: usize,
    loc: Location,
}

struct PnBuilder<'a> {
    net: PnModule,
    mir_fns: &'a [MirFn],
    meta: &'a SourceMeta,
    lock_places: BTreeMap<String, (usize, usize)>,
    sem_places: BTreeMap<String, usize>,
    chan_places: BTreeMap<String, usize>,
    modeled_vars: BTreeSet<String>,
    condvar_waits: BTreeMap<String, Vec<(usize, usize)>>,
    pending_notifies: Vec<PendingNotify>,
    task_ends: BTreeMap<String, (usize, usize)>,
    task_bounds: BTreeMap<String, usize>,
    step_seq: usize,
}

fn named_loc(label: String) -> Location {
    Location::Named {
        label,
        child: Box::new(Location::Unknown),
    }
}

pub fn extract_pn_from_mir(
    crate_name: &str,
    mir_fns: &[MirFn],
    meta: &SourceMeta,
    cs: &CsModule,
) -> PnModule {
    let mut builder = PnBuilder {
        net: PnModule::new(
            crate_name.to_string(),
            [Profile::Pt, Profile::Color, Profile::Data],
        ),
        mir_fns,
        meta,
        lock_places: BTreeMap::new(),
        sem_places: BTreeMap::new(),
        chan_places: BTreeMap::new(),
        modeled_vars: BTreeSet::new(),
        condvar_waits: BTreeMap::new(),
        pending_notifies: Vec::new(),
        task_ends: BTreeMap::new(),
        task_bounds: BTreeMap::new(),
        step_seq: 0,
    };

    builder.net.envelope.soundness_boundary = cs.facts.soundness_boundary.clone();
    builder.register_resources(cs);
    let scope_map = builder.discover_scopes();
    let scope_closures = builder.collect_scope_closure_names();

    // Determine task functions (anchored `@fn_begin`, `async fn` coroutine bodies,
    // inline sync-bearing spawn closures, or non-helper `pub fn`).
    let coroutine_parents: BTreeSet<String> = mir_fns
        .iter()
        .filter_map(|f| {
            let parent = f.name.strip_suffix("::{closure#0}")?;
            (!f.suspend_variants.is_empty() || !f.coroutine_fields.is_empty())
                .then(|| parent.to_string())
        })
        .collect();
    let task_fns: Vec<&MirFn> = mir_fns
        .iter()
        .filter(|f| {
            if f.name.contains("CountingSemaphore")
                || is_constructor_fn(&f.name)
                || f.name == "run_entry"
            {
                return false;
            }
            if coroutine_parents.contains(&f.name) {
                return false;
            }
            if f.name.contains("::{closure#") {
                if let Some(parent) = f.name.strip_suffix("::{closure#0}")
                    && coroutine_parents.contains(parent)
                {
                    return true;
                }
                if scope_closures.contains(&f.name) {
                    return false;
                }
                return is_inline_sync_closure(f, mir_fns, meta);
            }
            true
        })
        .collect();

    // Pre-allocate start/end places for all tasks.
    for f in &task_fns {
        let logical = builder.logical_name(&f.name);
        let bound = scope_map
            .values()
            .flat_map(|v| v.iter())
            .filter(|(t, _)| t == &logical)
            .map(|(_, b)| *b)
            .sum::<usize>();
        let bound = if bound == 0 { 1 } else { bound };
        builder.task_bounds.insert(logical.clone(), bound);
        let start_pid = builder.net.add_place(
            format!("{logical}::start"),
            PlaceRole::Control,
            Some(logical.clone()),
            0,
            None,
            named_loc(f.name.clone()),
        );
        let end_pid = builder.net.add_place(
            format!("{logical}::end"),
            PlaceRole::ControlEnd,
            Some(logical.clone()),
            0,
            None,
            named_loc(f.name.clone()),
        );
        builder.task_ends.insert(logical, (start_pid, end_pid));
    }

    let has_entry = !scope_map.is_empty();
    for f in &task_fns {
        let logical = builder.logical_name(&f.name);
        let (start_pid, end_pid) = builder.task_ends[&logical];
        let is_promoted_inline_closure = f.name.contains("::{closure#")
            && !coroutine_parents.iter().any(|p| f.name == format!("{p}::{{closure#0}}"));
        if (has_entry && (scope_map.contains_key(&f.name) || is_promoted_inline_closure))
            || !has_entry
        {
            builder.net.places[start_pid].init_tokens = if has_entry {
                1
            } else {
                builder.task_bounds.get(&logical).copied().unwrap_or(1)
            };
        }
        builder.lower_task_fn(f, &logical, start_pid, end_pid, &scope_map);
    }

    builder.wire_notifies();
    builder.net
}

impl PnBuilder<'_> {
    fn logical_name(&self, rust_name: &str) -> String {
        let base = if let Some(parent) = rust_name.strip_suffix("::{closure#0}")
            && self
                .mir_fns
                .iter()
                .any(|f| f.name == rust_name && (!f.suspend_variants.is_empty() || !f.coroutine_fields.is_empty()))
        {
            parent
        } else {
            rust_name
        };
        if let Some(n) = self.meta.rust_to_logical_fn.get(base) {
            return n.clone();
        }
        base.strip_prefix("task_").unwrap_or(base).to_string()
    }

    fn next_id(&mut self) -> usize {
        let id = self.step_seq;
        self.step_seq += 1;
        id
    }

    fn new_ctrl(&mut self, scope: &str, tag: &str, loc: Location) -> usize {
        let id = self.next_id();
        self.net.add_place(
            format!("{scope}::{tag}_{id}"),
            PlaceRole::Control,
            Some(scope.to_string()),
            0,
            None,
            loc,
        )
    }

    fn new_tr(
        &mut self,
        scope: &str,
        tag: &str,
        label: ActionLabel,
        guard: Option<CoreExpr>,
        updates: Vec<PnUpdate>,
        loc: Location,
    ) -> usize {
        let id = self.next_id();
        let mut reads = Vec::new();
        let mut writes = Vec::new();
        if let Some(g) = &guard {
            for r in g.referenced_roots() {
                if !reads.contains(&r) {
                    reads.push(r);
                }
            }
        }
        for u in &updates {
            for r in u.expr.referenced_roots() {
                if !reads.contains(&r) {
                    reads.push(r);
                }
            }
            if !writes.contains(&u.target) {
                writes.push(u.target.clone());
            }
        }
        self.net.add_transition(
            format!("{scope}::{tag}_{id}"),
            label,
            guard,
            updates,
            RwFootprint { reads, writes },
            loc,
        )
    }

    fn register_resources(&mut self, cs: &CsModule) {
        // Parse semaphore permits and channel capacities (`None` = unbounded) from constructors.
        let mut sem_permits: BTreeMap<String, usize> = BTreeMap::new();
        let mut chan_caps: BTreeMap<String, Option<usize>> = BTreeMap::new();
        for f in self.mir_fns.iter().filter(|f| is_constructor_fn(&f.name)) {
            let mut local_num: BTreeMap<u32, usize> = BTreeMap::new();
            let mut sem_val: BTreeMap<u32, usize> = BTreeMap::new();
            let mut chan_val: BTreeMap<u32, Option<usize>> = BTreeMap::new();
            for bb in f.blocks.values() {
                for st in &bb.stmts {
                    if let MirStmt::Assign { lhs, rhs, .. } = st
                        && let Some(dst) = parse_local_id(lhs)
                    {
                        if let Some(c) = rhs.trim().strip_prefix("const ")
                            && let Ok(n) = c.split('_').next().unwrap_or(c).parse::<usize>()
                        {
                            local_num.insert(dst, n);
                        }
                        if let Some(src) = parse_local_id(rhs)
                            .or_else(|| extract_tuple_proj0_local(rhs))
                        {
                            if let Some(&p) = sem_val.get(&src) {
                                sem_val.insert(dst, p);
                            }
                            if let Some(&c) = chan_val.get(&src) {
                                chan_val.insert(dst, c);
                            }
                        }
                    }
                    if let MirStmt::Assign { lhs, rhs, .. } = st
                        && parse_local_id(lhs) == Some(0)
                        && rhs.contains("Shared {")
                        && let Some(brace) = rhs.find('{')
                        && let Some(end) = rhs.rfind('}')
                    {
                        for part in rhs[brace + 1..end].split(',') {
                            if let Some((k, v)) = part.split_once(':')
                                && let Some(id) = parse_local_id(v)
                            {
                                let fname = k.trim();
                                if let Some(&p) = sem_val.get(&id) {
                                    sem_permits.insert(fname.to_string(), p);
                                }
                                if let Some(&c) = chan_val.get(&id) {
                                    let ch = fname.strip_suffix("_tx").unwrap_or(fname);
                                    chan_caps.insert(ch.to_string(), c);
                                }
                            }
                        }
                    }
                }
                if let MirTerm::Call {
                    dest: Some(d),
                    func,
                    args,
                    ..
                } = &bb.terminator
                    && let Some(dst) = parse_local_id(d)
                {
                    if func.contains("CountingSemaphore")
                        && func.contains("::new")
                        && let Some(a0) = args.first()
                    {
                        let n = parse_const_usize(a0)
                            .or_else(|| parse_local_id(a0).and_then(|id| local_num.get(&id).copied()))
                            .unwrap_or(1);
                        sem_val.insert(dst, n);
                    } else if func.contains("sync_channel")
                        && let Some(a0) = args.first()
                    {
                        let c = parse_const_usize(a0)
                            .or_else(|| parse_local_id(a0).and_then(|id| local_num.get(&id).copied()))
                            .unwrap_or(1);
                        chan_val.insert(dst, Some(c));
                    } else if func.contains("mpsc::channel") {
                        chan_val.insert(dst, None);
                    }
                }
            }
        }

        // Register resources from `struct Shared` when present.
        if let Some(shared_fields) = self.meta.structs.get("Shared") {
            let mut seen_chans = BTreeSet::new();
            for sf in shared_fields {
                let compact = sf.ty.replace(' ', "");
                if compact.contains("Mutex<") && !compact.contains("Receiver<") {
                    let pid = self.net.add_place(
                        sf.name.clone(),
                        PlaceRole::Mutex,
                        None,
                        1,
                        Some(1),
                        Location::Unknown,
                    );
                    self.lock_places.insert(sf.name.clone(), (pid, 1));
                } else if compact.contains("RwLock<") {
                    let pid = self.net.add_place(
                        sf.name.clone(),
                        PlaceRole::RwLock,
                        None,
                        RW_EXCLUSIVE_WEIGHT,
                        Some(RW_EXCLUSIVE_WEIGHT),
                        Location::Unknown,
                    );
                    self.lock_places
                        .insert(sf.name.clone(), (pid, RW_EXCLUSIVE_WEIGHT));
                } else if compact.contains("CountingSemaphore") {
                    let permits = sem_permits.get(&sf.name).copied().unwrap_or(1);
                    let pid = self.net.add_place(
                        sf.name.clone(),
                        PlaceRole::Semaphore,
                        None,
                        permits,
                        Some(permits),
                        Location::Unknown,
                    );
                    self.sem_places.insert(sf.name.clone(), pid);
                } else if compact.contains("SyncSender<") || compact.contains("Sender<") {
                    let ch = sf.name.strip_suffix("_tx").unwrap_or(&sf.name).to_string();
                    if seen_chans.insert(ch.clone()) {
                        let raw_cap = match chan_caps.get(&ch) {
                            Some(&c) => c,
                            None if compact.contains("SyncSender<") => Some(1),
                            None => None,
                        };
                        let cap = if raw_cap == Some(0) {
                            self.net.envelope.soundness_boundary.push_reason(
                                "zero_capacity_channel",
                                format!("channel '{ch}' uses sync_channel(0) rendezvous semantics (disallowed under C102)"),
                                Location::Unknown,
                            );
                            self.net.envelope.degradations.push(
                                "concir-mir",
                                concir_core::verdict::ApproximationKind::Incomplete,
                                format!("channel '{ch}' has zero capacity; rendezvous semantics are not modeled"),
                                Location::Unknown,
                            );
                            Some(1)
                        } else {
                            raw_cap
                        };
                        let pid = self.net.add_place(
                            ch.clone(),
                            PlaceRole::Channel,
                            None,
                            0,
                            cap,
                            Location::Unknown,
                        );
                        self.chan_places.insert(ch, pid);
                    }
                } else if compact.contains("Condvar") {
                    self.condvar_waits.entry(sf.name.clone()).or_default();
                }
            }
        } else {
            // Standalone Track A crate: infer lock places from function parameters.
            for f in self.mir_fns {
                let al = resolve_function_aliases(f, self.meta);
                for (rname, rty) in al.standalone_locks.values() {
                    if !self.lock_places.contains_key(rname) {
                        let is_rw = rty.contains("RwLock<");
                        let w = if is_rw { RW_EXCLUSIVE_WEIGHT } else { 1 };
                        let pid = self.net.add_place(
                            rname.clone(),
                            if is_rw { PlaceRole::RwLock } else { PlaceRole::Mutex },
                            None,
                            w,
                            Some(w),
                            Location::Unknown,
                        );
                        self.lock_places.insert(rname.clone(), (pid, w));
                    }
                }
            }
        }

        // Seed modeled variables from `InitState` constructors.
        for init in &cs.initializations {
            for (k, val_expr) in &init.values {
                let ty = match val_expr {
                    CoreExpr::Lit(Literal::Bool(_)) => Type::Bool,
                    _ => Type::BoundedInt {
                        lo: i64::MIN,
                        hi: i64::MAX,
                    },
                };
                self.net
                    .add_var(k.clone(), ty, val_expr.clone(), init.loc.clone());
                self.modeled_vars.insert(k.clone());
            }
        }
    }

    fn collect_scope_closure_names(&self) -> BTreeSet<String> {
        let mut names = BTreeSet::new();
        for f in self.mir_fns {
            if f.name.contains("::{closure#") || f.name.contains("CountingSemaphore") {
                continue;
            }
            for bb in f.blocks.values() {
                if let MirTerm::Call { func, args, .. } = &bb.terminator
                    && func.contains("scope::<")
                {
                    let outer_name = resolve_closure_fn_from_arg(f, args.first(), self.mir_fns)
                        .unwrap_or_else(|| format!("{}::{{closure#0}}", f.name));
                    names.insert(outer_name.clone());
                    for inner in self
                        .mir_fns
                        .iter()
                        .filter(|c| c.name.starts_with(&format!("{outer_name}::{{closure#")))
                    {
                        names.insert(inner.name.clone());
                    }
                }
            }
        }
        names
    }

    fn discover_scopes(&self) -> BTreeMap<String, Vec<(String, usize)>> {
        let mut map: BTreeMap<String, Vec<(String, usize)>> = BTreeMap::new();
        for f in self.mir_fns {
            if f.name.contains("::{closure#") || f.name.contains("CountingSemaphore") {
                continue;
            }
            let scope_call_arg = f.blocks.values().find_map(|bb| match &bb.terminator {
                MirTerm::Call { func, args, .. } if func.contains("scope::<") => {
                    Some(args.first().cloned())
                }
                _ => None,
            });
            let Some(outer_arg) = scope_call_arg else {
                continue;
            };
            let prefix = resolve_closure_fn_from_arg(f, outer_arg.as_ref(), self.mir_fns)
                .unwrap_or_else(|| format!("{}::{{closure#0}}", f.name));
            let mut spawned: Vec<(String, usize)> = Vec::new();
            let mut spawn_entries: Vec<(Option<String>, usize)> = Vec::new();
            if let Some(outer) = self.mir_fns.iter().find(|c| c.name == prefix) {
                let mut cur_bb = 0u32;
                let mut seen = BTreeSet::new();
                let mut cur_bound = 1usize;
                while seen.insert(cur_bb) {
                    let Some(bb) = outer.blocks.get(&cur_bb) else {
                        break;
                    };
                    for st in &bb.stmts {
                        if let MirStmt::Assign { rhs, .. } = st
                            && rhs.contains("Range::<")
                            && let Some(start) = extract_named_const(rhs, "start:")
                            && let Some(end) = extract_named_const(rhs, "end:")
                            && end > start
                        {
                            cur_bound = (end - start) as usize;
                        }
                    }
                    match &bb.terminator {
                        MirTerm::Goto { target } => cur_bb = *target,
                        MirTerm::Call {
                            func,
                            args,
                            target: Some(t),
                            ..
                        } => {
                            if func.contains("Scope::") && func.contains("spawn") {
                                let cname =
                                    resolve_closure_fn_from_arg(outer, args.get(1), self.mir_fns);
                                spawn_entries.push((cname, cur_bound));
                            }
                            cur_bb = *t;
                        }
                        MirTerm::SwitchInt {
                            targets, otherwise, ..
                        } => {
                            let some_bb = targets
                                .iter()
                                .find(|(v, _)| *v == 1)
                                .map(|(_, b)| *b)
                                .unwrap_or(*otherwise);
                            let none_bb = targets
                                .iter()
                                .find(|(v, _)| *v == 0)
                                .map(|(_, b)| *b);
                            if let Some((spawns, cname)) =
                                outer_arm_spawn_info(outer, some_bb, self.mir_fns)
                                && spawns
                            {
                                spawn_entries.push((cname, cur_bound));
                            }
                            if let Some(nb) = none_bb {
                                cur_bound = 1;
                                cur_bb = nb;
                            } else {
                                break;
                            }
                        }
                        MirTerm::Drop {
                            target: Some(t), ..
                        } => cur_bb = *t,
                        MirTerm::Assert { target, .. } => cur_bb = *target,
                        _ => break,
                    }
                }
            }
            // Match each discovered spawn closure (or fall back to index order).
            let inner_closures: Vec<&MirFn> = self
                .mir_fns
                .iter()
                .filter(|c| c.name.starts_with(&format!("{prefix}::{{closure#")))
                .collect();
            let mut matched_any = false;
            for (opt_name, bound) in &spawn_entries {
                if let Some(cname) = opt_name
                    && let Some(inner) = inner_closures.iter().find(|c| &c.name == cname)
                {
                    matched_any = true;
                    add_spawned_targets(self, inner, *bound, &mut spawned);
                }
            }
            if !matched_any {
                for inner in &inner_closures {
                    let idx_suffix = inner.name.rsplit("::").next().unwrap_or("");
                    let target_idx: usize = idx_suffix
                        .strip_prefix("{closure#")
                        .and_then(|s| s.strip_suffix('}'))
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    let bound = spawn_entries
                        .get(target_idx)
                        .map(|(_, b)| *b)
                        .unwrap_or(1);
                    add_spawned_targets(self, inner, bound, &mut spawned);
                }
            }
            if !spawned.is_empty() {
                map.insert(f.name.clone(), spawned);
            }
        }
        map
    }

}

fn add_spawned_targets(
    builder: &PnBuilder<'_>,
    inner: &MirFn,
    bound: usize,
    spawned: &mut Vec<(String, usize)>,
) {
    for bb in inner.blocks.values() {
        if let MirTerm::Call { func, .. } = &bb.terminator
            && !func.contains("Arc")
            && !func.contains("drop")
        {
            let logical = builder.logical_name(func);
            if let Some((_, existing)) = spawned.iter_mut().find(|(n, _)| n == &logical) {
                *existing += bound;
            } else {
                spawned.push((logical, bound));
            }
            break;
        }
    }
}

fn resolve_closure_fn_from_arg(
    caller: &MirFn,
    arg: Option<&String>,
    mir_fns: &[MirFn],
) -> Option<String> {
    let arg_id = parse_local_id(arg?)?;
    // First try explicit closure assignment `{closure@...}` in the caller.
    let prefix = format!("{}::{{closure#", caller.name);
    let mut assign_line: Option<u32> = None;
    for bb in caller.blocks.values() {
        for st in &bb.stmts {
            if let MirStmt::Assign { lhs, rhs, loc } = st
                && parse_local_id(lhs) == Some(arg_id)
                && rhs.contains("{closure@")
                && let Location::RustSpan { line, .. } = loc
            {
                assign_line = Some(*line);
            }
        }
    }
    if let Some(target_line) = assign_line {
        for f in mir_fns {
            if f.name.starts_with(&prefix)
                && f.blocks.values().any(|bb| {
                    bb.stmts.iter().any(|st| {
                        let l = match st {
                            MirStmt::Assign { loc, .. } | MirStmt::Other { loc, .. } => loc,
                        };
                        matches!(l, Location::RustSpan { line, .. } if *line >= target_line && *line <= target_line + 1)
                    })
                })
            {
                return Some(f.name.clone());
            }
        }
    }
    // Check if the local's type string directly mentions a closure index.
    if let Some(ty) = caller.locals.get(&arg_id)
        && let Some(pos) = ty.find("{closure#")
    {
        let rest = &ty[pos..];
        if let Some(end) = rest.find('}') {
            let candidate = format!("{}::{}", caller.name, &rest[..=end]);
            if mir_fns.iter().any(|f| f.name == candidate) {
                return Some(candidate);
            }
        }
    }
    // Single-closure fallback.
    let cands: Vec<&MirFn> = mir_fns
        .iter()
        .filter(|f| f.name.starts_with(&prefix) && f.name[prefix.len()..].find("::").is_none())
        .collect();
    if cands.len() == 1 {
        return Some(cands[0].name.clone());
    }
    None
}

fn is_inline_sync_closure(f: &MirFn, _mir_fns: &[MirFn], meta: &SourceMeta) -> bool {
    let aliases = resolve_function_aliases(f, meta);
    f.blocks.values().any(|bb| {
        !bb.is_cleanup
            && matches!(&bb.terminator, MirTerm::Call { dest, func, .. }
                if crate::analyze_facts::is_lock_acquire(func)
                    || func.contains("Condvar::wait")
                    || func.contains("Condvar::notify")
                    || func.contains("CountingSemaphore")
                    || func.contains("SyncSender")
                    || func.contains("Sender::send")
                    || func.contains("Receiver")
                    || dest.as_deref().and_then(parse_local_id).is_some_and(|d| aliases.guard_locals.contains_key(&d)))
    })
}

fn extract_tuple_proj0_local(rhs: &str) -> Option<u32> {
    let t = rhs
        .trim()
        .strip_prefix("copy ")
        .or_else(|| rhs.trim().strip_prefix("move "))
        .unwrap_or(rhs.trim());
    let inner = t
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(t);
    let (lhs, _) = inner.split_once(".0")?;
    parse_local_id(lhs)
}

mod task;
use task::{extract_named_const, outer_arm_spawn_info, parse_const_usize};
