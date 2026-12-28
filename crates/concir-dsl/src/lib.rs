//! ConcDSL (`.cir`) surface language lexer, parser, canonical formatter, and JSON-AST bridge.
//!
//! # Design Rationale
//!
//! Humans and LLMs author compact `.cir` text rather than verbose flat JSON graphs; tooling
//! converts losslessly between `.cir` and JSON AST via [`to_json_ast`] and [`from_json_ast`].
//! [`format_unit`] produces canonical 4-space-indented output so `parse -> fmt -> parse` is
//! strictly idempotent.
//!
//! # Type-Driven Modeling
//!
//! - Bounded finite types (`Bool`, `lo..=hi`, `enum`, bounded `struct`, bounded arrays) enter
//!   the Petri-net state space automatically without a manual `modeled` flag.
//! - `opaque("description")` abstracts sequential domain payloads out of model checking and
//!   surfaces them as domain-data notes inside `concir prompt`.
//! - Unbounded `Int` participates in SMT and implementation contracts while remaining outside finite PN exploration.
//!
//! # Complexity Eliminated Structurally
//!
//! - Replaces hand-wired `s1`/`s2`/`goto`/`branch` labels with structured `if`/`while`/`match`.
//! - Replaces separate `protection` tables with ownership-first `mutex`/`rwlock` blocks.
//! - Replaces paired `mutex_lock`/`mutex_unlock` ops with lexical RAII `lock { ... }` regions
//!   (plus an optional `unlock g` escape hatch for non-lexical patterns).
//! - Unifies `abstract_step`, `seq_hole`, and empty bodies into one `@hole` construct.
//! - Unifies predicate JSON trees, expressions, and contracts into a single `CoreExpr`.
//!
//! # Compact EBNF Summary
//!
//! ```text
//! File        = { UseDecl | TypeDecl | SpecBlock | DesignBlock | VerifyBlock | ModuleBlock } ;
//! SpecBlock   = "spec", Ident, "{", { "state" | "milestone" | "role" | VerifyBlock }, "}" ;
//! DesignBlock = "design", Ident, [ "refines", Path ], "{",
//!               { ResourceDecl | "glue" Expr | TaskDecl | FnDecl | VerifyBlock }, "}" ;
//! ResourceDecl = [ "async" ], ( "mutex" | "rwlock" ), Ident, "{", { FieldInit }, "}"
//!              | "condvar", Ident, "on", Path
//!              | "channel", Ident, ":", TypeExpr, "[", IntLit, "]"
//!              | "semaphore", Ident, "(", IntLit, ")"
//!              | ( "atomic" | "var" ), Ident, ":", TypeExpr, "=", Expr ;
//! HoleStmt    = "@hole", Ident, "(", StringLit, ")", [ "[", EffectList, "]" ],
//!               [ Block ], [ "emit", Ident ] ;
//! VerifyBlock = "verify", [ Ident ], "{", { [ "@req", "(", StringLit, ")" ], VerifyRule }, "}" ;
//! ```
//!
//! Legacy JSON inputs starting with `{` are rejected with error `P000` and an actionable hint.

pub mod lexer;
pub mod parser;
pub mod printer;

use concir_core::loc::FileId;
use concir_core::verdict::Diagnostic;
use concir_dialects::ConcUnit;

/// Parse a `.cir` source string into a [`ConcUnit`] with fused `@req` + source-span provenance.
pub fn parse_str(src: &str, file_id: FileId) -> Result<ConcUnit, Vec<Diagnostic>> {
    let tokens = lexer::tokenize(src, file_id)?;
    parser::parse_tokens(tokens, file_id)
}

/// Format a [`ConcUnit`] into canonical `.cir` surface syntax.
pub fn format_unit(unit: &ConcUnit) -> String {
    printer::format_unit(unit)
}

/// Serialize a [`ConcUnit`] into lossless pretty JSON AST form.
pub fn to_json_ast(unit: &ConcUnit) -> Result<String, serde_json::Error> {
    serde_json::to_string_pretty(unit)
}

/// Deserialize a [`ConcUnit`] from lossless JSON AST form.
pub fn from_json_ast(json: &str) -> Result<ConcUnit, serde_json::Error> {
    serde_json::from_str(json)
}
