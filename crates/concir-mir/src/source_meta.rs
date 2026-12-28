//! Source-level metadata extraction: struct field layouts, `@fn_begin`/`@hole_begin`
//! anchors, optional `provenance_map.json`, and token-aware soundness-boundary scanning.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use concir_core::loc::Location;
use concir_core::verdict::BoundaryReason;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructField {
    pub index: usize,
    pub name: String,
    pub ty: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FnAnchor {
    pub logical_name: String,
    pub rust_name: Option<String>,
    pub file: String,
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoleRegion {
    pub id: String,
    pub desc: String,
    pub file: String,
    pub start_line: u32,
    pub end_line: u32,
    pub enclosing_fn: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct SourceMeta {
    pub structs: BTreeMap<String, Vec<StructField>>,
    pub fn_anchors: BTreeMap<String, FnAnchor>,
    pub rust_to_logical_fn: BTreeMap<String, String>,
    pub holes: Vec<HoleRegion>,
    pub unguarded_shared_fields: Vec<(String, String, String, Location)>, // (struct, field, ty, loc)
    pub boundary_reasons: Vec<BoundaryReason>,
    pub provenance: Option<serde_json::Value>,
    pub file_sources: BTreeMap<String, String>,
}

pub fn collect_source_meta(crate_dir: &Path) -> Result<SourceMeta, String> {
    let src_dir = crate_dir.join("src");
    let mut rs_files = Vec::new();
    walk_rs_files(&src_dir, &mut rs_files)?;
    rs_files.sort();

    let mut meta = SourceMeta::default();
    let prov_path = crate_dir.join("provenance_map.json");
    if prov_path.exists()
        && let Ok(text) = fs::read_to_string(&prov_path)
    {
        meta.provenance = serde_json::from_str(&text).ok();
    }

    for path in rs_files {
        let rel = path
            .strip_prefix(crate_dir)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        let content = fs::read_to_string(&path)
            .map_err(|e| format!("failed reading '{}': {e}", path.display()))?;
        scan_anchors(&rel, &content, &mut meta);
        scan_structs(&rel, &content, &mut meta);
        scan_boundary_tokens(&rel, &content, &mut meta);
        meta.file_sources.insert(rel, content);
    }

    // Track unguarded mutable/plain fields on `Shared` for O3 checks.
    if let Some(shared_fields) = meta.structs.get("Shared") {
        for f in shared_fields {
            let compact = f.ty.replace(' ', "");
            let is_sync_wrapped = compact.contains("Mutex<")
                || compact.contains("RwLock<")
                || compact.contains("Condvar")
                || compact.contains("CountingSemaphore")
                || compact.contains("SyncSender<")
                || compact.contains("Sender<")
                || compact.contains("Receiver<")
                || compact.contains("Atomic");
            if !is_sync_wrapped {
                meta.unguarded_shared_fields.push((
                    "Shared".to_string(),
                    f.name.clone(),
                    f.ty.clone(),
                    Location::Unknown,
                ));
            }
        }
    }

    Ok(meta)
}

fn walk_rs_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir)
        .map_err(|e| format!("failed reading dir '{}': {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("dir entry error: {e}"))?;
        let p = entry.path();
        if p.is_dir() {
            walk_rs_files(&p, out)?;
        } else if p.extension().and_then(|s| s.to_str()) == Some("rs") {
            out.push(p);
        }
    }
    Ok(())
}

fn scan_anchors(rel_file: &str, content: &str, meta: &mut SourceMeta) {
    let mut open_fn: Option<(String, u32, Option<String>)> = None;
    let mut open_holes: Vec<(String, String, u32, Option<String>)> = Vec::new();
    let mut block_comment_depth = 0usize;
    let mut in_raw_str: Option<usize> = None;
    let mut in_norm_str = false;
    let mut attr_depth = 0i32;

    for (idx, line) in content.lines().enumerate() {
        let ln = (idx + 1) as u32;
        let line_starts_code = block_comment_depth == 0 && in_raw_str.is_none() && !in_norm_str;
        advance_lexical_state(
            line,
            &mut block_comment_depth,
            &mut in_raw_str,
            &mut in_norm_str,
        );
        if !line_starts_code {
            continue;
        }
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("// @fn_begin(")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let logical = inner.trim().to_string();
            open_fn = Some((logical, ln, None));
            attr_depth = 0;
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("// @fn_end(")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let logical = inner.trim().to_string();
            if let Some((open_name, start_line, rust_name)) = open_fn.take()
                && open_name == logical
            {
                if let Some(rn) = &rust_name {
                    meta.rust_to_logical_fn.insert(rn.clone(), logical.clone());
                }
                meta.fn_anchors.insert(
                    logical.clone(),
                    FnAnchor {
                        logical_name: logical,
                        rust_name,
                        file: rel_file.to_string(),
                        start_line,
                        end_line: ln,
                    },
                );
            }
            attr_depth = 0;
            continue;
        }
        if let Some((_, _, ref mut rn)) = open_fn
            && rn.is_none()
        {
            if attr_depth > 0 || trimmed.starts_with("#[") || trimmed.starts_with("#![") {
                attr_depth += count_attr_bracket_delta(trimmed);
                if attr_depth < 0 {
                    attr_depth = 0;
                }
            } else if !trimmed.is_empty()
                && !trimmed.starts_with("//")
                && !trimmed.starts_with("/*")
                && let Some(parsed) = parse_fn_name(trimmed)
            {
                *rn = Some(parsed);
            }
        }

        if let Some(rest) = trimmed.strip_prefix("// @hole_begin(")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let (id, desc) = match inner.split_once(':') {
                Some((a, b)) => (a.trim().to_string(), b.trim().to_string()),
                None => (inner.trim().to_string(), String::new()),
            };
            let enclosing = open_fn.as_ref().and_then(|f| f.2.clone());
            open_holes.push((id, desc, ln, enclosing));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("// @hole_end(")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let end_id = inner.trim();
            if let Some(pos) = open_holes.iter().rposition(|h| h.0 == end_id) {
                let (id, desc, start_line, enclosing_fn) = open_holes.remove(pos);
                meta.holes.push(HoleRegion {
                    id,
                    desc,
                    file: rel_file.to_string(),
                    start_line,
                    end_line: ln,
                    enclosing_fn,
                });
            }
        }
    }
}

fn count_attr_bracket_delta(line: &str) -> i32 {
    let clean = strip_comments_and_strings(line, false);
    let mut delta = 0i32;
    for ch in clean.chars() {
        match ch {
            '[' => delta += 1,
            ']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn advance_lexical_state(
    line: &str,
    block_comment_depth: &mut usize,
    in_raw_str: &mut Option<usize>,
    in_norm_str: &mut bool,
) {
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    let mut idx = 0usize;
    let mut prev_is_ident = false;

    while idx < chars.len() {
        let ch = chars[idx].1;
        let next = chars.get(idx + 1).map(|p| p.1);

        if *block_comment_depth > 0 {
            if ch == '/' && next == Some('*') {
                *block_comment_depth += 1;
                idx += 2;
            } else if ch == '*' && next == Some('/') {
                *block_comment_depth -= 1;
                idx += 2;
            } else {
                idx += 1;
            }
            prev_is_ident = false;
            continue;
        }
        if let Some(hashes) = *in_raw_str {
            if ch == '"' {
                let mut matched = 0usize;
                while matched < hashes
                    && chars.get(idx + 1 + matched).map(|p| p.1) == Some('#')
                {
                    matched += 1;
                }
                if matched == hashes {
                    *in_raw_str = None;
                    idx += 1 + hashes;
                    prev_is_ident = false;
                    continue;
                }
            }
            idx += 1;
            prev_is_ident = false;
            continue;
        }
        if *in_norm_str {
            if ch == '\\' {
                idx += 2;
                continue;
            }
            if ch == '"' {
                *in_norm_str = false;
            }
            idx += 1;
            prev_is_ident = false;
            continue;
        }

        if ch == '/' && next == Some('/') {
            break;
        }
        if ch == '/' && next == Some('*') {
            *block_comment_depth = 1;
            idx += 2;
            prev_is_ident = false;
            continue;
        }
        if !prev_is_ident
            && let Some((prefix_len, hashes)) = match_raw_string_prefix(&chars, idx)
        {
            *in_raw_str = Some(hashes);
            idx += prefix_len;
            prev_is_ident = false;
            continue;
        }
        if !prev_is_ident && matches!(ch, 'b' | 'c') && next == Some('"') {
            *in_norm_str = true;
            idx += 2;
            prev_is_ident = false;
            continue;
        }
        if !prev_is_ident && ch == 'b' && next == Some('\'')
            && let Some(consumed) = match_char_lit(&chars, idx + 1)
        {
            idx += 1 + consumed;
            prev_is_ident = false;
            continue;
        }
        if ch == '"' {
            *in_norm_str = true;
            idx += 1;
            prev_is_ident = false;
            continue;
        }
        if ch == '\''
            && let Some(consumed) = match_char_lit(&chars, idx)
        {
            idx += consumed;
            prev_is_ident = false;
            continue;
        }
        prev_is_ident = is_ident_cont_char(ch);
        idx += 1;
    }
}

fn match_raw_string_prefix(chars: &[(usize, char)], idx: usize) -> Option<(usize, usize)> {
    let ch = chars.get(idx)?.1;
    let after_prefix = if ch == 'r' {
        idx + 1
    } else if matches!(ch, 'b' | 'c') && chars.get(idx + 1).map(|p| p.1) == Some('r') {
        idx + 2
    } else {
        return None;
    };
    let mut k = after_prefix;
    let mut hashes = 0usize;
    while chars.get(k).map(|p| p.1) == Some('#') {
        hashes += 1;
        k += 1;
    }
    if chars.get(k).map(|p| p.1) == Some('"') {
        Some((k + 1 - idx, hashes))
    } else {
        None
    }
}

fn match_char_lit(chars: &[(usize, char)], idx: usize) -> Option<usize> {
    if chars.get(idx)?.1 != '\'' {
        return None;
    }
    let next = chars.get(idx + 1)?.1;
    if next == '\\' {
        let mut k = idx + 2;
        if k >= chars.len() {
            return None;
        }
        // Scan until closing `'` on the same line (bounded escape length).
        k += 1;
        while k < chars.len() && k - idx <= 12 {
            let c = chars[k].1;
            if c == '\'' {
                return Some(k + 1 - idx);
            }
            if c == '\n' {
                return None;
            }
            k += 1;
        }
        None
    } else if next != '\'' && next != '\n' && chars.get(idx + 2).map(|p| p.1) == Some('\'') {
        Some(3)
    } else {
        None
    }
}

fn parse_fn_name(trimmed: &str) -> Option<String> {
    let clean = strip_comments_and_strings(trimmed, false);
    let mut parts = clean.split_whitespace();
    while let Some(tok) = parts.next() {
        if tok == "fn" {
            let sig = parts.next()?;
            let sig = sig.strip_prefix("r#").unwrap_or(sig);
            let name: String = sig
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return (!name.is_empty()).then_some(name);
        }
    }
    None
}

fn scan_structs(rel_file: &str, content: &str, meta: &mut SourceMeta) {
    let stripped = strip_comments_and_strings(content, false);
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < stripped.len() {
        if let Some(after) = match_keyword(&stripped, i, "struct") {
            let mut j = skip_ws(&stripped, after);
            let name_start = j;
            while j < stripped.len() {
                let ch = stripped[j..].chars().next().unwrap();
                if is_ident_cont_char(ch) {
                    j += ch.len_utf8();
                } else {
                    break;
                }
            }
            let sname_raw = &stripped[name_start..j];
            let sname = sname_raw.strip_prefix("r#").unwrap_or(sname_raw).to_string();
            j = skip_ws(&stripped, j);
            if j < bytes.len() && bytes[j] == b'<' {
                j = skip_balanced(&stripped, j, b'<', b'>');
                j = skip_ws(&stripped, j);
            }
            // Skip optional `where ...` clause before `{` (ignore `;` / tuple structs).
            if let Some(after_where) = match_keyword(&stripped, j, "where") {
                j = skip_where_clause(&stripped, after_where);
                j = skip_ws(&stripped, j);
            }
            if !sname.is_empty() && j < bytes.len() && bytes[j] == b'{' {
                let body_end = skip_balanced(&stripped, j, b'{', b'}');
                if body_end > j + 1 {
                    let body = &stripped[j + 1..body_end - 1];
                    let fields = parse_struct_fields(body);
                    if !fields.is_empty() {
                        meta.structs.insert(sname, fields);
                    }
                    i = body_end;
                    continue;
                }
            }
        }
        let ch = stripped[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    let _ = rel_file;
}

fn skip_where_clause(src: &str, start: usize) -> usize {
    let bytes = src.as_bytes();
    let mut i = start;
    let mut depth_angle = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brack = 0i32;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'<' => depth_angle += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth_angle -= 1,
            b'(' => depth_paren += 1,
            b')' => depth_paren -= 1,
            b'[' => depth_brack += 1,
            b']' => depth_brack -= 1,
            b'{' | b';' if depth_angle == 0 && depth_paren == 0 && depth_brack == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

fn parse_struct_fields(body: &str) -> Vec<StructField> {
    let mut fields = Vec::new();
    let mut depth_angle = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brack = 0i32;
    let mut depth_brace = 0i32;
    let mut start = 0usize;

    let bytes = body.as_bytes();
    for i in 0..=bytes.len() {
        let is_end = i == bytes.len();
        let ch = if is_end { b',' } else { bytes[i] };
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match ch {
            b'<' => depth_angle += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth_angle -= 1,
            b'(' => depth_paren += 1,
            b')' => depth_paren -= 1,
            b'[' => depth_brack += 1,
            b']' => depth_brack -= 1,
            b'{' => depth_brace += 1,
            b'}' => depth_brace -= 1,
            b',' if depth_angle == 0
                && depth_paren == 0
                && depth_brack == 0
                && depth_brace == 0 =>
            {
                let item = strip_field_attrs_and_vis(body[start..i].trim());
                start = i + 1;
                if let Some((lhs, rhs)) = split_single_colon(item) {
                    let raw_name = lhs.split_whitespace().last().unwrap_or("").trim();
                    let fname = raw_name.strip_prefix("r#").unwrap_or(raw_name).to_string();
                    let ty = rhs.trim().to_string();
                    if !fname.is_empty() && !fname.starts_with('#') && !ty.is_empty() {
                        let idx = fields.len();
                        fields.push(StructField {
                            index: idx,
                            name: fname,
                            ty,
                        });
                    }
                }
            }
            _ => {}
        }
    }
    fields
}

fn strip_field_attrs_and_vis(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with('#')
            && let Some(brack) = s[1..].find('[')
        {
            let open = 1 + brack;
            let end = skip_balanced(s, open, b'[', b']');
            s = &s[end..];
            continue;
        }
        if let Some(rest) = s.strip_prefix("pub") {
            let after = rest.trim_start();
            if after.starts_with('(') {
                let end = skip_balanced(after, 0, b'(', b')');
                s = &after[end..];
                continue;
            } else if rest.starts_with(|c: char| c.is_whitespace()) {
                s = after;
                continue;
            }
        }
        break;
    }
    s.trim()
}

fn split_single_colon(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth_angle = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brack = 0i32;
    let mut depth_brace = 0i32;
    let mut i = 0;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        match bytes[i] {
            b'<' => depth_angle += 1,
            b'>' if prev != Some(b'-') && prev != Some(b'=') => depth_angle -= 1,
            b'(' => depth_paren += 1,
            b')' => depth_paren -= 1,
            b'[' => depth_brack += 1,
            b']' => depth_brack -= 1,
            b'{' => depth_brace += 1,
            b'}' => depth_brace -= 1,
            b':' if depth_angle == 0
                && depth_paren == 0
                && depth_brack == 0
                && depth_brace == 0 =>
            {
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

#[derive(Debug, Clone)]
struct Token {
    text: String,
    line: u32,
    col: u32,
}

fn scan_boundary_tokens(rel_file: &str, content: &str, meta: &mut SourceMeta) {
    let clean = strip_comments_and_strings(content, true);
    let tokens = tokenize(&clean);
    let mut i = 0;
    while i < tokens.len() {
        let tok = &tokens[i];
        let loc = || Location::RustSpan {
            file: rel_file.to_string(),
            line: tok.line,
            col: tok.col,
            end_line: tok.line,
            end_col: tok.col + tok.text.chars().count() as u32,
        };
        if tok.text == "unsafe" {
            let prev = i.checked_sub(1).and_then(|p| tokens.get(p)).map(|t| t.text.as_str()).unwrap_or("");
            let next = tokens.get(i + 1).map(|t| t.text.as_str()).unwrap_or("");
            if matches!(next, "{" | "fn" | "impl" | "trait" | "extern" | "auto")
                || (prev == "[" && next == "(")
            {
                let detail = if prev == "[" && next == "(" {
                    "found `#[unsafe(...)]` attribute outside modeled safe Rust".to_string()
                } else {
                    format!("found `unsafe {next}` outside modeled safe Rust")
                };
                meta.boundary_reasons.push(BoundaryReason {
                    kind: "unsafe_code".into(),
                    detail,
                    loc: loc(),
                });
            }
        } else if tok.text == "extern" {
            let next = tokens.get(i + 1).map(|t| t.text.as_str()).unwrap_or("");
            if next == "{" || next == "fn" || next == "STRING" {
                meta.boundary_reasons.push(BoundaryReason {
                    kind: "extern_ffi".into(),
                    detail: "found `extern` FFI declaration".into(),
                    loc: loc(),
                });
            }
        } else if tok.text == "static"
            && tokens.get(i + 1).map(|t| t.text.as_str()) == Some("mut")
        {
            meta.boundary_reasons.push(BoundaryReason {
                kind: "static_mut".into(),
                detail: "found `static mut` global mutable state".into(),
                loc: loc(),
            });
        } else if tok.text == "&"
            && tokens.get(i + 1).map(|t| t.text.as_str()) == Some("raw")
            && matches!(
                tokens.get(i + 2).map(|t| t.text.as_str()),
                Some("const" | "mut")
            )
        {
            meta.boundary_reasons.push(BoundaryReason {
                kind: "raw_pointer".into(),
                detail: "found `&raw const`/`&raw mut` raw pointer borrow".into(),
                loc: loc(),
            });
        } else if tok.text == "*"
            && matches!(
                tokens.get(i + 1).map(|t| t.text.as_str()),
                Some("const" | "mut")
            )
            && !(tokens.get(i + 1).map(|t| t.text.as_str()) == Some("const")
                && tokens.get(i + 2).map(|t| t.text.as_str()) == Some("{"))
        {
            meta.boundary_reasons.push(BoundaryReason {
                kind: "raw_pointer".into(),
                detail: "found raw pointer type `*const`/`*mut`".into(),
                loc: loc(),
            });
        } else if matches!(
            tok.text.as_str(),
            "Vec"
                | "HashMap"
                | "BTreeMap"
                | "VecDeque"
                | "LinkedList"
                | "HashSet"
                | "BTreeSet"
                | "Box"
                | "Arc"
        ) {
            let angle_idx = if tokens.get(i + 1).map(|t| t.text.as_str()) == Some("<") {
                Some(i + 1)
            } else if tokens.get(i + 1).map(|t| t.text.as_str()) == Some(":")
                && tokens.get(i + 2).map(|t| t.text.as_str()) == Some(":")
                && tokens.get(i + 3).map(|t| t.text.as_str()) == Some("<")
            {
                Some(i + 3)
            } else {
                None
            };
            if let Some(open_idx) = angle_idx {
                let is_wrapper = matches!(tok.text.as_str(), "Box" | "Arc");
                let is_slice =
                    tokens.get(open_idx + 1).map(|t| t.text.as_str()) == Some("[");
                if !is_wrapper || is_slice {
                    let mut depth = 0i32;
                    let mut j = open_idx;
                    let mut has_lock = false;
                    while j < tokens.len() {
                        let prev = j.checked_sub(1).and_then(|p| tokens.get(p)).map(|t| t.text.as_str());
                        match tokens[j].text.as_str() {
                            "<" => depth += 1,
                            ">" if prev != Some("-") && prev != Some("=") => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            "Mutex" | "RwLock" => has_lock = true,
                            _ => {}
                        }
                        j += 1;
                    }
                    if has_lock {
                        meta.boundary_reasons.push(BoundaryReason {
                            kind: "dynamic_lock_collection".into(),
                            detail: format!(
                                "dynamic lock collection `{}<...>` cannot be statically bounded",
                                tok.text
                            ),
                            loc: loc(),
                        });
                    }
                }
            }
        }
        i += 1;
    }
}

/// Strip comments, string literals, and char/byte literals while preserving line structure.
fn strip_comments_and_strings(src: &str, mark_string_token: bool) -> String {
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let mut out = String::with_capacity(src.len() + 16);
    let mut idx = 0usize;
    let mut prev_is_ident = false;

    while idx < chars.len() {
        let ch = chars[idx].1;
        let next = chars.get(idx + 1).map(|p| p.1);

        // Line comment
        if ch == '/' && next == Some('/') {
            while idx < chars.len() && chars[idx].1 != '\n' {
                out.push(' ');
                idx += 1;
            }
            prev_is_ident = false;
            continue;
        }
        // Block comment (nested)
        if ch == '/' && next == Some('*') {
            let mut depth = 1usize;
            out.push_str("  ");
            idx += 2;
            while idx < chars.len() && depth > 0 {
                let c = chars[idx].1;
                let n = chars.get(idx + 1).map(|p| p.1);
                if c == '/' && n == Some('*') {
                    depth += 1;
                    out.push_str("  ");
                    idx += 2;
                } else if c == '*' && n == Some('/') {
                    depth -= 1;
                    out.push_str("  ");
                    idx += 2;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    idx += 1;
                }
            }
            prev_is_ident = false;
            continue;
        }
        // Raw string literal: r"...", r#"..."#, br#"..."#, cr#"..."#
        if !prev_is_ident
            && let Some((prefix_len, hashes)) = match_raw_string_prefix(&chars, idx)
        {
            if mark_string_token {
                out.push_str(" STRING ");
            } else {
                for _ in 0..prefix_len {
                    out.push(' ');
                }
            }
            idx += prefix_len;
            while idx < chars.len() {
                let c = chars[idx].1;
                if c == '"' {
                    let mut matched = 0usize;
                    while matched < hashes
                        && chars.get(idx + 1 + matched).map(|p| p.1) == Some('#')
                    {
                        matched += 1;
                    }
                    if matched == hashes {
                        for _ in 0..(1 + hashes) {
                            out.push(' ');
                        }
                        idx += 1 + hashes;
                        break;
                    }
                }
                out.push(if c == '\n' { '\n' } else { ' ' });
                idx += 1;
            }
            prev_is_ident = false;
            continue;
        }
        // Byte/C string literal: b"...", c"..."
        if !prev_is_ident && matches!(ch, 'b' | 'c') && next == Some('"') {
            if mark_string_token {
                out.push_str(" STRING ");
            } else {
                out.push_str("  ");
            }
            idx += 2;
            while idx < chars.len() && chars[idx].1 != '"' {
                let c = chars[idx].1;
                if c == '\\' && idx + 1 < chars.len() {
                    let n = chars[idx + 1].1;
                    out.push(' ');
                    out.push(if n == '\n' { '\n' } else { ' ' });
                    idx += 2;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    idx += 1;
                }
            }
            if idx < chars.len() {
                out.push(' ');
                idx += 1;
            }
            prev_is_ident = false;
            continue;
        }
        // Normal string literal
        if ch == '"' {
            if mark_string_token {
                out.push_str(" STRING ");
            } else {
                out.push(' ');
            }
            idx += 1;
            while idx < chars.len() && chars[idx].1 != '"' {
                let c = chars[idx].1;
                if c == '\\' && idx + 1 < chars.len() {
                    let n = chars[idx + 1].1;
                    out.push(' ');
                    out.push(if n == '\n' { '\n' } else { ' ' });
                    idx += 2;
                } else {
                    out.push(if c == '\n' { '\n' } else { ' ' });
                    idx += 1;
                }
            }
            if idx < chars.len() {
                out.push(' ');
                idx += 1;
            }
            prev_is_ident = false;
            continue;
        }
        // Byte literal: b'...'
        if !prev_is_ident
            && ch == 'b'
            && next == Some('\'')
            && let Some(consumed) = match_char_lit(&chars, idx + 1)
        {
            for _ in 0..(1 + consumed) {
                out.push(' ');
            }
            idx += 1 + consumed;
            prev_is_ident = false;
            continue;
        }
        // Char literal (distinguished from lifetimes `'a`, `'static`)
        if ch == '\''
            && let Some(consumed) = match_char_lit(&chars, idx)
        {
            for _ in 0..consumed {
                out.push(' ');
            }
            idx += consumed;
            prev_is_ident = false;
            continue;
        }
        out.push(ch);
        prev_is_ident = is_ident_cont_char(ch);
        idx += 1;
    }
    out
}

fn tokenize(src: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut line = 1u32;
    let mut col = 1u32;
    let chars: Vec<(usize, char)> = src.char_indices().collect();
    let mut idx = 0usize;
    while idx < chars.len() {
        let (byte_pos, ch) = chars[idx];
        if ch == '\n' {
            line += 1;
            col = 1;
            idx += 1;
            continue;
        }
        if ch.is_whitespace() {
            col += 1;
            idx += 1;
            continue;
        }
        // Keep raw identifiers (`r#unsafe`, `r#extern`, ...) as a single token.
        if ch == 'r'
            && chars.get(idx + 1).map(|p| p.1) == Some('#')
            && chars
                .get(idx + 2)
                .is_some_and(|p| is_ident_start_char(p.1))
        {
            let start_col = col;
            idx += 2;
            col += 2;
            while idx < chars.len() && is_ident_cont_char(chars[idx].1) {
                idx += 1;
                col += 1;
            }
            let end_byte = chars.get(idx).map(|p| p.0).unwrap_or(src.len());
            out.push(Token {
                text: src[byte_pos..end_byte].to_string(),
                line,
                col: start_col,
            });
            continue;
        }
        if is_ident_start_char(ch) {
            let start_col = col;
            while idx < chars.len() && is_ident_cont_char(chars[idx].1) {
                idx += 1;
                col += 1;
            }
            let end_byte = chars.get(idx).map(|p| p.0).unwrap_or(src.len());
            out.push(Token {
                text: src[byte_pos..end_byte].to_string(),
                line,
                col: start_col,
            });
            continue;
        }
        out.push(Token {
            text: ch.to_string(),
            line,
            col,
        });
        idx += 1;
        col += 1;
    }
    out
}

fn match_keyword(src: &str, idx: usize, kw: &str) -> Option<usize> {
    if !src[idx..].starts_with(kw) {
        return None;
    }
    if idx > 0
        && let Some(prev) = src[..idx].chars().next_back()
        && is_ident_cont_char(prev)
    {
        return None;
    }
    let end = idx + kw.len();
    if end < src.len()
        && let Some(next) = src[end..].chars().next()
        && is_ident_cont_char(next)
    {
        return None;
    }
    Some(end)
}

fn skip_ws(src: &str, mut i: usize) -> usize {
    while i < src.len() {
        let ch = src[i..].chars().next().unwrap();
        if ch.is_whitespace() {
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    i
}

fn skip_balanced(src: &str, start: usize, open: u8, close: u8) -> usize {
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    while i < bytes.len() {
        let prev = i.checked_sub(1).map(|p| bytes[p]);
        if bytes[i] == open {
            depth += 1;
        } else if bytes[i] == close
            && !(open == b'<' && close == b'>' && matches!(prev, Some(b'-' | b'=')))
        {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn is_ident_start_char(ch: char) -> bool {
    ch.is_alphabetic() || ch == '_'
}

fn is_ident_cont_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}
