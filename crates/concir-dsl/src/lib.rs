//! ConcDSL (`.cir`) surface language lexer, parser, canonical formatter, and JSON-AST bridge.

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
