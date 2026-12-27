use super::*;

pub(super) fn compute_must_hold_locks(
    mir_fn: &MirFn,
    aliases: &FunctionAliases,
) -> (BTreeMap<u32, BTreeSet<String>>, BTreeMap<u32, BTreeSet<String>>) {
    let mut preds: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (&bid, bb) in &mir_fn.blocks {
        if bb.is_cleanup {
            continue;
        }
        for succ in normal_succs(&bb.terminator) {
            if mir_fn.blocks.get(&succ).is_some_and(|b| !b.is_cleanup) {
                preds.entry(succ).or_default().push(bid);
            }
        }
    }

    let mut in_map: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    let mut out_map: BTreeMap<u32, BTreeSet<String>> = BTreeMap::new();
    let mut queue: VecDeque<u32> = mir_fn
        .blocks
        .iter()
        .filter(|(_, b)| !b.is_cleanup)
        .map(|(&id, _)| id)
        .collect();

    while let Some(bid) = queue.pop_front() {
        let new_in = if bid == 0 {
            BTreeSet::new()
        } else if let Some(ps) = preds.get(&bid) {
            let initialized: Vec<&BTreeSet<String>> =
                ps.iter().filter_map(|p| out_map.get(p)).collect();
            if initialized.is_empty() {
                BTreeSet::new()
            } else {
                let mut acc = initialized[0].clone();
                for s in &initialized[1..] {
                    acc = acc.intersection(s).cloned().collect();
                }
                acc
            }
        } else {
            BTreeSet::new()
        };

        let mut new_out = new_in.clone();
        if let Some(bb) = mir_fn.blocks.get(&bid) {
            match &bb.terminator {
                MirTerm::Call { dest, func, args, .. } => {
                    if let Some(d) = dest.as_deref().and_then(parse_local_id)
                        && let Some(g) = aliases.guard_locals.get(&d)
                        && !g.is_chan_rx
                    {
                        new_out.insert(g.resource.clone());
                    }
                    if func.contains("mem::drop")
                        && let Some(a0) = args.first().and_then(|a| parse_local_id(a))
                        && let Some(g) = aliases.guard_locals.get(&a0)
                        && !g.is_chan_rx
                    {
                        new_out.remove(&g.resource);
                    }
                }
                MirTerm::Drop { place, .. } => {
                    if let Some(id) = parse_local_id(place)
                        && let Some(g) = aliases.guard_locals.get(&id)
                        && !g.is_chan_rx
                    {
                        new_out.remove(&g.resource);
                    }
                }
                _ => {}
            }
        }

        let changed = in_map.get(&bid) != Some(&new_in) || out_map.get(&bid) != Some(&new_out);
        in_map.insert(bid, new_in);
        out_map.insert(bid, new_out);
        if changed && let Some(bb) = mir_fn.blocks.get(&bid) {
            for succ in normal_succs(&bb.terminator) {
                if mir_fn.blocks.get(&succ).is_some_and(|b| !b.is_cleanup)
                    && !queue.contains(&succ)
                {
                    queue.push_back(succ);
                }
            }
        }
    }
    (in_map, out_map)
}

pub(super) fn detect_toctou(
    mir_fn: &MirFn,
    aliases: &FunctionAliases,
    meta: &SourceMeta,
    in_held: &BTreeMap<u32, BTreeSet<String>>,
    out_held: &BTreeMap<u32, BTreeSet<String>>,
    out: &mut Vec<ToctouSplitFact>,
) {
    // Forward may-dataflow tracking two separate taint maps per lock `res`:
    // - `live_taint[bb][res]`: locals derived from reading `res` inside the CURRENT critical section
    // - `released_taint[bb][res]`: locals derived from reading `res` BEFORE a release of `res`
    type TaintMap = BTreeMap<String, BTreeSet<u32>>;
    let mut live_in: BTreeMap<u32, TaintMap> = BTreeMap::new();
    let mut live_out: BTreeMap<u32, TaintMap> = BTreeMap::new();
    let mut rel_in: BTreeMap<u32, TaintMap> = BTreeMap::new();
    let mut rel_out: BTreeMap<u32, TaintMap> = BTreeMap::new();

    let mut q: VecDeque<u32> = mir_fn
        .blocks
        .iter()
        .filter(|(_, b)| !b.is_cleanup)
        .map(|(&id, _)| id)
        .collect();

    while let Some(bid) = q.pop_front() {
        let Some(bb) = mir_fn.blocks.get(&bid) else {
            continue;
        };
        let held_before = in_held.get(&bid).cloned().unwrap_or_default();
        let held_after = out_held.get(&bid).cloned().unwrap_or_default();

        let mut cur_live = live_in.get(&bid).cloned().unwrap_or_default();
        let mut cur_rel = rel_in.get(&bid).cloned().unwrap_or_default();

        for stmt in &bb.stmts {
            if let MirStmt::Assign { lhs, rhs, .. } = stmt {
                let Some(dst) = parse_local_id(lhs) else {
                    continue;
                };
                if let Some((res, _)) = aliases.resolve_guarded_field(rhs, meta) {
                    if held_before.contains(&res) {
                        cur_live.entry(res).or_default().insert(dst);
                    }
                } else {
                    let refs = extract_all_locals(rhs);
                    let live_snap: Vec<(String, BTreeSet<u32>)> =
                        cur_live.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    for (res, locals) in live_snap {
                        if refs.iter().any(|r| locals.contains(r)) {
                            cur_live.entry(res).or_default().insert(dst);
                        }
                    }
                    let rel_snap: Vec<(String, BTreeSet<u32>)> =
                        cur_rel.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
                    for (res, locals) in rel_snap {
                        if refs.iter().any(|r| locals.contains(r)) {
                            cur_rel.entry(res).or_default().insert(dst);
                        }
                    }
                }
            }
        }

        // On lock release, move `live` taint into `released` taint and clear `live`.
        for res in held_before.difference(&held_after) {
            if let Some(live_set) = cur_live.remove(res) {
                cur_rel.entry(res.clone()).or_default().extend(live_set);
            }
        }

        let changed = live_out.get(&bid) != Some(&cur_live) || rel_out.get(&bid) != Some(&cur_rel);
        live_out.insert(bid, cur_live.clone());
        rel_out.insert(bid, cur_rel.clone());

        if changed {
            for succ in normal_succs(&bb.terminator) {
                if !mir_fn.blocks.get(&succ).is_some_and(|b| !b.is_cleanup) {
                    continue;
                }
                let mut succ_changed = false;
                let sl = live_in.entry(succ).or_default();
                for (res, set) in &cur_live {
                    let e = sl.entry(res.clone()).or_default();
                    let before = e.len();
                    e.extend(set.iter().copied());
                    if e.len() > before {
                        succ_changed = true;
                    }
                }
                let sr = rel_in.entry(succ).or_default();
                for (res, set) in &cur_rel {
                    let e = sr.entry(res.clone()).or_default();
                    let before = e.len();
                    e.extend(set.iter().copied());
                    if e.len() > before {
                        succ_changed = true;
                    }
                }
                if succ_changed && !q.contains(&succ) {
                    q.push_back(succ);
                }
            }
        }
    }

    // Check every block strictly against `rel_in[bid]` so locals created inside a second
    // critical section stay in `live_taint` and never trigger false positives.
    let mut reported: BTreeSet<(String, String)> = BTreeSet::new();
    let mut bids: Vec<u32> = mir_fn
        .blocks
        .iter()
        .filter(|(_, b)| !b.is_cleanup)
        .map(|(&id, _)| id)
        .collect();
    bids.sort();

    for bid in bids {
        let bb = &mir_fn.blocks[&bid];
        let held = in_held.get(&bid).cloned().unwrap_or_default();
        let Some(rel_here) = rel_in.get(&bid) else {
            continue;
        };
        for (res, carried) in rel_here {
            if carried.is_empty() {
                continue;
            }
            if held.contains(res) {
                let mut check_expr = |raw: &str, loc: &Location, out: &mut Vec<ToctouSplitFact>| {
                    for l in extract_all_locals(raw) {
                        if carried.contains(&l) {
                            let name = mir_fn
                                .debug_names
                                .get(&l)
                                .cloned()
                                .unwrap_or_else(|| format!("_{l}"));
                            if reported.insert((res.clone(), name.clone())) {
                                out.push(ToctouSplitFact {
                                    fn_name: mir_fn.name.clone(),
                                    resource: res.clone(),
                                    carried_var: name,
                                    loc: loc.clone(),
                                });
                            }
                        }
                    }
                };
                if let MirTerm::SwitchInt { discr, loc, .. } = &bb.terminator {
                    check_expr(discr, loc, out);
                }
                for stmt in &bb.stmts {
                    if let MirStmt::Assign { lhs, rhs, loc } = stmt
                        && let Some((wres, _)) = aliases.resolve_guarded_field(lhs, meta)
                        && wres == *res
                    {
                        check_expr(rhs, loc, out);
                    }
                }
            } else if let MirTerm::SwitchInt { discr, loc, .. } = &bb.terminator {
                let hits: Vec<u32> = extract_all_locals(discr)
                    .into_iter()
                    .filter(|l| carried.contains(l))
                    .collect();
                if !hits.is_empty() && can_reach_reacquire(mir_fn, aliases, bid, res) {
                    for l in hits {
                        let name = mir_fn
                            .debug_names
                            .get(&l)
                            .cloned()
                            .unwrap_or_else(|| format!("_{l}"));
                        if reported.insert((res.clone(), name.clone())) {
                            out.push(ToctouSplitFact {
                                fn_name: mir_fn.name.clone(),
                                resource: res.clone(),
                                carried_var: name,
                                loc: loc.clone(),
                            });
                        }
                    }
                }
            }
        }
    }
}

fn can_reach_reacquire(
    mir_fn: &MirFn,
    aliases: &FunctionAliases,
    start_bid: u32,
    resource: &str,
) -> bool {
    let mut visited = BTreeSet::new();
    let mut q = VecDeque::new();
    if let Some(bb) = mir_fn.blocks.get(&start_bid) {
        for s in normal_succs(&bb.terminator) {
            if visited.insert(s) {
                q.push_back(s);
            }
        }
    }
    while let Some(bid) = q.pop_front() {
        let Some(bb) = mir_fn.blocks.get(&bid) else {
            continue;
        };
        if bb.is_cleanup {
            continue;
        }
        if let MirTerm::Call { dest: Some(d), .. } = &bb.terminator
            && let Some(id) = parse_local_id(d)
            && aliases
                .guard_locals
                .get(&id)
                .is_some_and(|g| !g.is_chan_rx && g.resource == resource)
        {
            return true;
        }
        for s in normal_succs(&bb.terminator) {
            if visited.insert(s) {
                q.push_back(s);
            }
        }
    }
    false
}

pub fn normal_succs(term: &MirTerm) -> Vec<u32> {
    match term {
        MirTerm::Call { target: Some(t), .. } | MirTerm::Drop { target: Some(t), .. } => vec![*t],
        MirTerm::Assert { target, .. } | MirTerm::Goto { target } => vec![*target],
        MirTerm::SwitchInt {
            targets, otherwise, ..
        } => {
            let mut v: Vec<u32> = targets.iter().map(|(_, b)| *b).collect();
            if !v.contains(otherwise) {
                v.push(*otherwise);
            }
            v
        }
        _ => Vec::new(),
    }
}

pub fn is_lock_acquire(func: &str) -> bool {
    (func.contains("Mutex") && func.contains("::lock"))
        || (func.contains("RwLock") && (func.contains("::read") || func.contains("::write")))
}

pub fn lock_mode_from_func(func: &str) -> LockMode {
    if func.contains("RwLock") && func.contains("::read") {
        LockMode::RwRead
    } else if func.contains("RwLock") && func.contains("::write") {
        LockMode::RwWrite
    } else {
        LockMode::Mutex
    }
}

pub fn is_constructor_fn(name: &str) -> bool {
    name.ends_with("::new") || name.ends_with("::default") || name.ends_with("::init")
}

pub(super) fn is_sync_or_async_call(func: &str) -> bool {
    is_lock_acquire(func)
        || func.contains("Condvar::wait")
        || func.contains("Condvar::notify")
        || func.contains("CountingSemaphore::acquire")
        || func.contains("CountingSemaphore::release")
        || func.contains("SyncSender")
        || func.contains("Receiver")
        || func.contains("thread::scope")
        || func.contains("Scope::")
        || func.contains("Future>::poll")
        || func.contains("IntoFuture>::into_future")
}

pub(super) fn loc_in_region(loc: &Location, file: &str, start: u32, end: u32) -> bool {
    match loc {
        Location::RustSpan { file: f, line, .. } => f == file && *line >= start && *line <= end,
        _ => false,
    }
}

pub(super) fn parse_ref_or_copy_local(rhs: &str) -> Option<u32> {
    let t = rhs
        .trim()
        .strip_prefix("&mut ")
        .or_else(|| rhs.trim().strip_prefix('&'))
        .or_else(|| rhs.trim().strip_prefix("copy "))
        .or_else(|| rhs.trim().strip_prefix("move "))
        .unwrap_or(rhs.trim());
    parse_local_id(t)
}

pub(super) fn parse_guard_from_rhs_local(ty: &str) -> Option<GuardInfo> {
    if !(ty.contains("MutexGuard") || ty.contains("RwLock")) {
        return None;
    }
    let inner = extract_inner_struct(ty);
    Some(GuardInfo {
        resource: inner.clone().unwrap_or_else(|| "guard".into()),
        mode: if ty.contains("ReadGuard") {
            LockMode::RwRead
        } else if ty.contains("WriteGuard") {
            LockMode::RwWrite
        } else {
            LockMode::Mutex
        },
        inner_struct: inner,
        is_chan_rx: ty.contains("Receiver<"),
    })
}

pub(super) fn extract_variant_field_local(s: &str) -> Option<String> {
    s.contains("as variant#").then(|| s.to_string())
}

pub fn extract_inner_struct(ty: &str) -> Option<String> {
    // Handles `Mutex<Guarded_acct_a>`, `MutexGuard<'_, Guarded_acct_a>`, `RwLock<Guarded_cache>`.
    let open = ty.find('<')?;
    let close = ty.rfind('>')?;
    let inner = ty[open + 1..close].trim();
    let last = inner.split(',').next_back()?.trim();
    let clean = last.rsplit("::").next().unwrap_or(last).trim().to_string();
    (!clean.is_empty()).then_some(clean)
}

pub fn extract_all_locals(s: &str) -> Vec<u32> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'_'
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
        {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start
                && let Ok(id) = s[start..j].parse::<u32>()
            {
                out.push(id);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    out
}
