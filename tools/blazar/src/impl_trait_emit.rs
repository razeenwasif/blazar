//! Phase 3a safe Rust emitter for `impl Trait` via closures and general inline `impl Trait { ... }`.
//!
//! Emits `#![forbid(unsafe_code)]`-clean Rust 2024 with zero implicit heap allocation:
//! - User traits lower to `pub trait Name { ... }`
//! - Inline `impl Trait { ... }` lowers to private stack-allocated `struct __BlzAnonN<'a> { ... }`
//!   (omitting `'a` when all captures are `move` / owned so return-position `impl Trait` is `'static`)
//! - Argument- and return-position `impl Fn/FnMut/FnOnce/Trait` lower directly to Rust `impl Trait`

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use super::*;
use crate::impl_trait::*;

pub(super) fn emit(program: &Program) -> String {
    if program.impl_traits.is_empty() {
        return String::new();
    }
    let mut out = String::new();

    // 1. Emit user-defined traits
    for tr in &program.impl_traits.traits {
        emit_trait(&mut out, tr);
    }

    // 2. Collect and emit private stack-allocated anonymous structs for all InlineImpl sites
    let mut anon_sites = Vec::new();
    for f in &program.impl_traits.functions {
        collect_inline_impls_block(&f.body, &mut anon_sites);
    }
    for (site_id, trait_name, methods) in &anon_sites {
        emit_anon_struct(
            &mut out,
            *site_id,
            trait_name,
            methods,
            &program.impl_traits,
        );
    }

    // 3. Emit functions
    for f in &program.impl_traits.functions {
        emit_fn(&mut out, f, &program.impl_traits);
    }

    out
}

fn emit_trait(out: &mut String, tr: &ItTraitDef) {
    let _ = writeln!(out, "pub trait {} {{", tr.name);
    for m in &tr.methods {
        let _ = write!(out, "    fn {}(", m.name);
        emit_self_mode(out, m.self_mode);
        for (pname, pty) in &m.params {
            let _ = write!(out, ", {pname}: ");
            emit_type(out, pty);
        }
        out.push(')');
        if m.ret != ItType::Unit {
            out.push_str(" -> ");
            emit_type(out, &m.ret);
        }
        out.push_str(";\n");
    }
    out.push_str("}\n\n");
}

fn emit_self_mode(out: &mut String, mode: SelfMode) {
    match mode {
        SelfMode::Ref => out.push_str("&self"),
        SelfMode::MutRef => out.push_str("&mut self"),
        SelfMode::Consume => out.push_str("self"),
    }
}

fn emit_type(out: &mut String, ty: &ItType) {
    match ty {
        ItType::Unit => out.push_str("()"),
        ItType::U64 => out.push_str("u64"),
        ItType::I64 => out.push_str("i64"),
        ItType::Bool => out.push_str("bool"),
        ItType::Str => out.push_str("&str"),
        ItType::String => out.push_str("String"),
        ItType::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_type(out, e);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        ItType::Linear(name) => out.push_str(name),
        ItType::ImplTrait(bound) => {
            out.push_str("impl ");
            match bound {
                ItBound::Fn { kind, params, ret } => {
                    out.push_str(kind.rust_name());
                    out.push('(');
                    for (i, p) in params.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        emit_type(out, p);
                    }
                    out.push(')');
                    if **ret != ItType::Unit {
                        out.push_str(" -> ");
                        emit_type(out, ret);
                    }
                }
                ItBound::Named(name) => out.push_str(name),
            }
        }
    }
}

fn emit_anon_struct(
    out: &mut String,
    site_id: usize,
    trait_name: &str,
    methods: &[InlineMethod],
    prog: &ImplTraitProgram,
) {
    let captures = prog
        .resolved_captures
        .get(&site_id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let has_lifetime = captures.iter().any(|c| {
        matches!(c.mode, CaptureMode::SharedRef | CaptureMode::MutRef) || type_has_str(&c.ty)
    });

    // Generic type parameters for any captured `impl Trait` values
    let mut generic_params: Vec<(String, ItBound)> = Vec::new();
    let mut cap_generic: HashMap<usize, String> = HashMap::new();
    for (idx, cap) in captures.iter().enumerate() {
        if let ItType::ImplTrait(bound) = &cap.ty {
            let gp = format!("T{}", generic_params.len());
            generic_params.push((gp.clone(), bound.clone()));
            cap_generic.insert(idx, gp);
        }
    }

    let mut decl_generics = Vec::new();
    let mut impl_generics = Vec::new();
    let mut ty_args = Vec::new();
    if has_lifetime {
        decl_generics.push("'a".to_string());
        impl_generics.push("'a".to_string());
        ty_args.push("'a".to_string());
    }
    for (gp, bound) in &generic_params {
        decl_generics.push(gp.clone());
        ty_args.push(gp.clone());
        let mut bstr = format!("{gp}: ");
        emit_bound(&mut bstr, bound);
        impl_generics.push(bstr);
    }

    let decl_g = if decl_generics.is_empty() {
        String::new()
    } else {
        format!("<{}>", decl_generics.join(", "))
    };
    let impl_g = if impl_generics.is_empty() {
        String::new()
    } else {
        format!("<{}>", impl_generics.join(", "))
    };
    let ty_g = if ty_args.is_empty() {
        String::new()
    } else {
        format!("<{}>", ty_args.join(", "))
    };

    let _ = writeln!(out, "struct __BlzAnon{site_id}{decl_g} {{");
    for (idx, cap) in captures.iter().enumerate() {
        let _ = write!(out, "    {}: ", cap.name);
        match cap.mode {
            CaptureMode::SharedRef => {
                out.push_str("&'a ");
                if let Some(gp) = cap_generic.get(&idx) {
                    out.push_str(gp);
                } else {
                    emit_field_type(out, &cap.ty);
                }
            }
            CaptureMode::MutRef => {
                out.push_str("&'a mut ");
                if let Some(gp) = cap_generic.get(&idx) {
                    out.push_str(gp);
                } else {
                    emit_field_type(out, &cap.ty);
                }
            }
            CaptureMode::Move => {
                if let Some(gp) = cap_generic.get(&idx) {
                    out.push_str(gp);
                } else {
                    emit_field_type(out, &cap.ty);
                }
            }
        }
        out.push_str(",\n");
    }
    out.push_str("}\n");

    let _ = writeln!(
        out,
        "impl{impl_g} {trait_name} for __BlzAnon{site_id}{ty_g} {{"
    );
    let cap_map: HashMap<String, CaptureMode> =
        captures.iter().map(|c| (c.name.clone(), c.mode)).collect();
    for m in methods {
        let _ = write!(
            out,
            "    #[allow(unused_mut, unused_parens)]\n    fn {}(",
            m.name
        );
        emit_self_mode(out, m.self_mode);
        for (pname, pty) in &m.params {
            let _ = write!(out, ", {pname}: ");
            emit_type(out, pty);
        }
        out.push(')');
        if m.ret != ItType::Unit {
            out.push_str(" -> ");
            emit_type(out, &m.ret);
        }
        out.push_str(" {\n");
        let mut shadowed: HashSet<String> = m.params.iter().map(|(n, _)| n.clone()).collect();
        emit_block_inner(out, &m.body, prog, Some(&cap_map), &mut shadowed, 2);
        out.push_str("    }\n");
    }
    out.push_str("}\n\n");
}

fn type_has_str(ty: &ItType) -> bool {
    match ty {
        ItType::Str => true,
        ItType::Tuple(elems) => elems.iter().any(type_has_str),
        _ => false,
    }
}

fn emit_field_type(out: &mut String, ty: &ItType) {
    match ty {
        ItType::Str => out.push_str("&'a str"),
        ItType::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_field_type(out, e);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        _ => emit_type(out, ty),
    }
}

fn emit_bound(out: &mut String, bound: &ItBound) {
    match bound {
        ItBound::Fn { kind, params, ret } => {
            out.push_str(kind.rust_name());
            out.push('(');
            for (i, p) in params.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_type(out, p);
            }
            out.push(')');
            if **ret != ItType::Unit {
                out.push_str(" -> ");
                emit_type(out, ret);
            }
        }
        ItBound::Named(name) => out.push_str(name),
    }
}

fn emit_fn(out: &mut String, f: &ItFn, prog: &ImplTraitProgram) {
    let mut_set: HashSet<&str> = prog
        .mut_params
        .get(&f.name)
        .map(|v| v.iter().map(String::as_str).collect())
        .unwrap_or_default();

    out.push_str("#[allow(unused_mut, unused_parens)]\n");
    if f.public {
        out.push_str("pub ");
    }
    let _ = write!(out, "fn {}(", f.name);
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if p.mutable || mut_set.contains(p.name.as_str()) {
            out.push_str("mut ");
        }
        let _ = write!(out, "{}: ", p.name);
        emit_type(out, &p.ty);
    }
    out.push(')');
    if f.ret != ItType::Unit {
        out.push_str(" -> ");
        emit_type(out, &f.ret);
    }
    out.push_str(" {\n");
    let mut shadowed = HashSet::new();
    emit_block_inner(out, &f.body, prog, None, &mut shadowed, 1);
    out.push_str("}\n\n");
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("    ");
    }
}

fn emit_block_inner(
    out: &mut String,
    block: &ItBlock,
    prog: &ImplTraitProgram,
    caps: Option<&HashMap<String, CaptureMode>>,
    shadowed: &mut HashSet<String>,
    depth: usize,
) {
    let mut local_shadowed = shadowed.clone();
    for stmt in &block.stmts {
        emit_stmt(out, stmt, prog, caps, &mut local_shadowed, depth);
    }
    if let Some(tail) = &block.tail {
        indent(out, depth);
        emit_expr(out, tail, prog, caps, &local_shadowed);
        out.push('\n');
    }
}

fn emit_stmt(
    out: &mut String,
    stmt: &ItStmt,
    prog: &ImplTraitProgram,
    caps: Option<&HashMap<String, CaptureMode>>,
    shadowed: &mut HashSet<String>,
    depth: usize,
) {
    match &stmt.kind {
        ItStmtKind::Let {
            mutable,
            name,
            ty,
            init,
        } => {
            indent(out, depth);
            out.push_str("let ");
            if *mutable {
                out.push_str("mut ");
            }
            out.push_str(name);
            if let Some(t) = ty
                && !matches!(t, ItType::ImplTrait(_))
            {
                out.push_str(": ");
                emit_type(out, t);
            }
            out.push_str(" = ");
            emit_expr(out, init, prog, caps, shadowed);
            out.push_str(";\n");
            shadowed.insert(name.clone());
        }
        ItStmtKind::Assign { target, op, value } => {
            indent(out, depth);
            if let Some(mode) = capture_lookup(target, caps, shadowed) {
                match mode {
                    CaptureMode::MutRef | CaptureMode::SharedRef => {
                        let _ = write!(out, "*self.{target}");
                    }
                    CaptureMode::Move => {
                        let _ = write!(out, "self.{target}");
                    }
                }
            } else {
                out.push_str(target);
            }
            match op {
                AssignOp::Set => out.push_str(" = "),
                AssignOp::AddAssign => out.push_str(" += "),
                AssignOp::SubAssign => out.push_str(" -= "),
            }
            emit_expr(out, value, prog, caps, shadowed);
            out.push_str(";\n");
        }
        ItStmtKind::Expr(e) => {
            indent(out, depth);
            emit_expr(out, e, prog, caps, shadowed);
            out.push_str(";\n");
        }
        ItStmtKind::Return(opt) => {
            indent(out, depth);
            out.push_str("return");
            if let Some(e) = opt {
                out.push(' ');
                emit_expr(out, e, prog, caps, shadowed);
            }
            out.push_str(";\n");
        }
        ItStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            indent(out, depth);
            out.push_str("if ");
            emit_expr(out, cond, prog, caps, shadowed);
            out.push_str(" {\n");
            emit_block_inner(out, then_branch, prog, caps, shadowed, depth + 1);
            indent(out, depth);
            out.push('}');
            if let Some(eb) = else_branch {
                out.push_str(" else {\n");
                emit_block_inner(out, eb, prog, caps, shadowed, depth + 1);
                indent(out, depth);
                out.push('}');
            }
            out.push('\n');
        }
        ItStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            indent(out, depth);
            let _ = write!(out, "for {var} in ");
            emit_expr(out, start, prog, caps, shadowed);
            out.push_str("..");
            emit_expr(out, end, prog, caps, shadowed);
            out.push_str(" {\n");
            let mut loop_shadowed = shadowed.clone();
            loop_shadowed.insert(var.clone());
            emit_block_inner(out, body, prog, caps, &mut loop_shadowed, depth + 1);
            indent(out, depth);
            out.push_str("}\n");
        }
    }
}

fn capture_lookup(
    name: &str,
    caps: Option<&HashMap<String, CaptureMode>>,
    shadowed: &HashSet<String>,
) -> Option<CaptureMode> {
    if shadowed.contains(name) {
        return None;
    }
    caps?.get(name).copied()
}

fn emit_expr(
    out: &mut String,
    expr: &ItExpr,
    prog: &ImplTraitProgram,
    caps: Option<&HashMap<String, CaptureMode>>,
    shadowed: &HashSet<String>,
) {
    match &expr.kind {
        ItExprKind::Int(v) => {
            let _ = write!(out, "{v}");
        }
        ItExprKind::Bool(b) => {
            out.push_str(if *b { "true" } else { "false" });
        }
        ItExprKind::Str(s) => {
            emit_escaped_str(out, s);
        }
        ItExprKind::Unit => out.push_str("()"),
        ItExprKind::Var(name) => {
            if let Some(mode) = capture_lookup(name, caps, shadowed) {
                match mode {
                    CaptureMode::SharedRef | CaptureMode::MutRef => {
                        let _ = write!(out, "(*self.{name})");
                    }
                    CaptureMode::Move => {
                        let _ = write!(out, "self.{name}");
                    }
                }
            } else {
                out.push_str(name);
            }
        }
        ItExprKind::UnaryNot(inner) => {
            out.push('!');
            emit_expr(out, inner, prog, caps, shadowed);
        }
        ItExprKind::BinOp { op, left, right } => {
            out.push('(');
            emit_expr(out, left, prog, caps, shadowed);
            out.push_str(match op {
                BinOp::Add => " + ",
                BinOp::Sub => " - ",
                BinOp::Mul => " * ",
                BinOp::Div => " / ",
                BinOp::Rem => " % ",
                BinOp::BitXor => " ^ ",
                BinOp::Shl => " << ",
                BinOp::Shr => " >> ",
                BinOp::Eq => " == ",
                BinOp::Ne => " != ",
                BinOp::Lt => " < ",
                BinOp::Le => " <= ",
                BinOp::Gt => " > ",
                BinOp::Ge => " >= ",
                BinOp::And => " && ",
                BinOp::Or => " || ",
            });
            emit_expr(out, right, prog, caps, shadowed);
            out.push(')');
        }
        ItExprKind::StringNew => out.push_str("String::new()"),
        ItExprKind::StringFrom(s) => {
            out.push_str("String::from(");
            emit_escaped_str(out, s);
            out.push(')');
        }
        ItExprKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, e, prog, caps, shadowed);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        ItExprKind::LinearNew { ty, ctor, arg } => {
            let _ = write!(out, "{ty}::{ctor}(");
            emit_expr(out, arg, prog, caps, shadowed);
            out.push(')');
        }
        ItExprKind::Call { callee, args } => {
            if let Some(mode) = capture_lookup(callee, caps, shadowed) {
                match mode {
                    CaptureMode::SharedRef | CaptureMode::MutRef | CaptureMode::Move => {
                        let _ = write!(out, "(self.{callee})(");
                    }
                }
            } else {
                let _ = write!(out, "{callee}(");
            }
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a, prog, caps, shadowed);
            }
            out.push(')');
        }
        ItExprKind::MethodCall { recv, method, args } => {
            if capture_lookup(recv, caps, shadowed).is_some() {
                let _ = write!(out, "self.{recv}.{method}(");
            } else {
                let _ = write!(out, "{recv}.{method}(");
            }
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a, prog, caps, shadowed);
            }
            out.push(')');
            if method == "len"
                && args.is_empty()
                && prog.string_len_calls.contains(&(expr.line, recv.clone()))
            {
                out.push_str(" as u64");
            }
        }
        ItExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            out.push_str("if ");
            emit_expr(out, cond, prog, caps, shadowed);
            out.push_str(" {\n");
            let mut s1 = shadowed.clone();
            emit_block_inner(out, then_branch, prog, caps, &mut s1, 2);
            out.push_str("    }");
            if let Some(eb) = else_branch {
                out.push_str(" else {\n");
                let mut s2 = shadowed.clone();
                emit_block_inner(out, eb, prog, caps, &mut s2, 2);
                out.push_str("    }");
            }
        }
        ItExprKind::Closure {
            site_id,
            is_move,
            params,
            ret,
            body,
        } => {
            let resolved = prog.resolved_closures.get(site_id);
            let use_move = resolved.map(|r| r.is_move).unwrap_or(*is_move);
            if use_move {
                out.push_str("move ");
            }
            out.push('|');
            if let Some(sig) = resolved {
                for (i, (pname, pty)) in sig.params.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    let _ = write!(out, "{pname}: ");
                    emit_type(out, pty);
                }
            } else {
                for (i, (pname, pty)) in params.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(pname);
                    if let Some(t) = pty {
                        out.push_str(": ");
                        emit_type(out, t);
                    }
                }
            }
            out.push('|');
            let ret_ty = resolved.map(|r| &r.ret).or(ret.as_ref());
            if let Some(rt) = ret_ty
                && *rt != ItType::Unit
            {
                out.push_str(" -> ");
                emit_type(out, rt);
            }
            out.push_str(" {\n");
            let mut inner_shadowed = shadowed.clone();
            for (pname, _) in params {
                inner_shadowed.insert(pname.clone());
            }
            emit_block_inner(out, body, prog, caps, &mut inner_shadowed, 2);
            out.push_str("    }");
        }
        ItExprKind::InlineImpl { site_id, .. } => {
            let captures = prog
                .resolved_captures
                .get(site_id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let _ = write!(out, "__BlzAnon{site_id} {{ ");
            for (i, cap) in captures.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{}: ", cap.name);
                let outer_cap = capture_lookup(&cap.name, caps, shadowed);
                match cap.mode {
                    CaptureMode::SharedRef => match outer_cap {
                        Some(CaptureMode::SharedRef | CaptureMode::MutRef) => {
                            let _ = write!(out, "&(*self.{})", cap.name);
                        }
                        Some(CaptureMode::Move) => {
                            let _ = write!(out, "&self.{}", cap.name);
                        }
                        None => {
                            let _ = write!(out, "&{}", cap.name);
                        }
                    },
                    CaptureMode::MutRef => match outer_cap {
                        Some(CaptureMode::MutRef) => {
                            let _ = write!(out, "&mut (*self.{})", cap.name);
                        }
                        Some(CaptureMode::Move) => {
                            let _ = write!(out, "&mut self.{}", cap.name);
                        }
                        _ => {
                            let _ = write!(out, "&mut {}", cap.name);
                        }
                    },
                    CaptureMode::Move => match outer_cap {
                        Some(CaptureMode::SharedRef | CaptureMode::MutRef) => {
                            let _ = write!(out, "(*self.{})", cap.name);
                        }
                        Some(CaptureMode::Move) => {
                            let _ = write!(out, "self.{}", cap.name);
                        }
                        None => {
                            out.push_str(&cap.name);
                        }
                    },
                }
            }
            out.push_str(" }");
        }
    }
}

fn emit_escaped_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\0' => out.push_str("\\0"),
            other => out.push(other),
        }
    }
    out.push('"');
}

fn collect_inline_impls_block<'a>(
    block: &'a ItBlock,
    out: &mut Vec<(usize, &'a str, &'a [InlineMethod])>,
) {
    for stmt in &block.stmts {
        match &stmt.kind {
            ItStmtKind::Let { init, .. } => collect_inline_impls_expr(init, out),
            ItStmtKind::Assign { value, .. } => collect_inline_impls_expr(value, out),
            ItStmtKind::Expr(e) => collect_inline_impls_expr(e, out),
            ItStmtKind::Return(Some(e)) => collect_inline_impls_expr(e, out),
            ItStmtKind::Return(None) => {}
            ItStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                collect_inline_impls_expr(cond, out);
                collect_inline_impls_block(then_branch, out);
                if let Some(eb) = else_branch {
                    collect_inline_impls_block(eb, out);
                }
            }
            ItStmtKind::ForRange {
                start, end, body, ..
            } => {
                collect_inline_impls_expr(start, out);
                collect_inline_impls_expr(end, out);
                collect_inline_impls_block(body, out);
            }
        }
    }
    if let Some(tail) = &block.tail {
        collect_inline_impls_expr(tail, out);
    }
}

fn collect_inline_impls_expr<'a>(
    expr: &'a ItExpr,
    out: &mut Vec<(usize, &'a str, &'a [InlineMethod])>,
) {
    match &expr.kind {
        ItExprKind::UnaryNot(e) | ItExprKind::LinearNew { arg: e, .. } => {
            collect_inline_impls_expr(e, out);
        }
        ItExprKind::BinOp { left, right, .. } => {
            collect_inline_impls_expr(left, out);
            collect_inline_impls_expr(right, out);
        }
        ItExprKind::Tuple(elems) => {
            for e in elems {
                collect_inline_impls_expr(e, out);
            }
        }
        ItExprKind::Call { args, .. } | ItExprKind::MethodCall { args, .. } => {
            for a in args {
                collect_inline_impls_expr(a, out);
            }
        }
        ItExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_inline_impls_expr(cond, out);
            collect_inline_impls_block(then_branch, out);
            if let Some(eb) = else_branch {
                collect_inline_impls_block(eb, out);
            }
        }
        ItExprKind::Closure { body, .. } => {
            collect_inline_impls_block(body, out);
        }
        ItExprKind::InlineImpl {
            site_id,
            trait_name,
            methods,
            ..
        } => {
            out.push((*site_id, trait_name.as_str(), methods.as_slice()));
            for m in methods {
                collect_inline_impls_block(&m.body, out);
            }
        }
        ItExprKind::Int(_)
        | ItExprKind::Bool(_)
        | ItExprKind::Str(_)
        | ItExprKind::Unit
        | ItExprKind::Var(_)
        | ItExprKind::StringNew
        | ItExprKind::StringFrom(_) => {}
    }
}
