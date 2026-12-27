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

    for (idx, line) in content.lines().enumerate() {
        let ln = (idx + 1) as u32;
        let trimmed = line.trim();

        if let Some(rest) = trimmed.strip_prefix("// @fn_begin(")
            && let Some(inner) = rest.strip_suffix(')')
        {
            let logical = inner.trim().to_string();
            open_fn = Some((logical, ln, None));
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
            continue;
        }
        if let Some((_, _, ref mut rn)) = open_fn
            && rn.is_none()
            && let Some(parsed) = parse_fn_name(trimmed)
        {
            *rn = Some(parsed);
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

fn parse_fn_name(trimmed: &str) -> Option<String> {
    let mut parts = trimmed.split_whitespace().peekable();
    while let Some(tok) = parts.next() {
        if tok == "fn" {
            let sig = parts.next()?;
            let name: String = sig
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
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
    while i < bytes.len() {
        if let Some(after) = match_keyword(&stripped, i, "struct") {
            let mut j = skip_ws(&stripped, after);
            let name_start = j;
            while j < bytes.len() && is_ident_cont(bytes[j]) {
                j += 1;
            }
            let sname = stripped[name_start..j].to_string();
            j = skip_ws(&stripped, j);
            // Skip optional generics `<...>`.
            if j < bytes.len() && bytes[j] == b'<' {
                j = skip_balanced(&stripped, j, b'<', b'>');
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
        i += 1;
    }
    let _ = rel_file;
}

fn parse_struct_fields(body: &str) -> Vec<StructField> {
    let mut fields = Vec::new();
    let mut depth_angle = 0i32;
    let mut depth_paren = 0i32;
    let mut depth_brack = 0i32;
    let mut start = 0usize;

    let bytes = body.as_bytes();
    for i in 0..=bytes.len() {
        let is_end = i == bytes.len();
        let ch = if is_end { b',' } else { bytes[i] };
        match ch {
            b'<' => depth_angle += 1,
            b'>' => depth_angle -= 1,
            b'(' => depth_paren += 1,
            b')' => depth_paren -= 1,
            b'[' => depth_brack += 1,
            b']' => depth_brack -= 1,
            b',' if depth_angle == 0 && depth_paren == 0 && depth_brack == 0 => {
                let item = body[start..i].trim();
                start = i + 1;
                if let Some((lhs, rhs)) = item.split_once(':') {
                    let fname = lhs
                        .split_whitespace()
                        .last()
                        .unwrap_or("")
                        .trim()
                        .to_string();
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
            end_col: tok.col + tok.text.len() as u32,
        };
        if tok.text == "unsafe" {
            let next = tokens.get(i + 1).map(|t| t.text.as_str()).unwrap_or("");
            if matches!(next, "{" | "fn" | "impl" | "trait" | "extern") {
                meta.boundary_reasons.push(BoundaryReason {
                    kind: "unsafe_code".into(),
                    detail: format!("found `unsafe {next}` outside modeled safe Rust"),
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
        } else if tok.text == "*"
            && matches!(
                tokens.get(i + 1).map(|t| t.text.as_str()),
                Some("const" | "mut")
            )
        {
            meta.boundary_reasons.push(BoundaryReason {
                kind: "raw_pointer".into(),
                detail: "found raw pointer type `*const`/`*mut`".into(),
                loc: loc(),
            });
        } else if matches!(tok.text.as_str(), "Vec" | "HashMap" | "BTreeMap" | "VecDeque")
            && tokens.get(i + 1).map(|t| t.text.as_str()) == Some("<")
        {
            let mut depth = 0i32;
            let mut j = i + 1;
            let mut has_lock = false;
            while j < tokens.len() {
                match tokens[j].text.as_str() {
                    "<" => depth += 1,
                    ">" => {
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
        i += 1;
    }
}

/// Strip comments and string literals, replacing characters with spaces to preserve line/col.
fn strip_comments_and_strings(src: &str, mark_string_token: bool) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        // Line comment
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        // Block comment (nested)
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            let mut depth = 1usize;
            out.push_str("  ");
            i += 2;
            while i < bytes.len() && depth > 0 {
                if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                    depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    depth -= 1;
                    out.push_str("  ");
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            continue;
        }
        // String literal
        if bytes[i] == b'"' {
            if mark_string_token {
                out.push_str("STRING");
            } else {
                out.push(' ');
            }
            i += 1;
            while i < bytes.len() && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    out.push(' ');
                    out.push(if bytes[i + 1] == b'\n' { '\n' } else { ' ' });
                    i += 2;
                } else {
                    out.push(if bytes[i] == b'\n' { '\n' } else { ' ' });
                    i += 1;
                }
            }
            if i < bytes.len() {
                out.push(' ');
                i += 1;
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn tokenize(src: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut line = 1u32;
    let mut col = 1u32;
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            col = 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            col += 1;
            i += 1;
            continue;
        }
        if is_ident_start(b) {
            let start = i;
            let start_col = col;
            while i < bytes.len() && is_ident_cont(bytes[i]) {
                i += 1;
                col += 1;
            }
            out.push(Token {
                text: src[start..i].to_string(),
                line,
                col: start_col,
            });
            continue;
        }
        out.push(Token {
            text: (b as char).to_string(),
            line,
            col,
        });
        i += 1;
        col += 1;
    }
    out
}

fn match_keyword(src: &str, idx: usize, kw: &str) -> Option<usize> {
    if !src[idx..].starts_with(kw) {
        return None;
    }
    let bytes = src.as_bytes();
    if idx > 0 && is_ident_cont(bytes[idx - 1]) {
        return None;
    }
    let end = idx + kw.len();
    if end < bytes.len() && is_ident_cont(bytes[end]) {
        return None;
    }
    Some(end)
}

fn skip_ws(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn skip_balanced(src: &str, start: usize, open: u8, close: u8) -> usize {
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    let mut i = start;
    while i < bytes.len() {
        if bytes[i] == open {
            depth += 1;
        } else if bytes[i] == close {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
