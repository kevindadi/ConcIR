//! Invoke `rustc --emit=mir -Z mir-include-spans` and parse the textual MIR into structured
//! [`MirFn`], [`MirBlock`], [`MirStmt`], and [`MirTerm`] records (Windows-path safe).

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use concir_core::loc::Location;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirFn {
    pub name: String,
    pub params: Vec<(u32, String)>,
    pub locals: BTreeMap<u32, String>,
    pub debug_names: BTreeMap<u32, String>,
    pub coroutine_fields: BTreeMap<String, String>,
    pub suspend_variants: Vec<(String, Vec<String>)>,
    pub blocks: BTreeMap<u32, MirBlock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MirBlock {
    pub id: u32,
    pub is_cleanup: bool,
    pub stmts: Vec<MirStmt>,
    pub terminator: MirTerm,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirStmt {
    Assign {
        lhs: String,
        rhs: String,
        loc: Location,
    },
    Other {
        raw: String,
        loc: Location,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MirTerm {
    Call {
        dest: Option<String>,
        func: String,
        args: Vec<String>,
        target: Option<u32>,
        unwind: Option<u32>,
        loc: Location,
    },
    Drop {
        place: String,
        target: Option<u32>,
        unwind: Option<u32>,
        loc: Location,
    },
    SwitchInt {
        discr: String,
        targets: Vec<(u128, u32)>,
        otherwise: u32,
        loc: Location,
    },
    Assert {
        cond: String,
        expected: bool,
        msg: String,
        target: u32,
        unwind: Option<u32>,
        loc: Location,
    },
    Goto {
        target: u32,
    },
    Return {
        loc: Location,
    },
    Resume,
    Unreachable,
}

/// Compile `entry_rs` in memory via `rustc --emit=mir` and parse every emitted MIR body.
pub fn run_rustc_emit_mir(entry_rs: &Path, crate_dir: &Path) -> Result<Vec<MirFn>, String> {
    let out = Command::new("rustc")
        .current_dir(crate_dir)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "lib",
            "--emit=mir",
            "-Z",
            "mir-include-spans",
            "-A",
            "warnings",
            "-o",
            "-",
        ])
        .arg(entry_rs)
        .output()
        .map_err(|e| format!("failed spawning rustc: {e}"))?;

    let output = if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("unknown unstable option") || stderr.contains("`-Z`") {
            Command::new("rustc")
                .current_dir(crate_dir)
                .args([
                    "--edition",
                    "2024",
                    "--crate-type",
                    "lib",
                    "--emit=mir",
                    "-A",
                    "warnings",
                    "-o",
                    "-",
                ])
                .arg(entry_rs)
                .output()
                .map_err(|e| format!("failed spawning rustc fallback: {e}"))?
        } else {
            return Err(format!("rustc --emit=mir failed:\n{stderr}"));
        }
    } else {
        out
    };

    if !output.status.success() {
        return Err(format!(
            "rustc --emit=mir failed:\n{}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    Ok(parse_mir_text(&text, crate_dir))
}

/// Parse full `rustc --emit=mir` stdout text into structured [`MirFn`] items.
pub fn parse_mir_text(text: &str, crate_dir: &Path) -> Vec<MirFn> {
    let mut fns = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    let mut skip_ctfe = false;

    while i < lines.len() {
        let trimmed = lines[i].trim();
        if trimmed.starts_with("// MIR FOR CTFE") {
            skip_ctfe = true;
            i += 1;
            continue;
        }
        if trimmed.starts_with("fn ")
            && trimmed.ends_with('{')
            && let Some((mir_fn, next_i)) = parse_fn(&lines, i, crate_dir)
        {
            if !skip_ctfe {
                fns.push(mir_fn);
            }
            skip_ctfe = false;
            i = next_i;
            continue;
        }
        if !trimmed.is_empty() && !trimmed.starts_with("//") {
            skip_ctfe = false;
        }
        i += 1;
    }
    fns
}

fn parse_fn(lines: &[&str], start: usize, crate_dir: &Path) -> Option<(MirFn, usize)> {
    let header = lines[start].trim();
    let rest = header.strip_prefix("fn ")?;
    let paren = rest.find('(')?;
    let name = rest[..paren].trim().to_string();
    let close_paren = find_matching_paren(rest, paren)?;
    let params_str = &rest[paren + 1..close_paren];
    let params = parse_params(params_str);

    let mut locals = BTreeMap::new();
    for (id, ty) in &params {
        locals.insert(*id, ty.clone());
    }
    let mut debug_names = BTreeMap::new();
    let mut coroutine_fields = BTreeMap::new();
    let mut suspend_variants = Vec::new();
    let mut blocks = BTreeMap::new();

    let mut i = start + 1;
    let mut in_coroutine = false;
    let mut in_variants = false;
    let mut cur_block: Option<(u32, bool, Vec<MirStmt>)> = None;

    while i < lines.len() {
        let raw = lines[i];
        let trimmed = raw.trim();

        // Top-level function closing brace sits at column 0.
        if raw == "}" {
            if let Some((bid, is_cleanup, stmts)) = cur_block.take() {
                blocks.insert(
                    bid,
                    MirBlock {
                        id: bid,
                        is_cleanup,
                        stmts,
                        terminator: MirTerm::Unreachable,
                    },
                );
            }
            return Some((
                MirFn {
                    name,
                    params,
                    locals,
                    debug_names,
                    coroutine_fields,
                    suspend_variants,
                    blocks,
                },
                i + 1,
            ));
        }

        let (code, loc) = split_span_comment(trimmed, crate_dir);
        if code.is_empty() {
            i += 1;
            continue;
        }

        // Coroutine layout header block
        if code == "coroutine layout {" {
            in_coroutine = true;
            i += 1;
            continue;
        }
        if in_coroutine {
            if code == "}" {
                if in_variants {
                    in_variants = false;
                } else {
                    in_coroutine = false;
                }
            } else if code.starts_with("variant_fields") {
                in_variants = true;
            } else if in_variants {
                if let Some((vname, fields)) = parse_suspend_variant(code) {
                    suspend_variants.push((vname, fields));
                }
            } else if let Some(after) = code.strip_prefix("field ")
                && let Some((fname, ty)) = after.trim_end_matches(';').split_once(':')
            {
                coroutine_fields.insert(fname.trim().to_string(), ty.trim().to_string());
            }
            i += 1;
            continue;
        }

        // Function header declarations (outside basic blocks)
        if cur_block.is_none() {
            if let Some(after) = code.strip_prefix("debug ")
                && let Some((dname, target)) = after.split_once("=>")
            {
                let tgt = target.trim().trim_end_matches(';');
                if let Some(id) = parse_local_id(tgt) {
                    debug_names.insert(id, dname.trim().to_string());
                }
                i += 1;
                continue;
            }
            if let Some(after) = code
                .strip_prefix("let mut _")
                .or_else(|| code.strip_prefix("let _"))
                && let Some((num_s, ty)) = after.split_once(':')
                && let Ok(id) = num_s.trim().parse::<u32>()
            {
                locals.insert(id, ty.trim().trim_end_matches(';').to_string());
                i += 1;
                continue;
            }
        }

        // Basic block header `bbN:` or `bbN (cleanup): {`
        if code.starts_with("bb") && code.ends_with('{') {
            let head = code.trim_end_matches('{').trim();
            if let Some(after_bb) = head.strip_prefix("bb") {
                let is_cleanup = after_bb.contains("(cleanup)");
                let num_str: String = after_bb
                    .chars()
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(bid) = num_str.parse::<u32>() {
                    cur_block = Some((bid, is_cleanup, Vec::new()));
                    i += 1;
                    continue;
                }
            }
        }

        if let Some((bid, is_cleanup, mut stmts)) = cur_block.take() {
            if code == "}" {
                blocks.insert(
                    bid,
                    MirBlock {
                        id: bid,
                        is_cleanup,
                        stmts,
                        terminator: MirTerm::Unreachable,
                    },
                );
            } else if let Some(term) = parse_terminator(code, loc.clone()) {
                blocks.insert(
                    bid,
                    MirBlock {
                        id: bid,
                        is_cleanup,
                        stmts,
                        terminator: term,
                    },
                );
            } else {
                let stmt = parse_stmt(code, loc);
                stmts.push(stmt);
                cur_block = Some((bid, is_cleanup, stmts));
            }
        }

        i += 1;
    }

    None
}

fn parse_params(s: &str) -> Vec<(u32, String)> {
    let mut out = Vec::new();
    for item in split_top_commas(s) {
        let item = item.trim();
        if let Some((lhs, rhs)) = split_single_colon(item)
            && let Some(id) = parse_local_id(lhs.trim())
        {
            out.push((id, rhs.trim().to_string()));
        }
    }
    out
}

fn parse_suspend_variant(code: &str) -> Option<(String, Vec<String>)> {
    if !code.starts_with("Suspend") {
        return None;
    }
    let (lhs, rhs) = code.split_once(':')?;
    let vname = lhs
        .split('(')
        .next()
        .unwrap_or(lhs)
        .trim()
        .to_string();
    let inner = rhs
        .trim()
        .trim_end_matches(',')
        .strip_prefix('[')?
        .strip_suffix(']')?;
    let fields = split_top_commas(inner)
        .into_iter()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Some((vname, fields))
}

fn parse_stmt(code: &str, loc: Location) -> MirStmt {
    let clean = code.trim_end_matches(';').trim();
    if let Some((lhs, rhs)) = split_top_assign(clean) {
        MirStmt::Assign {
            lhs: lhs.trim().to_string(),
            rhs: rhs.trim().to_string(),
            loc,
        }
    } else {
        MirStmt::Other {
            raw: clean.to_string(),
            loc,
        }
    }
}

fn parse_terminator(code: &str, loc: Location) -> Option<MirTerm> {
    let clean = code.trim_end_matches(';').trim();
    if clean == "return" {
        return Some(MirTerm::Return { loc });
    }
    if clean == "resume" {
        return Some(MirTerm::Resume);
    }
    if clean == "unreachable" {
        return Some(MirTerm::Unreachable);
    }
    if let Some(after) = clean.strip_prefix("goto -> bb") {
        let target = parse_bb_num(after)?;
        return Some(MirTerm::Goto { target });
    }
    if clean.starts_with("drop(") {
        let open = clean.find('(')?;
        let close = find_matching_paren(clean, open)?;
        let place = clean[open + 1..close].trim().to_string();
        let rest = clean[close + 1..].trim();
        let (target, unwind) = parse_return_unwind(rest);
        return Some(MirTerm::Drop {
            place,
            target,
            unwind,
            loc,
        });
    }
    if clean.starts_with("assert(") {
        let open = clean.find('(')?;
        let close = find_matching_paren(clean, open)?;
        let inner = &clean[open + 1..close];
        let args = split_top_commas(inner);
        let cond_raw = args.first().map(|s| s.trim()).unwrap_or("");
        let (expected, cond) = if let Some(rest) = cond_raw.strip_prefix('!') {
            (false, rest.trim().to_string())
        } else {
            (true, cond_raw.to_string())
        };
        let msg = args
            .get(1)
            .map(|s| s.trim().trim_matches('"').to_string())
            .unwrap_or_default();
        let rest = clean[close + 1..].trim();
        let (target, unwind) = parse_success_unwind(rest);
        let target = target?;
        return Some(MirTerm::Assert {
            cond,
            expected,
            msg,
            target,
            unwind,
            loc,
        });
    }
    if clean.starts_with("switchInt(") {
        let open = clean.find('(')?;
        let close = find_matching_paren(clean, open)?;
        let discr = clean[open + 1..close].trim().to_string();
        let rest = clean[close + 1..].trim();
        let b_open = rest.find('[')?;
        let b_close = rest.rfind(']')?;
        let table = &rest[b_open + 1..b_close];
        let mut targets = Vec::new();
        let mut otherwise: Option<u32> = None;
        for part in split_top_commas(table) {
            let p = part.trim();
            if let Some(ow) = p.strip_prefix("otherwise: bb") {
                otherwise = parse_bb_num(ow);
            } else if let Some((val_s, bb_s)) = p.split_once(": bb")
                && let Ok(val) = val_s.trim().parse::<u128>()
                && let Some(bb) = parse_bb_num(bb_s)
            {
                targets.push((val, bb));
            }
        }
        let otherwise = otherwise?;
        return Some(MirTerm::SwitchInt {
            discr,
            targets,
            otherwise,
            loc,
        });
    }
    // Call terminator: `dest = func(args) -> [return: bbX, unwind: bbY]`
    if let Some((call_part, edge_part)) = split_top_arrow(clean) {
        let (dest, expr) = match split_top_assign(call_part) {
            Some((d, e)) => (Some(d.trim().to_string()), e.trim()),
            None => (None, call_part.trim()),
        };
        if let Some(open) = find_call_open_paren(expr)
            && let Some(close) = find_matching_paren(expr, open)
        {
            let func = expr[..open].trim().to_string();
            let args = split_top_commas(&expr[open + 1..close])
                .into_iter()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
                .collect();
            let (target, unwind) = parse_return_unwind(&format!("-> {edge_part}"));
            return Some(MirTerm::Call {
                dest,
                func,
                args,
                target,
                unwind,
                loc,
            });
        }
    }
    None
}

fn parse_return_unwind(rest: &str) -> (Option<u32>, Option<u32>) {
    let mut target = None;
    let mut unwind = None;
    if let Some(pos) = rest.find("return: bb") {
        target = parse_bb_num(&rest[pos + "return: bb".len()..]);
    }
    if let Some(pos) = rest.find("unwind: bb") {
        unwind = parse_bb_num(&rest[pos + "unwind: bb".len()..]);
    }
    (target, unwind)
}

fn parse_success_unwind(rest: &str) -> (Option<u32>, Option<u32>) {
    let mut target = None;
    let mut unwind = None;
    if let Some(pos) = rest.find("success: bb") {
        target = parse_bb_num(&rest[pos + "success: bb".len()..]);
    }
    if let Some(pos) = rest.find("unwind: bb") {
        unwind = parse_bb_num(&rest[pos + "unwind: bb".len()..]);
    }
    (target, unwind)
}

fn parse_bb_num(s: &str) -> Option<u32> {
    let digits: String = s.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

pub fn parse_local_id(s: &str) -> Option<u32> {
    let t = s
        .trim()
        .strip_prefix("copy ")
        .or_else(|| s.trim().strip_prefix("move "))
        .unwrap_or(s.trim());
    let rest = t.strip_prefix('_')?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u32>().ok()
}

/// Split trailing `// ... at <file>:<line>:<col>: ...` safely even when `<file>` has a Windows drive colon.
fn split_span_comment<'a>(line: &'a str, crate_dir: &Path) -> (&'a str, Location) {
    let Some(slash_pos) = find_line_comment(line) else {
        return (line.trim(), Location::Unknown);
    };
    let code = line[..slash_pos].trim();
    let comment = &line[slash_pos + 2..];
    let Some(at_pos) = comment.rfind(" at ") else {
        return (code, Location::Unknown);
    };
    let span_part = comment[at_pos + 4..].trim();
    // Format: `<file>:<start_line>:<start_col>: <end_line>:<end_col>`
    let start_part = span_part.split(": ").next().unwrap_or(span_part).trim();
    let mut rev = start_part.rsplitn(3, ':');
    let col_s = rev.next();
    let line_s = rev.next();
    let file_s = rev.next();
    if let (Some(col_s), Some(line_s), Some(file_s)) = (col_s, line_s, file_s)
        && let (Ok(col), Ok(ln)) = (col_s.parse::<u32>(), line_s.parse::<u32>())
    {
        let normalized_dir = normalize_mir_path(&crate_dir.to_string_lossy());
        let mut file = normalize_mir_path(file_s);
        let prefix_match = if cfg!(windows) {
            let f_low = file.to_ascii_lowercase();
            let d_low = normalized_dir.to_ascii_lowercase();
            f_low == d_low
                || (f_low.starts_with(&d_low)
                    && file.as_bytes().get(normalized_dir.len()) == Some(&b'/'))
        } else {
            file == normalized_dir
                || (file.starts_with(&normalized_dir)
                    && file.as_bytes().get(normalized_dir.len()) == Some(&b'/'))
        };
        if prefix_match {
            file = file[normalized_dir.len()..]
                .trim_start_matches('/')
                .to_string();
        }
        return (
            code,
            Location::RustSpan {
                file,
                line: ln,
                col,
                end_line: ln,
                end_col: col,
            },
        );
    }
    (code, Location::Unknown)
}

fn normalize_mir_path(raw: &str) -> String {
    let mut p = raw.replace('\\', "/");
    if let Some(rest) = p.strip_prefix("//?/") {
        p = rest.to_string();
    }
    while p.len() > 3 && p.ends_with('/') {
        p.pop();
    }
    p
}

fn find_line_comment(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn skip_str_or_char(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) == Some(&b'"') {
        let mut j = i + 1;
        while j < bytes.len() {
            if bytes[j] == b'\\' {
                j = (j + 2).min(bytes.len());
                continue;
            }
            if bytes[j] == b'"' {
                return Some(j + 1);
            }
            j += 1;
        }
        return Some(bytes.len());
    }
    if bytes.get(i) == Some(&b'\'') {
        if bytes.get(i + 1) == Some(&b'\\') {
            let mut j = i + 2;
            if j < bytes.len() {
                j += 1;
                while j < bytes.len() && j - i <= 12 {
                    if bytes[j] == b'\'' {
                        return Some(j + 1);
                    }
                    j += 1;
                }
            }
        } else if i + 2 < bytes.len() && bytes[i + 1] != b'\'' && bytes[i + 2] == b'\'' {
            return Some(i + 3);
        }
    }
    None
}

fn split_single_colon(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth -= 1,
            b')' | b']' | b'}' => depth -= 1,
            b':' if depth == 0 => {
                if bytes.get(i + 1) == Some(&b':') {
                    i += 2;
                    continue;
                }
                return Some((&s[..i], &s[i + 1..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_arrow(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth -= 1,
            b')' | b']' | b'}' => depth -= 1,
            b' ' if depth == 0 && s[i..].starts_with(" -> ") => {
                return Some((&s[..i], &s[i + 4..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_assign(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth -= 1,
            b')' | b']' | b'}' => depth -= 1,
            b'=' if depth == 0 => {
                let next = bytes.get(i + 1).copied();
                if prev != Some(b'=')
                    && prev != Some(b'!')
                    && prev != Some(b'<')
                    && prev != Some(b'>')
                    && next != Some(b'=')
                    && next != Some(b'>')
                {
                    return Some((&s[..i], &s[i + 1..]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_call_open_paren(expr: &str) -> Option<usize> {
    let bytes = expr.as_bytes();
    let mut depth_angle = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'<' => depth_angle += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth_angle -= 1,
            b'(' if depth_angle == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
}

fn find_matching_paren(s: &str, open_idx: usize) -> Option<usize> {
    let bytes = s.as_bytes();
    if bytes.get(open_idx) != Some(&b'(') {
        return None;
    }
    let mut depth = 0i32;
    let mut i = open_idx;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = skip_str_or_char(bytes, i) {
            i = next_i;
            continue;
        }
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'(' | b'[' | b'{' | b'<' => depth += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth -= 1,
            b')' | b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start <= s.len() {
        out.push(&s[start..]);
    }
    out
}
