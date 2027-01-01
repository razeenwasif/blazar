//! Phase 1A: Go-style opinionated static analyzer (`blazar vet`).
//!
//! Warnings:
//! - `W-VET-001`: unused local variable (prefix with `_` to silence)
//! - `W-VET-002`: unused function parameter (prefix with `_` to silence)
//! - `W-VET-003`: unreachable statement after `return`, `break`, or `continue`
//! - `W-VET-004`: ignored `Result` value in expression statement
//! - `W-VET-005`: single-arm `select` without `timeout` or `default`
//! - `W-CAP-001`: package omits explicit `caps = [...]` under `--strict-caps` (non-`full` profile)

use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::generics::*;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VetOptions {
    pub strict_caps: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VetWarning {
    pub file: String,
    pub line: usize,
    pub code: &'static str,
    pub message: String,
}

impl std::fmt::Display for VetWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}: {}: {}",
            self.file, self.line, self.code, self.message
        )
    }
}

pub fn vet_source(file: &str, source: &str) -> Result<Vec<VetWarning>, String> {
    let program = crate::check_program_source(source).map_err(|d| d.to_string())?;
    Ok(vet_generics(&program.generics, file))
}

pub fn vet_path(path: &Path) -> Result<Vec<VetWarning>, String> {
    vet_path_with_options(path, VetOptions::default())
}

pub fn vet_path_with_options(path: &Path, opts: VetOptions) -> Result<Vec<VetWarning>, String> {
    let program = crate::check_program_path(path)?;
    let mut warnings = vet_generics(&program.generics, &path.display().to_string());
    if opts.strict_caps {
        let manifest_path = crate::modules::find_enclosing_manifest(path);
        if let Some(mpath) = manifest_path {
            let manifests = crate::modules::load_manifest_graph_manifests(&mpath)
                .map_err(|e| format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message))?;
            for (pkg_manifest_path, manifest) in manifests {
                if manifest.profile.as_deref() != Some("full") && manifest.caps.is_none() {
                    warnings.push(VetWarning {
                        file: pkg_manifest_path.display().to_string(),
                        line: 1,
                        code: "W-CAP-001",
                        message: format!(
                            "package `{}` omits `caps = [...]` in `blazar.toml` (declare an explicit capability ceiling, e.g. `caps = []`)",
                            manifest.name
                        ),
                    });
                }
            }
            warnings.sort_by(|a, b| {
                a.file
                    .cmp(&b.file)
                    .then(a.line.cmp(&b.line))
                    .then(a.code.cmp(b.code))
            });
        }
    }
    Ok(warnings)
}

fn vet_generics(prog: &GenericsProgram, file: &str) -> Vec<VetWarning> {
    let mut warnings = Vec::new();
    let mut result_fns: HashSet<&str> = HashSet::new();
    for f in &prog.functions {
        if matches!(f.ret, GType::Result(_, _)) {
            result_fns.insert(f.name.as_str());
        }
    }
    for f in &prog.functions {
        let mut used = HashSet::new();
        collect_reads_block(&f.body, &mut used);
        for p in &f.params {
            if !p.name.starts_with('_') && !used.contains(&p.name) {
                warnings.push(VetWarning {
                    file: file.to_string(),
                    line: p.line,
                    code: "W-VET-002",
                    message: format!(
                        "unused parameter `{}` in `fn {}` (prefix with `_` to silence)",
                        p.name, f.name
                    ),
                });
            }
        }
        vet_block(&f.body, file, &result_fns, &mut warnings);
    }
    for imp in &prog.impls {
        for m in &imp.methods {
            let mut used = HashSet::new();
            collect_reads_block(&m.body, &mut used);
            for (pn, _) in &m.params {
                if !pn.starts_with('_') && !used.contains(pn) {
                    warnings.push(VetWarning {
                        file: file.to_string(),
                        line: m.line,
                        code: "W-VET-002",
                        message: format!(
                            "unused parameter `{pn}` in method `{}` (prefix with `_` to silence)",
                            m.name
                        ),
                    });
                }
            }
            vet_block(&m.body, file, &result_fns, &mut warnings);
        }
    }
    for t in &prog.tests {
        vet_block(&t.body, file, &result_fns, &mut warnings);
    }
    for b in &prog.benches {
        vet_block(&b.body, file, &result_fns, &mut warnings);
    }
    warnings.sort_by_key(|w| (w.line, w.code));
    warnings
}

fn vet_block(block: &GBlock, file: &str, result_fns: &HashSet<&str>, out: &mut Vec<VetWarning>) {
    let mut declared: Vec<(String, usize, usize)> = Vec::new();
    let mut terminated = false;

    for (idx, s) in block.stmts.iter().enumerate() {
        if terminated {
            out.push(VetWarning {
                file: file.to_string(),
                line: s.line,
                code: "W-VET-003",
                message: "unreachable statement after `return`, `break`, or `continue`".into(),
            });
            break;
        }
        match &s.kind {
            GStmtKind::Let { name, init, .. } => {
                if !name.starts_with('_') {
                    declared.push((name.clone(), s.line, idx));
                }
                vet_expr(init, file, result_fns, out);
            }
            GStmtKind::Assign { value, .. } => vet_expr(value, file, result_fns, out),
            GStmtKind::Expr(e) => {
                if is_result_expr(e, result_fns) {
                    out.push(VetWarning {
                        file: file.to_string(),
                        line: s.line,
                        code: "W-VET-004",
                        message: "unused `Result` value; handle or bind to `_` explicitly".into(),
                    });
                }
                vet_expr(e, file, result_fns, out);
            }
            GStmtKind::Return(opt) => {
                if let Some(e) = opt {
                    vet_expr(e, file, result_fns, out);
                }
                terminated = true;
            }
            GStmtKind::Break | GStmtKind::Continue => terminated = true,
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                vet_expr(cond, file, result_fns, out);
                vet_block(then_branch, file, result_fns, out);
                if let Some(eb) = else_branch {
                    vet_block(eb, file, result_fns, out);
                }
            }
            GStmtKind::ForRange {
                start, end, body, ..
            } => {
                vet_expr(start, file, result_fns, out);
                vet_expr(end, file, result_fns, out);
                vet_block(body, file, result_fns, out);
            }
            GStmtKind::While { cond, body } => {
                vet_expr(cond, file, result_fns, out);
                vet_block(body, file, result_fns, out);
            }
            GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
                vet_block(b, file, result_fns, out)
            }
            GStmtKind::Select { arms } => {
                if arms.len() == 1 && matches!(arms[0], GSelectArm::Recv { .. }) {
                    out.push(VetWarning {
                        file: file.to_string(), line: s.line, code: "W-VET-005",
                        message: "single-arm `select` without `timeout` or `default`; prefer direct `.recv()`".into(),
                    });
                }
                for arm in arms {
                    match arm {
                        GSelectArm::Recv { chan, body, .. } => {
                            vet_expr(chan, file, result_fns, out);
                            vet_block(body, file, result_fns, out);
                        }
                        GSelectArm::Timeout { ms, body, .. } => {
                            vet_expr(ms, file, result_fns, out);
                            vet_block(body, file, result_fns, out);
                        }
                        GSelectArm::Default { body, .. } => vet_block(body, file, result_fns, out),
                    }
                }
            }
            GStmtKind::Assert { cond } => vet_expr(cond, file, result_fns, out),
            GStmtKind::AssertEq { left, right } => {
                vet_expr(left, file, result_fns, out);
                vet_expr(right, file, result_fns, out);
            }
            GStmtKind::Println(e) => vet_expr(e, file, result_fns, out),
        }
    }
    if let Some(tail) = &block.tail {
        if terminated {
            out.push(VetWarning {
                file: file.to_string(),
                line: tail.line,
                code: "W-VET-003",
                message: "unreachable tail expression after `return`, `break`, or `continue`"
                    .into(),
            });
        } else {
            vet_expr(tail, file, result_fns, out);
        }
    }
    let mut later_reads: HashMap<usize, HashSet<String>> = HashMap::new();
    for (name, line, decl_idx) in declared {
        let reads = later_reads.entry(decl_idx).or_insert_with(|| {
            let mut s = HashSet::new();
            for st in block.stmts.iter().skip(decl_idx + 1) {
                collect_reads_stmt(st, &mut s);
            }
            if let Some(t) = &block.tail {
                collect_reads_expr(t, &mut s);
            }
            s
        });
        if !reads.contains(&name) {
            out.push(VetWarning {
                file: file.to_string(),
                line,
                code: "W-VET-001",
                message: format!("unused local variable `{name}` (prefix with `_` to silence)"),
            });
        }
    }
}

fn is_result_expr(e: &GExpr, result_fns: &HashSet<&str>) -> bool {
    match &e.kind {
        GExprKind::OkVal(_) | GExprKind::ErrVal(_) => true,
        GExprKind::Call { callee, .. } => result_fns.contains(callee.as_str()),
        GExprKind::StdCall { module, func, .. } => crate::stdlib::lookup_std_fn(module, func)
            .is_some_and(|sig| matches!(sig.ret, GType::Result(_, _))),
        _ => false,
    }
}

fn vet_expr(e: &GExpr, file: &str, result_fns: &HashSet<&str>, out: &mut Vec<VetWarning>) {
    match &e.kind {
        GExprKind::Block(b) => vet_block(b, file, result_fns, out),
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            vet_expr(cond, file, result_fns, out);
            vet_block(then_branch, file, result_fns, out);
            if let Some(eb) = else_branch {
                vet_block(eb, file, result_fns, out);
            }
        }
        GExprKind::Match { scrutinee, arms } => {
            vet_expr(scrutinee, file, result_fns, out);
            for a in arms {
                vet_expr(&a.body, file, result_fns, out);
            }
        }
        _ => {}
    }
}

fn collect_reads_block(block: &GBlock, out: &mut HashSet<String>) {
    for s in &block.stmts {
        collect_reads_stmt(s, out);
    }
    if let Some(t) = &block.tail {
        collect_reads_expr(t, out);
    }
}

fn collect_reads_stmt(s: &GStmt, out: &mut HashSet<String>) {
    match &s.kind {
        GStmtKind::Let { init, .. } => collect_reads_expr(init, out),
        GStmtKind::Assign { target, value, .. } => {
            out.insert(target.clone());
            collect_reads_expr(value, out);
        }
        GStmtKind::Expr(e) => collect_reads_expr(e, out),
        GStmtKind::Println(e) => collect_reads_expr(e, out),
        GStmtKind::Return(opt) => {
            if let Some(e) = opt {
                collect_reads_expr(e, out);
            }
        }
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_reads_expr(cond, out);
            collect_reads_block(then_branch, out);
            if let Some(eb) = else_branch {
                collect_reads_block(eb, out);
            }
        }
        GStmtKind::ForRange {
            start, end, body, ..
        } => {
            collect_reads_expr(start, out);
            collect_reads_expr(end, out);
            collect_reads_block(body, out);
        }
        GStmtKind::While { cond, body } => {
            collect_reads_expr(cond, out);
            collect_reads_block(body, out);
        }
        GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
            collect_reads_block(b, out)
        }
        GStmtKind::Select { arms } => {
            for arm in arms {
                match arm {
                    GSelectArm::Recv { chan, body, .. } => {
                        collect_reads_expr(chan, out);
                        collect_reads_block(body, out);
                    }
                    GSelectArm::Timeout { ms, body, .. } => {
                        collect_reads_expr(ms, out);
                        collect_reads_block(body, out);
                    }
                    GSelectArm::Default { body, .. } => collect_reads_block(body, out),
                }
            }
        }
        GStmtKind::Assert { cond } => collect_reads_expr(cond, out),
        GStmtKind::AssertEq { left, right } => {
            collect_reads_expr(left, out);
            collect_reads_expr(right, out);
        }
        GStmtKind::Break | GStmtKind::Continue => {}
    }
}

fn collect_reads_expr(e: &GExpr, out: &mut HashSet<String>) {
    match &e.kind {
        GExprKind::Var(n) => {
            out.insert(n.clone());
        }
        GExprKind::FieldAccess { base, .. }
        | GExprKind::UnaryNot(base)
        | GExprKind::UnaryNeg(base)
        | GExprKind::Cast { expr: base, .. }
        | GExprKind::VecWithCapacity(_, base)
        | GExprKind::BytesWithCapacity(base)
        | GExprKind::ChanNew(_, base)
        | GExprKind::AtomicU64New(base)
        | GExprKind::SomeVal(base)
        | GExprKind::OkVal(base)
        | GExprKind::ErrVal(base) => collect_reads_expr(base, out),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => {
            collect_reads_expr(left, out);
            collect_reads_expr(right, out);
        }
        GExprKind::Tuple(es)
        | GExprKind::Call { args: es, .. }
        | GExprKind::StdCall { args: es, .. } => {
            for x in es {
                collect_reads_expr(x, out);
            }
        }
        GExprKind::StructLit { fields, .. } => {
            for (_, x) in fields {
                collect_reads_expr(x, out);
            }
        }
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => {}
            GEnumLitPayload::Tuple(es) => {
                for x in es {
                    collect_reads_expr(x, out);
                }
            }
            GEnumLitPayload::Struct(fs) => {
                for (_, x) in fs {
                    collect_reads_expr(x, out);
                }
            }
        },
        GExprKind::Match { scrutinee, arms } => {
            collect_reads_expr(scrutinee, out);
            for a in arms {
                collect_reads_expr(&a.body, out);
            }
        }
        GExprKind::Block(b) => collect_reads_block(b, out),
        GExprKind::MethodCall { recv, args, .. } => {
            collect_reads_expr(recv, out);
            for a in args {
                collect_reads_expr(a, out);
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_reads_expr(cond, out);
            collect_reads_block(then_branch, out);
            if let Some(eb) = else_branch {
                collect_reads_block(eb, out);
            }
        }
        _ => {}
    }
}
