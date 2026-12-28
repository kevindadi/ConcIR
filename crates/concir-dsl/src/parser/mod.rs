//! Recursive-descent parser for `.cir` (`ConcDSL`) into [`ConcUnit`].

mod expr;
mod stmt;
mod verify;

use std::collections::BTreeMap;

use concir_core::loc::{FileId, Location, Span};
use concir_core::ty::Type;
use concir_core::verdict::Diagnostic;
use concir_dialects::conc::{
    DesignDecl, FieldInit, FnBody, FnDecl, GlueDecl, Param, ResourceDecl, ResourceKind, TaskDecl,
};
use concir_dialects::req::{MilestoneDecl, RoleDecl, RoleRule, RuleStmt, SpecDecl, StateVarDecl};
use concir_dialects::{ConcUnit, ModuleDecl, ModuleItem, TypeDecl, UseDecl};

use crate::lexer::{Token, TokenKind};

pub(crate) type ParseResult<T> = Result<T, Box<Diagnostic>>;

pub fn parse_tokens(tokens: Vec<Token>, file_id: FileId) -> Result<ConcUnit, Vec<Diagnostic>> {
    let mut p = Parser {
        tokens,
        pos: 0,
        file_id,
    };
    if p.check(&TokenKind::LBrace) {
        return Err(vec![Diagnostic::error(
            "P000",
            "unexpected '{' at start of .cir file",
            p.cur_loc(),
        )
        .with_hint(
            "this parser expects `.cir` surface syntax (spec/design/verify); use `from_json_ast` for JSON AST files",
        )]);
    }
    match p.parse_unit() {
        Ok(unit) => Ok(unit),
        Err(diag) => Err(vec![*diag]),
    }
}

pub(crate) struct Parser {
    pub(crate) tokens: Vec<Token>,
    pub(crate) pos: usize,
    pub(crate) file_id: FileId,
}

impl Parser {
    pub(crate) fn cur(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("eof token present"))
    }

    pub(crate) fn peek(&self, offset: usize) -> &Token {
        self.tokens
            .get(self.pos + offset)
            .unwrap_or_else(|| self.tokens.last().expect("eof token present"))
    }

    pub(crate) fn bump(&mut self) -> Token {
        let tok = self.cur().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    pub(crate) fn cur_span(&self) -> Span {
        self.cur().span
    }

    pub(crate) fn cur_loc(&self) -> Location {
        Location::DslSpan(self.cur_span())
    }

    pub(crate) fn is_eof(&self) -> bool {
        matches!(self.cur().kind, TokenKind::Eof)
    }

    pub(crate) fn check(&self, kind: &TokenKind) -> bool {
        &self.cur().kind == kind
    }

    pub(crate) fn check_kw(&self, kw: &str) -> bool {
        matches!(&self.cur().kind, TokenKind::Ident(s) if s == kw)
    }

    pub(crate) fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn eat_kw(&mut self, kw: &str) -> bool {
        if self.check_kw(kw) {
            self.bump();
            true
        } else {
            false
        }
    }

    pub(crate) fn expect(&mut self, kind: &TokenKind, label: &str) -> ParseResult<Span> {
        if self.check(kind) {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(format!("expected {label}, found {:?}", self.cur().kind)))
        }
    }

    pub(crate) fn expect_kw(&mut self, kw: &str) -> ParseResult<Span> {
        if self.check_kw(kw) {
            Ok(self.bump().span)
        } else {
            Err(self.error_here(format!("expected keyword '{kw}', found {:?}", self.cur().kind)))
        }
    }

    pub(crate) fn expect_ident(&mut self, label: &str) -> ParseResult<(String, Span)> {
        match self.cur().kind.clone() {
            TokenKind::Ident(name) => {
                let span = self.bump().span;
                Ok((name, span))
            }
            _ => Err(self.error_here(format!("expected {label}, found {:?}", self.cur().kind))),
        }
    }

    pub(crate) fn expect_str(&mut self, label: &str) -> ParseResult<(String, Span)> {
        match self.cur().kind.clone() {
            TokenKind::Str(s) => {
                let span = self.bump().span;
                Ok((s, span))
            }
            _ => Err(self.error_here(format!("expected {label}, found {:?}", self.cur().kind))),
        }
    }

    pub(crate) fn expect_int(&mut self, label: &str) -> ParseResult<(i128, Span)> {
        if self.eat(&TokenKind::Minus) {
            match self.cur().kind.clone() {
                TokenKind::Int(n) => {
                    let span = self.bump().span;
                    Ok((-n, span))
                }
                _ => Err(self.error_here(format!("expected {label} after '-'"))),
            }
        } else {
            match self.cur().kind.clone() {
                TokenKind::Int(n) => {
                    let span = self.bump().span;
                    Ok((n, span))
                }
                _ => Err(self.error_here(format!("expected {label}, found {:?}", self.cur().kind))),
            }
        }
    }

    pub(crate) fn error_here(&self, msg: impl Into<String>) -> Box<Diagnostic> {
        Box::new(Diagnostic::error("P002", msg, self.cur_loc()))
    }

    pub(crate) fn parse_path(&mut self) -> ParseResult<(Vec<String>, Span)> {
        let (first, mut span) = self.expect_ident("identifier")?;
        let mut segs = vec![first];
        while self.eat(&TokenKind::ColonColon) {
            let (seg, s) = self.expect_ident("path segment")?;
            span = span.merge(s);
            segs.push(seg);
        }
        Ok((segs, span))
    }

    /// Consume zero or more `@req("ID" [, "desc"])` prefix annotations.
    pub(crate) fn parse_req_tags(&mut self) -> ParseResult<Location> {
        let mut loc = Location::Unknown;
        while matches!(&self.cur().kind, TokenKind::Attr(a) if a == "req") {
            self.bump();
            self.expect(&TokenKind::LParen, "'('")?;
            let (id, _) = self.expect_str("requirement id string")?;
            let desc = if self.eat(&TokenKind::Comma) {
                Some(self.expect_str("requirement description string")?.0)
            } else {
                None
            };
            self.expect(&TokenKind::RParen, "')'")?;
            let tag = match desc {
                Some(d) => Location::req_with_desc(id, d),
                None => Location::req(id),
            };
            loc = Location::fuse(loc, tag);
        }
        Ok(loc)
    }

    pub(crate) fn loc_with_req(&self, req: Location, span: Span) -> Location {
        Location::fuse(req, Location::DslSpan(span))
    }

    fn parse_unit(&mut self) -> ParseResult<ConcUnit> {
        let mut unit = ConcUnit {
            loc: Location::DslSpan(Span::new(self.file_id, 1, 1, 1, 1)),
            ..Default::default()
        };
        while !self.is_eof() {
            let req = self.parse_req_tags()?;
            let is_pub = self.eat_kw("pub");
            if self.check_kw("use") {
                unit.uses.push(self.parse_use(req)?);
            } else if self.check_kw("type") {
                unit.types.push(self.parse_type_decl(is_pub, req)?);
            } else if self.check_kw("spec") {
                unit.specs.push(self.parse_spec(req)?);
            } else if self.check_kw("design") {
                unit.designs.push(self.parse_design(req)?);
            } else if self.check_kw("verify") {
                unit.verifies.push(self.parse_verify_block(req)?);
            } else if self.check_kw("mod") {
                unit.modules.push(self.parse_module(req)?);
            } else {
                return Err(Box::new(
                    self.error_here(format!(
                        "unexpected top-level token {:?}",
                        self.cur().kind
                    ))
                    .with_hint("expected `use`, `type`, `spec`, `design`, `verify`, or `mod`"),
                ));
            }
            self.eat(&TokenKind::Semi);
        }
        Ok(unit)
    }

    fn parse_use(&mut self, req: Location) -> ParseResult<UseDecl> {
        let start = self.expect_kw("use")?;
        let (first, mut span) = self.expect_ident("module path")?;
        let mut path = vec![first];
        let mut items = Vec::new();
        while self.eat(&TokenKind::ColonColon) {
            if self.eat(&TokenKind::LBrace) {
                if !self.check(&TokenKind::RBrace) {
                    loop {
                        let (name, _) = self.expect_ident("imported name")?;
                        items.push(name);
                        if !self.eat(&TokenKind::Comma) || self.check(&TokenKind::RBrace) {
                            break;
                        }
                    }
                }
                span = span.merge(self.expect(&TokenKind::RBrace, "'}'")?);
                break;
            }
            let (seg, s) = self.expect_ident("path segment")?;
            span = span.merge(s);
            path.push(seg);
        }
        Ok(UseDecl {
            path,
            items,
            loc: self.loc_with_req(req, start.merge(span)),
        })
    }

    fn parse_type_decl(&mut self, is_pub: bool, req: Location) -> ParseResult<TypeDecl> {
        let start = self.expect_kw("type")?;
        let (name, _) = self.expect_ident("type name")?;
        self.expect(&TokenKind::Eq, "'='")?;
        let (ty, end) = self.parse_type_expr()?;
        Ok(TypeDecl {
            is_pub,
            name,
            ty,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    pub(crate) fn parse_type_expr(&mut self) -> ParseResult<(Type, Span)> {
        if self.check(&TokenKind::LParen) {
            let start = self.bump().span;
            let end = self.expect(&TokenKind::RParen, "')'")?;
            return Ok((Type::Unit, start.merge(end)));
        }
        if self.eat(&TokenKind::LBracket) {
            let start = self.cur_span();
            let (elem, _) = self.parse_type_expr()?;
            self.expect(&TokenKind::Semi, "';'")?;
            let (len_val, _) = self.expect_int("array length")?;
            let end = self.expect(&TokenKind::RBracket, "']'")?;
            let len = usize::try_from(len_val)
                .map_err(|_| self.error_here("array length must be a non-negative integer"))?;
            return Ok((
                Type::Array {
                    elem: Box::new(elem),
                    len,
                },
                start.merge(end),
            ));
        }
        if self.check_kw("Bool") {
            let span = self.bump().span;
            return Ok((Type::Bool, span));
        }
        if self.check_kw("Int") {
            let span = self.bump().span;
            return Ok((Type::Int, span));
        }
        if self.check_kw("enum") {
            let start = self.bump().span;
            self.expect(&TokenKind::LBrace, "'{'")?;
            let mut variants = Vec::new();
            while !self.check(&TokenKind::RBrace) {
                let (v, _) = self.expect_ident("enum variant")?;
                variants.push(v);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace, "'}'")?;
            return Ok((Type::Enum { variants }, start.merge(end)));
        }
        if self.check_kw("struct") {
            let start = self.bump().span;
            self.expect(&TokenKind::LBrace, "'{'")?;
            let mut fields = BTreeMap::new();
            while !self.check(&TokenKind::RBrace) {
                let (fname, _) = self.expect_ident("field name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let (fty, _) = self.parse_type_expr()?;
                fields.insert(fname, fty);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            let end = self.expect(&TokenKind::RBrace, "'}'")?;
            return Ok((Type::Struct { fields }, start.merge(end)));
        }
        if self.check_kw("opaque") {
            let start = self.bump().span;
            self.expect(&TokenKind::LParen, "'('")?;
            let (desc, _) = self.expect_str("opaque type description")?;
            let end = self.expect(&TokenKind::RParen, "')'")?;
            return Ok((
                Type::Opaque { description: desc },
                start.merge(end),
            ));
        }
        if matches!(self.cur().kind, TokenKind::Int(_) | TokenKind::Minus) {
            let (lo, start) = self.expect_int("range lower bound")?;
            self.expect(&TokenKind::DotDotEq, "'..='")?;
            let (hi, end) = self.expect_int("range upper bound")?;
            let lo_i64 = i64::try_from(lo).map_err(|_| self.error_here("range lo out of i64"))?;
            let hi_i64 = i64::try_from(hi).map_err(|_| self.error_here("range hi out of i64"))?;
            return Ok((
                Type::BoundedInt {
                    lo: lo_i64,
                    hi: hi_i64,
                },
                start.merge(end),
            ));
        }
        let (segs, span) = self.parse_path()?;
        Ok((Type::Named(segs.join("::")), span))
    }

    fn parse_module(&mut self, req: Location) -> ParseResult<ModuleDecl> {
        let start = self.expect_kw("mod")?;
        let (name, _) = self.expect_ident("module name")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut items = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let item_req = self.parse_req_tags()?;
            let is_pub = self.eat_kw("pub");
            if self.check_kw("use") {
                items.push(ModuleItem::Use(self.parse_use(item_req)?));
            } else if self.check_kw("type") {
                items.push(ModuleItem::Type(self.parse_type_decl(is_pub, item_req)?));
            } else if self.check_kw("spec") {
                items.push(ModuleItem::Spec(self.parse_spec(item_req)?));
            } else if self.check_kw("design") {
                items.push(ModuleItem::Design(self.parse_design(item_req)?));
            } else if self.check_kw("verify") {
                items.push(ModuleItem::Verify(self.parse_verify_block(item_req)?));
            } else {
                return Err(self.error_here("unexpected item inside `mod`"));
            }
            self.eat(&TokenKind::Semi);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(ModuleDecl {
            name,
            items,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_spec(&mut self, req: Location) -> ParseResult<SpecDecl> {
        let start = self.expect_kw("spec")?;
        let (name, _) = self.expect_ident("spec name")?;
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut spec = SpecDecl {
            name,
            states: Vec::new(),
            milestones: Vec::new(),
            roles: Vec::new(),
            verifies: Vec::new(),
            loc: Location::Unknown,
        };
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let item_req = self.parse_req_tags()?;
            if self.eat_kw("state") {
                let s_start = self.cur_span();
                let (sname, _) = self.expect_ident("state variable name")?;
                self.expect(&TokenKind::Colon, "':'")?;
                let (ty, _) = self.parse_type_expr()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let init = self.parse_expr(true)?;
                spec.states.push(StateVarDecl {
                    name: sname,
                    ty,
                    init,
                    loc: self.loc_with_req(item_req, s_start),
                });
            } else if self.eat_kw("milestone") {
                loop {
                    let (mname, mspan) = self.expect_ident("milestone name")?;
                    spec.milestones.push(MilestoneDecl {
                        name: mname,
                        loc: self.loc_with_req(item_req.clone(), mspan),
                    });
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
            } else if self.check_kw("role") {
                spec.roles.push(self.parse_role(item_req)?);
            } else if self.check_kw("verify") {
                spec.verifies.push(self.parse_verify_block(item_req)?);
            } else {
                return Err(Box::new(
                    self.error_here("unexpected item inside `spec`")
                        .with_hint("expected `state`, `milestone`, `role`, or `verify`"),
                ));
            }
            self.eat(&TokenKind::Semi);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        spec.loc = self.loc_with_req(req, start.merge(end));
        Ok(spec)
    }

    fn parse_role(&mut self, req: Location) -> ParseResult<RoleDecl> {
        let start = self.expect_kw("role")?;
        let (name, _) = self.expect_ident("role name")?;
        let instances = if self.eat(&TokenKind::LBracket) {
            let (n, _) = self.expect_int("role instance count")?;
            self.expect(&TokenKind::RBracket, "']'")?;
            usize::try_from(n).map_err(|_| self.error_here("role instances must be >= 0"))?
        } else {
            1
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut rules = Vec::new();
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let rule_req = self.parse_req_tags()?;
            let (from, fspan) = self.expect_ident("source state")?;
            self.expect(&TokenKind::Arrow, "'->'")?;
            let (to, _) = self.expect_ident("target state")?;
            let guard = if self.eat_kw("when") {
                Some(self.parse_expr(false)?)
            } else {
                None
            };
            self.expect(&TokenKind::LBrace, "'{'")?;
            let mut body = Vec::new();
            while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                if self.eat_kw("emit") {
                    let (ms, ms_span) = self.expect_ident("milestone name")?;
                    body.push(RuleStmt::Emit {
                        milestone: ms,
                        loc: Location::DslSpan(ms_span),
                    });
                } else {
                    let (target, tspan) = self.expect_ident("state target")?;
                    self.expect(&TokenKind::Eq, "'='")?;
                    let expr = self.parse_expr(true)?;
                    body.push(RuleStmt::Assign {
                        target,
                        expr,
                        loc: Location::DslSpan(tspan),
                    });
                }
                self.eat(&TokenKind::Semi);
            }
            let r_end = self.expect(&TokenKind::RBrace, "'}'")?;
            rules.push(RoleRule {
                from,
                to,
                guard,
                body,
                loc: self.loc_with_req(rule_req, fspan.merge(r_end)),
            });
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        Ok(RoleDecl {
            name,
            instances,
            rules,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_design(&mut self, req: Location) -> ParseResult<DesignDecl> {
        let start = self.expect_kw("design")?;
        let (name, _) = self.expect_ident("design name")?;
        let refines = if self.eat_kw("refines") {
            Some(self.parse_path()?.0)
        } else {
            None
        };
        self.expect(&TokenKind::LBrace, "'{'")?;
        let mut design = DesignDecl {
            name,
            refines,
            resources: Vec::new(),
            glues: Vec::new(),
            tasks: Vec::new(),
            functions: Vec::new(),
            verifies: Vec::new(),
            loc: Location::Unknown,
        };
        while !self.check(&TokenKind::RBrace) && !self.is_eof() {
            let item_req = self.parse_req_tags()?;
            let is_pub = self.eat_kw("pub");
            let is_async = self.eat_kw("async");
            if self.check_kw("mutex")
                || self.check_kw("rwlock")
                || self.check_kw("condvar")
                || self.check_kw("channel")
                || self.check_kw("semaphore")
                || self.check_kw("atomic")
                || self.check_kw("var")
            {
                design
                    .resources
                    .push(self.parse_resource(is_pub, is_async, item_req)?);
            } else if self.eat_kw("glue") {
                let g_start = self.cur_span();
                let expr = self.parse_expr(true)?;
                design.glues.push(GlueDecl {
                    expr,
                    loc: self.loc_with_req(item_req, g_start),
                });
            } else if self.check_kw("task") || self.check_kw("entry") {
                design
                    .tasks
                    .push(self.parse_task(is_pub, is_async, item_req)?);
            } else if self.check_kw("fn") {
                design
                    .functions
                    .push(self.parse_fn(is_pub, is_async, item_req)?);
            } else if self.check_kw("verify") {
                design.verifies.push(self.parse_verify_block(item_req)?);
            } else {
                return Err(Box::new(
                    self.error_here("unexpected item inside `design`")
                        .with_hint(
                            "expected resource (`mutex`/`rwlock`/`condvar`/`channel`/`semaphore`/`atomic`/`var`), `glue`, `task`, `entry`, `fn`, or `verify`",
                        ),
                ));
            }
            self.eat(&TokenKind::Semi);
        }
        let end = self.expect(&TokenKind::RBrace, "'}'")?;
        design.loc = self.loc_with_req(req, start.merge(end));
        Ok(design)
    }

    fn parse_resource(
        &mut self,
        is_pub: bool,
        is_async: bool,
        req: Location,
    ) -> ParseResult<ResourceDecl> {
        let (kw, start) = self.expect_ident("resource kind")?;
        let (name, _) = self.expect_ident("resource name")?;
        let (kind, end) = match kw.as_str() {
            "mutex" | "rwlock" => {
                self.expect(&TokenKind::LBrace, "'{'")?;
                let mut fields = Vec::new();
                while !self.check(&TokenKind::RBrace) && !self.is_eof() {
                    let (fname, fspan) = self.expect_ident("field name")?;
                    self.expect(&TokenKind::Colon, "':'")?;
                    let (ty, tend) = self.parse_type_expr()?;
                    let init = if self.eat(&TokenKind::Eq) {
                        Some(self.parse_expr(true)?)
                    } else {
                        None
                    };
                    fields.push(FieldInit {
                        name: fname,
                        ty,
                        init,
                        loc: Location::DslSpan(fspan.merge(tend)),
                    });
                    self.eat(&TokenKind::Comma);
                    self.eat(&TokenKind::Semi);
                }
                let end = self.expect(&TokenKind::RBrace, "'}'")?;
                let rk = if kw == "mutex" {
                    ResourceKind::Mutex { is_async, fields }
                } else {
                    ResourceKind::RwLock { is_async, fields }
                };
                (rk, end)
            }
            "condvar" => {
                self.expect_kw("on")?;
                let (on_lock, end) = self.parse_path()?;
                (ResourceKind::Condvar { on_lock }, end)
            }
            "channel" => {
                self.expect(&TokenKind::Colon, "':'")?;
                let (elem_ty, _) = self.parse_type_expr()?;
                self.expect(&TokenKind::LBracket, "'['")?;
                let (cap_val, _) = self.expect_int("channel capacity")?;
                let end = self.expect(&TokenKind::RBracket, "']'")?;
                let capacity = usize::try_from(cap_val)
                    .map_err(|_| self.error_here("channel capacity must be >= 0"))?;
                (ResourceKind::Channel { elem_ty, capacity }, end)
            }
            "semaphore" => {
                self.expect(&TokenKind::LParen, "'('")?;
                let (perm_val, _) = self.expect_int("semaphore permits")?;
                let end = self.expect(&TokenKind::RParen, "')'")?;
                let permits = u32::try_from(perm_val)
                    .map_err(|_| self.error_here("semaphore permits must be >= 0"))?;
                (ResourceKind::Semaphore { permits }, end)
            }
            "atomic" | "var" => {
                self.expect(&TokenKind::Colon, "':'")?;
                let (ty, tend) = self.parse_type_expr()?;
                self.expect(&TokenKind::Eq, "'='")?;
                let init = self.parse_expr(true)?;
                let rk = if kw == "atomic" {
                    ResourceKind::Atomic { ty, init }
                } else {
                    ResourceKind::Var { ty, init }
                };
                (rk, tend)
            }
            other => {
                return Err(self.error_here(format!("unknown resource kind '{other}'")));
            }
        };
        Ok(ResourceDecl {
            is_pub,
            name,
            kind,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_task(
        &mut self,
        is_pub: bool,
        is_async: bool,
        req: Location,
    ) -> ParseResult<TaskDecl> {
        let is_entry = self.check_kw("entry");
        let start = self.bump().span;
        let (name, _) = self.expect_ident("task name")?;
        let bound = if self.eat(&TokenKind::LBracket) {
            self.expect_kw("bound")?;
            self.expect(&TokenKind::Eq, "'='")?;
            let (b_val, _) = self.expect_int("task bound")?;
            self.expect(&TokenKind::RBracket, "']'")?;
            Some(usize::try_from(b_val).map_err(|_| self.error_here("task bound must be >= 0"))?)
        } else {
            None
        };
        let body = self.parse_block()?;
        let end = body.loc.primary_dsl_span().unwrap_or(start);
        Ok(TaskDecl {
            is_pub,
            is_async,
            is_entry,
            name,
            bound,
            body,
            loc: self.loc_with_req(req, start.merge(end)),
        })
    }

    fn parse_fn(
        &mut self,
        is_pub: bool,
        is_async: bool,
        req: Location,
    ) -> ParseResult<FnDecl> {
        let start = self.expect_kw("fn")?;
        let (name, _) = self.expect_ident("function name")?;
        self.expect(&TokenKind::LParen, "'('")?;
        let mut params = Vec::new();
        while !self.check(&TokenKind::RParen) && !self.is_eof() {
            let (pname, _) = self.expect_ident("parameter name")?;
            self.expect(&TokenKind::Colon, "':'")?;
            let (ty, _) = self.parse_type_expr()?;
            params.push(Param { name: pname, ty });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "')'")?;
        let returns = if self.eat(&TokenKind::Arrow) {
            Some(self.parse_type_expr()?.0)
        } else {
            None
        };
        let mut requires_locks = Vec::new();
        if self.eat_kw("requires") {
            if self.eat(&TokenKind::LParen) {
                while !self.check(&TokenKind::RParen) && !self.is_eof() {
                    requires_locks.push(self.parse_path()?.0.join("::"));
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                self.expect(&TokenKind::RParen, "')'")?;
            } else {
                requires_locks.push(self.parse_path()?.0.join("::"));
            }
        }
        let body = if self.eat(&TokenKind::Eq) {
            FnBody::Hole(self.parse_hole(Location::Unknown)?)
        } else {
            FnBody::Block(self.parse_block()?)
        };
        Ok(FnDecl {
            is_pub,
            is_async,
            name,
            params,
            returns,
            requires_locks,
            body,
            loc: self.loc_with_req(req, start),
        })
    }
}
