//! Canonical `.cir` (`ConcDSL`) pretty-printer ensuring idempotent `parse -> fmt -> parse`.

use std::fmt::Write;

use concir_core::loc::Location;
use concir_dialects::conc::{
    AwaitTarget, Block, DesignDecl, FnBody, FnDecl, HoleEffectKind, HoleSpec, LetInit, LockMode,
    MatchPattern, MemoryOrder, ResourceDecl, ResourceKind, SelectArm, Stmt, TaskDecl,
};
use concir_dialects::req::{RoleDecl, RoleRule, RuleStmt, SpecDecl};
use concir_dialects::spec::{
    FairnessSpec, TemporalFormula, VerifyBlock, VerifyRule, VerifyRuleKind,
};
use concir_dialects::{ConcUnit, ModuleDecl, ModuleItem, TypeDecl, UseDecl};

/// Format a [`ConcUnit`] into canonical 4-space-indented `.cir` source code.
pub fn format_unit(unit: &ConcUnit) -> String {
    let mut p = Printer { out: String::new() };
    p.print_unit(unit);
    p.out
}

struct Printer {
    out: String,
}

impl Printer {
    fn ind(&mut self, level: usize) {
        for _ in 0..level {
            self.out.push_str("    ");
        }
    }

    fn req_prefix(&mut self, loc: &Location, level: usize) {
        for (id, desc) in loc.req_tags() {
            self.ind(level);
            if let Some(d) = desc {
                let _ = writeln!(self.out, "@req({id:?}, {d:?})");
            } else {
                let _ = writeln!(self.out, "@req({id:?})");
            }
        }
    }

    fn inline_req_prefix(&mut self, loc: &Location) {
        for (id, desc) in loc.req_tags() {
            if let Some(d) = desc {
                let _ = write!(self.out, "@req({id:?}, {d:?}) ");
            } else {
                let _ = write!(self.out, "@req({id:?}) ");
            }
        }
    }

    fn print_unit(&mut self, unit: &ConcUnit) {
        let mut first = true;
        let mut sep = |out: &mut String| {
            if !first {
                out.push('\n');
            }
            first = false;
        };
        for u in &unit.uses {
            sep(&mut self.out);
            self.print_use(u, 0);
        }
        for t in &unit.types {
            sep(&mut self.out);
            self.print_type_decl(t, 0);
        }
        for s in &unit.specs {
            sep(&mut self.out);
            self.print_spec(s, 0);
        }
        for d in &unit.designs {
            sep(&mut self.out);
            self.print_design(d, 0);
        }
        for v in &unit.verifies {
            sep(&mut self.out);
            self.print_verify(v, 0);
        }
        for m in &unit.modules {
            sep(&mut self.out);
            self.print_module(m, 0);
        }
    }

    fn print_use(&mut self, u: &UseDecl, level: usize) {
        self.req_prefix(&u.loc, level);
        self.ind(level);
        if u.items.is_empty() {
            let _ = writeln!(self.out, "use {}", u.path.join("::"));
        } else {
            let _ = writeln!(self.out, "use {}::{{ {} }}", u.path.join("::"), u.items.join(", "));
        }
    }

    fn print_type_decl(&mut self, t: &TypeDecl, level: usize) {
        self.req_prefix(&t.loc, level);
        self.ind(level);
        let pub_kw = if t.is_pub { "pub " } else { "" };
        let _ = writeln!(self.out, "{pub_kw}type {} = {}", t.name, t.ty);
    }

    fn print_module(&mut self, m: &ModuleDecl, level: usize) {
        self.req_prefix(&m.loc, level);
        self.ind(level);
        let _ = writeln!(self.out, "mod {} {{", m.name);
        for item in &m.items {
            match item {
                ModuleItem::Use(u) => self.print_use(u, level + 1),
                ModuleItem::Type(t) => self.print_type_decl(t, level + 1),
                ModuleItem::Spec(s) => self.print_spec(s, level + 1),
                ModuleItem::Design(d) => self.print_design(d, level + 1),
                ModuleItem::Verify(v) => self.print_verify(v, level + 1),
            }
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_spec(&mut self, s: &SpecDecl, level: usize) {
        self.req_prefix(&s.loc, level);
        self.ind(level);
        let _ = writeln!(self.out, "spec {} {{", s.name);
        for sv in &s.states {
            self.req_prefix(&sv.loc, level + 1);
            self.ind(level + 1);
            let _ = writeln!(self.out, "state {}: {} = {}", sv.name, sv.ty, sv.init);
        }
        if !s.milestones.is_empty() {
            let mut i = 0;
            while i < s.milestones.len() {
                let tags = s.milestones[i].loc.req_tags();
                let mut j = i + 1;
                while j < s.milestones.len() && s.milestones[j].loc.req_tags() == tags {
                    j += 1;
                }
                self.req_prefix(&s.milestones[i].loc, level + 1);
                self.ind(level + 1);
                let names: Vec<&str> = s.milestones[i..j]
                    .iter()
                    .map(|m| m.name.as_str())
                    .collect();
                let _ = writeln!(self.out, "milestone {}", names.join(", "));
                i = j;
            }
        }
        for role in &s.roles {
            self.out.push('\n');
            self.print_role(role, level + 1);
        }
        for vb in &s.verifies {
            self.out.push('\n');
            self.print_verify(vb, level + 1);
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_role(&mut self, role: &RoleDecl, level: usize) {
        self.req_prefix(&role.loc, level);
        self.ind(level);
        if role.instances == 1 {
            let _ = writeln!(self.out, "role {} {{", role.name);
        } else {
            let _ = writeln!(self.out, "role {}[{}] {{", role.name, role.instances);
        }
        for rule in &role.rules {
            self.print_role_rule(rule, level + 1);
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_role_rule(&mut self, rule: &RoleRule, level: usize) {
        self.ind(level);
        self.inline_req_prefix(&rule.loc);
        let _ = write!(self.out, "{} -> {}", rule.from, rule.to);
        if let Some(g) = &rule.guard {
            let _ = write!(self.out, " when {}", stmt::fmt_header_expr(g));
        }
        self.out.push_str(" {\n");
        for st in &rule.body {
            self.ind(level + 1);
            match st {
                RuleStmt::Assign { target, expr, .. } => {
                    let _ = writeln!(self.out, "{target} = {expr}");
                }
                RuleStmt::Emit { milestone, .. } => {
                    let _ = writeln!(self.out, "emit {milestone}");
                }
            }
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_design(&mut self, d: &DesignDecl, level: usize) {
        self.req_prefix(&d.loc, level);
        self.ind(level);
        let _ = write!(self.out, "design {}", d.name);
        if let Some(refines) = &d.refines {
            let _ = write!(self.out, " refines {}", refines.join("::"));
        }
        self.out.push_str(" {\n");
        for res in &d.resources {
            self.print_resource(res, level + 1);
        }
        if !d.glues.is_empty() {
            self.out.push('\n');
            for g in &d.glues {
                self.req_prefix(&g.loc, level + 1);
                self.ind(level + 1);
                let _ = writeln!(self.out, "glue {}", g.expr);
            }
        }
        for task in &d.tasks {
            self.out.push('\n');
            self.print_task(task, level + 1);
        }
        for func in &d.functions {
            self.out.push('\n');
            self.print_fn(func, level + 1);
        }
        for vb in &d.verifies {
            self.out.push('\n');
            self.print_verify(vb, level + 1);
        }
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_resource(&mut self, res: &ResourceDecl, level: usize) {
        self.req_prefix(&res.loc, level);
        self.ind(level);
        let pub_kw = if res.is_pub { "pub " } else { "" };
        match &res.kind {
            ResourceKind::Mutex { is_async, fields } | ResourceKind::RwLock { is_async, fields } => {
                let async_kw = if *is_async { "async " } else { "" };
                let kw = if matches!(res.kind, ResourceKind::Mutex { .. }) {
                    "mutex"
                } else {
                    "rwlock"
                };
                let _ = writeln!(self.out, "{pub_kw}{async_kw}{kw} {} {{", res.name);
                for f in fields {
                    self.ind(level + 1);
                    if let Some(init) = &f.init {
                        let _ = writeln!(self.out, "{}: {} = {init}", f.name, f.ty);
                    } else {
                        let _ = writeln!(self.out, "{}: {}", f.name, f.ty);
                    }
                }
                self.ind(level);
                self.out.push_str("}\n");
            }
            ResourceKind::Condvar { on_lock } => {
                let _ = writeln!(self.out, "{pub_kw}condvar {} on {}", res.name, on_lock.join("::"));
            }
            ResourceKind::Channel { elem_ty, capacity } => {
                let _ = writeln!(self.out, "{pub_kw}channel {}: {elem_ty}[{capacity}]", res.name);
            }
            ResourceKind::Semaphore { permits } => {
                let _ = writeln!(self.out, "{pub_kw}semaphore {}({permits})", res.name);
            }
            ResourceKind::Atomic { ty, init } => {
                let _ = writeln!(self.out, "{pub_kw}atomic {}: {ty} = {init}", res.name);
            }
            ResourceKind::Var { ty, init } => {
                let _ = writeln!(self.out, "{pub_kw}var {}: {ty} = {init}", res.name);
            }
        }
    }

    fn print_task(&mut self, task: &TaskDecl, level: usize) {
        self.req_prefix(&task.loc, level);
        self.ind(level);
        let pub_kw = if task.is_pub { "pub " } else { "" };
        let async_kw = if task.is_async { "async " } else { "" };
        let kind_kw = if task.is_entry { "entry" } else { "task" };
        let _ = write!(self.out, "{pub_kw}{async_kw}{kind_kw} {}", task.name);
        if let Some(b) = task.bound {
            let _ = write!(self.out, "[bound = {b}]");
        }
        self.out.push_str(" {\n");
        self.print_block_body(&task.body, level + 1);
        self.ind(level);
        self.out.push_str("}\n");
    }

    fn print_fn(&mut self, func: &FnDecl, level: usize) {
        self.req_prefix(&func.loc, level);
        self.ind(level);
        let pub_kw = if func.is_pub { "pub " } else { "" };
        let async_kw = if func.is_async { "async " } else { "" };
        let params: Vec<String> = func
            .params
            .iter()
            .map(|p| format!("{}: {}", p.name, p.ty))
            .collect();
        let _ = write!(
            self.out,
            "{pub_kw}{async_kw}fn {}({})",
            func.name,
            params.join(", ")
        );
        if let Some(ret) = &func.returns {
            let _ = write!(self.out, " -> {ret}");
        }
        if !func.requires_locks.is_empty() {
            let _ = write!(self.out, " requires ({})", func.requires_locks.join(", "));
        }
        match &func.body {
            FnBody::Block(block) => {
                self.out.push_str(" {\n");
                self.print_block_body(block, level + 1);
                self.ind(level);
                self.out.push_str("}\n");
            }
            FnBody::Hole(hole) => {
                self.out.push_str(" = ");
                self.print_hole_inline(hole, level);
                self.out.push('\n');
            }
        }
    }

}

mod stmt;
