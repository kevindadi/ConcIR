//! Hand-written lexer for `.cir` (`ConcDSL`) with exact 1-based source spans.

use concir_core::loc::{FileId, Location, Span};
use concir_core::verdict::Diagnostic;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    Attr(String),
    Int(i128),
    Str(String),
    DotDotEq,
    Arrow,
    TildeArrow,
    FatArrow,
    ColonColon,
    AndAnd,
    OrOr,
    EqEq,
    NotEq,
    Le,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Bang,
    Eq,
    Lt,
    Gt,
    Dot,
    Comma,
    Colon,
    Semi,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LBracket,
    RBracket,
    Eof,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Tokenize a `.cir` source string into a stream ending with [`TokenKind::Eof`].
pub fn tokenize(src: &str, file: FileId) -> Result<Vec<Token>, Vec<Diagnostic>> {
    let mut lexer = Lexer {
        src,
        pos: 0,
        line: 1,
        col: 1,
        file,
    };
    let mut tokens = Vec::new();
    let mut diags = Vec::new();

    while let Some(ch) = lexer.peek() {
        if ch.is_whitespace() {
            lexer.bump();
            continue;
        }
        if ch == '/' && lexer.peek_second() == Some('/') {
            while let Some(c) = lexer.bump() {
                if c == '\n' {
                    break;
                }
            }
            continue;
        }
        if ch == '/' && lexer.peek_second() == Some('*') {
            let start_line = lexer.line;
            let start_col = lexer.col;
            lexer.bump();
            lexer.bump();
            let mut closed = false;
            while let Some(c) = lexer.bump() {
                if c == '*' && lexer.peek() == Some('/') {
                    lexer.bump();
                    closed = true;
                    break;
                }
            }
            if !closed {
                let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                diags.push(Diagnostic::error(
                    "P001",
                    "unterminated block comment",
                    Location::DslSpan(span),
                ));
                return Err(diags);
            }
            continue;
        }

        let start_line = lexer.line;
        let start_col = lexer.col;

        let kind = match ch {
            '@' => {
                lexer.bump();
                let name = lexer.read_ident_chars();
                if name.is_empty() {
                    let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                    diags.push(
                        Diagnostic::error("P001", "expected annotation name after '@'", Location::DslSpan(span))
                            .with_hint("use `@req(\"R1\")` or `@hole id(\"desc\")`"),
                    );
                    continue;
                }
                TokenKind::Attr(name)
            }
            '"' => match lexer.read_string(start_line, start_col) {
                Ok(s) => TokenKind::Str(s),
                Err(d) => {
                    diags.push(*d);
                    return Err(diags);
                }
            },
            c if c.is_ascii_digit() => match lexer.read_int(start_line, start_col) {
                Ok(n) => TokenKind::Int(n),
                Err(d) => {
                    diags.push(*d);
                    continue;
                }
            },
            c if c.is_ascii_alphabetic() || c == '_' => TokenKind::Ident(lexer.read_ident_chars()),
            '.' => {
                lexer.bump();
                if lexer.peek() == Some('.') && lexer.peek_second() == Some('=') {
                    lexer.bump();
                    lexer.bump();
                    TokenKind::DotDotEq
                } else {
                    TokenKind::Dot
                }
            }
            '-' => {
                lexer.bump();
                if lexer.peek() == Some('>') {
                    lexer.bump();
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            '~' => {
                lexer.bump();
                if lexer.peek() == Some('>') {
                    lexer.bump();
                    TokenKind::TildeArrow
                } else {
                    let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                    diags.push(
                        Diagnostic::error("P001", "unexpected '~'", Location::DslSpan(span))
                            .with_hint("did you mean '~>' (response operator)?"),
                    );
                    continue;
                }
            }
            '=' => {
                lexer.bump();
                if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::EqEq
                } else if lexer.peek() == Some('>') {
                    lexer.bump();
                    TokenKind::FatArrow
                } else {
                    TokenKind::Eq
                }
            }
            '!' => {
                lexer.bump();
                if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::NotEq
                } else {
                    TokenKind::Bang
                }
            }
            '<' => {
                lexer.bump();
                if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::Le
                } else {
                    TokenKind::Lt
                }
            }
            '>' => {
                lexer.bump();
                if lexer.peek() == Some('=') {
                    lexer.bump();
                    TokenKind::Ge
                } else {
                    TokenKind::Gt
                }
            }
            ':' => {
                lexer.bump();
                if lexer.peek() == Some(':') {
                    lexer.bump();
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            '&' => {
                lexer.bump();
                if lexer.peek() == Some('&') {
                    lexer.bump();
                    TokenKind::AndAnd
                } else {
                    let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                    diags.push(
                        Diagnostic::error("P001", "unexpected '&'", Location::DslSpan(span))
                            .with_hint("use '&&' for logical AND"),
                    );
                    continue;
                }
            }
            '|' => {
                lexer.bump();
                if lexer.peek() == Some('|') {
                    lexer.bump();
                    TokenKind::OrOr
                } else {
                    let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                    diags.push(
                        Diagnostic::error("P001", "unexpected '|'", Location::DslSpan(span))
                            .with_hint("use '||' for logical OR"),
                    );
                    continue;
                }
            }
            '+' => {
                lexer.bump();
                TokenKind::Plus
            }
            '*' => {
                lexer.bump();
                TokenKind::Star
            }
            '/' => {
                lexer.bump();
                TokenKind::Slash
            }
            '%' => {
                lexer.bump();
                TokenKind::Percent
            }
            ',' => {
                lexer.bump();
                TokenKind::Comma
            }
            ';' => {
                lexer.bump();
                TokenKind::Semi
            }
            '{' => {
                lexer.bump();
                TokenKind::LBrace
            }
            '}' => {
                lexer.bump();
                TokenKind::RBrace
            }
            '(' => {
                lexer.bump();
                TokenKind::LParen
            }
            ')' => {
                lexer.bump();
                TokenKind::RParen
            }
            '[' => {
                lexer.bump();
                TokenKind::LBracket
            }
            ']' => {
                lexer.bump();
                TokenKind::RBracket
            }
            other => {
                lexer.bump();
                let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
                diags.push(Diagnostic::error(
                    "P001",
                    format!("unexpected character '{other}'"),
                    Location::DslSpan(span),
                ));
                continue;
            }
        };

        let span = Span::new(file, start_line, start_col, lexer.line, lexer.col);
        tokens.push(Token { kind, span });
    }

    if !diags.is_empty() {
        return Err(diags);
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span::new(file, lexer.line, lexer.col, lexer.line, lexer.col),
    });
    Ok(tokens)
}

struct Lexer<'a> {
    src: &'a str,
    pos: usize,
    line: u32,
    col: u32,
    file: FileId,
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_second(&self) -> Option<char> {
        let mut iter = self.src[self.pos..].chars();
        iter.next()?;
        iter.next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn read_ident_chars(&mut self) -> String {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_alphanumeric() || c == '_') {
            self.bump();
        }
        self.src[start..self.pos].to_string()
    }

    fn read_int(&mut self, start_line: u32, start_col: u32) -> Result<i128, Box<Diagnostic>> {
        let start = self.pos;
        while matches!(self.peek(), Some(c) if c.is_ascii_digit() || c == '_') {
            self.bump();
        }
        let cleaned: String = self.src[start..self.pos]
            .chars()
            .filter(|c| *c != '_')
            .collect();
        cleaned.parse::<i128>().map_err(|e| {
            let span = Span::new(self.file, start_line, start_col, self.line, self.col);
            Box::new(Diagnostic::error(
                "P001",
                format!("invalid integer literal '{cleaned}': {e}"),
                Location::DslSpan(span),
            ))
        })
    }

    fn read_string(&mut self, start_line: u32, start_col: u32) -> Result<String, Box<Diagnostic>> {
        self.bump(); // opening quote
        let mut out = String::new();
        while let Some(ch) = self.bump() {
            match ch {
                '"' => return Ok(out),
                '\\' => {
                    let Some(esc) = self.bump() else {
                        break;
                    };
                    match esc {
                        '"' => out.push('"'),
                        '\'' => out.push('\''),
                        '\\' => out.push('\\'),
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '0' => out.push('\0'),
                        'u' => {
                            if self.bump() != Some('{') {
                                let span = Span::new(
                                    self.file,
                                    start_line,
                                    start_col,
                                    self.line,
                                    self.col,
                                );
                                return Err(Box::new(Diagnostic::error(
                                    "P001",
                                    "expected '{' after '\\u'",
                                    Location::DslSpan(span),
                                )));
                            }
                            let mut hex = String::new();
                            loop {
                                match self.bump() {
                                    Some('}') => break,
                                    Some(h) if h.is_ascii_hexdigit() && hex.len() < 6 => {
                                        hex.push(h);
                                    }
                                    _ => {
                                        let span = Span::new(
                                            self.file,
                                            start_line,
                                            start_col,
                                            self.line,
                                            self.col,
                                        );
                                        return Err(Box::new(Diagnostic::error(
                                            "P001",
                                            "invalid \\u{...} escape sequence",
                                            Location::DslSpan(span),
                                        )));
                                    }
                                }
                            }
                            let code = (!hex.is_empty())
                                .then(|| u32::from_str_radix(&hex, 16).ok())
                                .flatten()
                                .and_then(char::from_u32);
                            if let Some(ch) = code {
                                out.push(ch);
                            } else {
                                let span = Span::new(
                                    self.file,
                                    start_line,
                                    start_col,
                                    self.line,
                                    self.col,
                                );
                                return Err(Box::new(Diagnostic::error(
                                    "P001",
                                    format!("invalid Unicode scalar '\\u{{{hex}}}'"),
                                    Location::DslSpan(span),
                                )));
                            }
                        }
                        other => {
                            let span =
                                Span::new(self.file, start_line, start_col, self.line, self.col);
                            return Err(Box::new(Diagnostic::error(
                                "P001",
                                format!("unsupported escape sequence '\\{other}'"),
                                Location::DslSpan(span),
                            )));
                        }
                    }
                }
                c => out.push(c),
            }
        }
        let span = Span::new(self.file, start_line, start_col, self.line, self.col);
        Err(Box::new(Diagnostic::error(
            "P001",
            "unterminated string literal",
            Location::DslSpan(span),
        )))
    }
}
