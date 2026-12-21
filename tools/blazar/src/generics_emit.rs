//! Phase 3b monomorphized safe Rust emitter.
//!
//! Emits 100% concrete, zero-generic, zero-`dyn`, `#![forbid(unsafe_code)]` Rust 2024
//! directly from `GenericsProgram::mono`, using qualified `<Target as Trait>::method`
//! dispatch to guarantee zero method ambiguity.

use std::fmt::Write as _;

use super::*;
use crate::generics::*;
use crate::impl_trait::{AssignOp, BinOp, SelfMode};

pub(super) fn emit(program: &Program) -> String {
    emit_inner(program, false, false)
}

pub(crate) fn emit_with_tests(program: &Program) -> String {
    emit_inner(program, true, false)
}

pub(crate) fn emit_with_benches(program: &Program) -> String {
    emit_inner(program, false, true)
}

fn emit_inner(program: &Program, include_tests: bool, include_benches: bool) -> String {
    if program.generics.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let (uses_defer, uses_chan, uses_sync_prims, std_mods) =
        scan_mono_features(&program.generics.mono, include_tests, include_benches);
    if uses_defer {
        out.push_str(BLZ_DEFER_RUNTIME);
    }
    if uses_chan {
        out.push_str(BLZ_CHAN_RUNTIME);
    }
    if uses_sync_prims {
        out.push_str(BLZ_SYNC_RUNTIME);
    }
    for m in &std_mods {
        out.push_str(crate::stdlib_emit::emit_std_module(m));
    }

    for tr in &program.generics.traits {
        emit_trait(&mut out, tr);
    }

    for en in &program.generics.mono.enums {
        emit_mono_enum(&mut out, en);
    }

    for st in &program.generics.mono.structs {
        emit_mono_struct(&mut out, st);
    }

    for imp in &program.generics.mono.impls {
        emit_mono_impl(&mut out, imp);
    }

    for f in &program.generics.mono.functions {
        emit_mono_fn(&mut out, f);
    }

    if include_benches {
        for (idx, b) in program.generics.mono.benches.iter().enumerate() {
            let _ = writeln!(out, "pub fn __blz_bench_{idx}() {{");
            emit_gblock(&mut out, &b.body, false, 1);
            out.push_str("}\n\n");
        }
    }
    if include_tests {
        for (idx, t) in program.generics.mono.tests.iter().enumerate() {
            let _ = writeln!(out, "pub fn __blz_test_{idx}() {{");
            emit_gblock(&mut out, &t.body, false, 1);
            out.push_str(
                "}

",
            );
        }
    }

    out
}

fn emit_trait(out: &mut String, tr: &GTraitDef) {
    let _ = writeln!(out, "pub trait {} {{", tr.name);
    for m in &tr.methods {
        let _ = write!(out, "    fn {}(", m.name);
        emit_self_mode(out, m.self_mode, false);
        for (pn, pt) in &m.params {
            let _ = write!(out, ", {pn}: ");
            emit_gtype(out, pt);
        }
        out.push(')');
        if m.ret != GType::Unit {
            out.push_str(" -> ");
            emit_gtype(out, &m.ret);
        }
        out.push_str(";\n");
    }
    out.push_str("}\n\n");
}

fn emit_self_mode(out: &mut String, mode: SelfMode, allow_mut_consume: bool) {
    match mode {
        SelfMode::Ref => out.push_str("&self"),
        SelfMode::MutRef => out.push_str("&mut self"),
        SelfMode::Consume => {
            if allow_mut_consume {
                out.push_str("mut self");
            } else {
                out.push_str("self");
            }
        }
    }
}

fn emit_gtype(out: &mut String, ty: &GType) {
    match ty {
        GType::Unit => out.push_str("()"),
        GType::U64 => out.push_str("u64"),
        GType::I32 => out.push_str("i32"),
        GType::I64 => out.push_str("i64"),
        GType::Bool => out.push_str("bool"),
        GType::Str => out.push_str("&str"),
        GType::String => out.push_str("String"),
        GType::SelfTy => out.push_str("Self"),
        GType::Bytes => out.push_str("Vec<u8>"),
        GType::WaitGroup => out.push_str("__BlzWaitGroup"),
        GType::AtomicU64 => out.push_str("__BlzAtomicU64"),
        GType::Chan(elem) => {
            out.push_str("__BlzChan<");
            emit_gtype(out, elem);
            out.push('>');
        }
        GType::Vec(elem) => {
            out.push_str("Vec<");
            emit_gtype(out, elem);
            out.push('>');
        }
        GType::Option(elem) => {
            out.push_str("Option<");
            emit_gtype(out, elem);
            out.push('>');
        }
        GType::Map(k, v) => {
            out.push_str("::std::collections::BTreeMap<");
            emit_gtype(out, k);
            out.push_str(", ");
            emit_gtype(out, v);
            out.push('>');
        }
        GType::Result(ok, err) => {
            out.push_str("Result<");
            emit_gtype(out, ok);
            out.push_str(", ");
            emit_gtype(out, err);
            out.push('>');
        }
        GType::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_gtype(out, e);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        GType::Named { .. } => out.push_str(&ty.mangle()),
    }
}

fn emit_mono_enum(out: &mut String, en: &MonoEnum) {
    let all_unit = en
        .variants
        .iter()
        .all(|v| matches!(v.kind, MonoVariantKind::Unit));
    if all_unit {
        out.push_str("#[derive(Debug, Clone, Copy, PartialEq, Eq)]\n");
    } else {
        out.push_str("#[derive(Debug, Clone, PartialEq, Eq)]\n");
    }
    if en.public {
        out.push_str("pub ");
    }
    let _ = writeln!(out, "enum {} {{", en.mangled_name);
    for v in &en.variants {
        match &v.kind {
            MonoVariantKind::Unit => {
                let _ = writeln!(out, "    {},", v.name);
            }
            MonoVariantKind::Tuple(tys) => {
                let _ = write!(out, "    {}(", v.name);
                for (i, t) in tys.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    emit_gtype(out, t);
                }
                out.push_str("),\n");
            }
            MonoVariantKind::Struct(fields) => {
                let _ = writeln!(out, "    {} {{", v.name);
                for (fname, fty) in fields {
                    let _ = write!(out, "        {fname}: ");
                    emit_gtype(out, fty);
                    out.push_str(",\n");
                }
                out.push_str("    },\n");
            }
        }
    }
    out.push_str("}\n\n");
}

fn emit_mono_struct(out: &mut String, st: &MonoStruct) {
    out.push_str("#[derive(Debug, Clone, PartialEq, Eq)]\n");
    if st.public {
        out.push_str("pub ");
    }
    let _ = writeln!(out, "struct {} {{", st.mangled_name);
    for (fname, fty) in &st.fields {
        let _ = write!(out, "    pub {fname}: ");
        emit_gtype(out, fty);
        out.push_str(",\n");
    }
    out.push_str("}\n\n");
}

fn emit_mono_impl(out: &mut String, imp: &MonoImpl) {
    let _ = write!(out, "impl {} for ", imp.trait_name);
    emit_gtype(out, &imp.target);
    out.push_str(" {\n");
    for m in &imp.methods {
        let _ = write!(
            out,
            "    #[allow(dead_code, unused_variables, unused_mut, unused_parens, unreachable_code)]\n    fn {}(",
            m.name
        );
        emit_self_mode(out, m.self_mode, true);
        for (pn, pt) in &m.params {
            let _ = write!(out, ", {pn}: ");
            emit_gtype(out, pt);
        }
        out.push(')');
        if m.ret != GType::Unit {
            out.push_str(" -> ");
            emit_gtype(out, &m.ret);
        }
        out.push_str(" {\n");
        let self_is_ref = matches!(m.self_mode, SelfMode::Ref | SelfMode::MutRef);
        emit_gblock(out, &m.body, self_is_ref, 2);
        out.push_str("    }\n");
    }
    out.push_str("}\n\n");
}

fn emit_mono_fn(out: &mut String, f: &MonoFn) {
    out.push_str(
        "#[allow(dead_code, unused_variables, unused_mut, unused_parens, unreachable_code)]\n",
    );
    if f.public {
        out.push_str("pub ");
    }
    let _ = write!(out, "fn {}(", f.mangled_name);
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if p.mutable {
            out.push_str("mut ");
        }
        let _ = write!(out, "{}: ", p.name);
        emit_gtype(out, &p.ty);
    }
    out.push(')');
    if f.ret != GType::Unit {
        out.push_str(" -> ");
        emit_gtype(out, &f.ret);
    }
    out.push_str(" {\n");
    emit_gblock(out, &f.body, false, 1);
    out.push_str("}\n\n");
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("    ");
    }
}

fn emit_gblock(out: &mut String, block: &GBlock, self_is_ref: bool, depth: usize) {
    for s in &block.stmts {
        emit_gstmt(out, s, self_is_ref, depth);
    }
    if let Some(tail) = &block.tail {
        indent(out, depth);
        emit_gexpr(out, tail, self_is_ref);
        out.push('\n');
    }
}

fn emit_gstmt(out: &mut String, stmt: &GStmt, self_is_ref: bool, depth: usize) {
    match &stmt.kind {
        GStmtKind::Let {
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
            if let Some(t) = ty {
                out.push_str(": ");
                emit_gtype(out, t);
            }
            out.push_str(" = ");
            emit_gexpr(out, init, self_is_ref);
            out.push_str(";\n");
        }
        GStmtKind::Assign {
            target,
            field,
            op,
            value,
        } => {
            indent(out, depth);
            if target == "self" && field.is_none() && self_is_ref {
                out.push_str("*self");
            } else {
                out.push_str(target);
                if let Some(f) = field {
                    let _ = write!(out, ".{f}");
                }
            }
            match op {
                AssignOp::Set => out.push_str(" = "),
                AssignOp::AddAssign => out.push_str(" += "),
                AssignOp::SubAssign => out.push_str(" -= "),
            }
            emit_gexpr(out, value, self_is_ref);
            out.push_str(";\n");
        }
        GStmtKind::Expr(e) => {
            indent(out, depth);
            emit_gexpr(out, e, self_is_ref);
            out.push_str(";\n");
        }
        GStmtKind::Return(opt) => {
            indent(out, depth);
            out.push_str("return");
            if let Some(e) = opt {
                out.push(' ');
                emit_gexpr(out, e, self_is_ref);
            }
            out.push_str(";\n");
        }
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            indent(out, depth);
            out.push_str("if ");
            emit_gexpr(out, cond, self_is_ref);
            out.push_str(" {\n");
            emit_gblock(out, then_branch, self_is_ref, depth + 1);
            indent(out, depth);
            out.push('}');
            if let Some(eb) = else_branch {
                out.push_str(" else {\n");
                emit_gblock(out, eb, self_is_ref, depth + 1);
                indent(out, depth);
                out.push('}');
            }
            out.push('\n');
        }
        GStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            indent(out, depth);
            let _ = write!(out, "for {var} in ");
            emit_gexpr(out, start, self_is_ref);
            out.push_str("..");
            emit_gexpr(out, end, self_is_ref);
            out.push_str(" {\n");
            emit_gblock(out, body, self_is_ref, depth + 1);
            indent(out, depth);
            out.push_str("}\n");
        }
        GStmtKind::While { cond, body } => {
            indent(out, depth);
            out.push_str("while ");
            emit_gexpr(out, cond, self_is_ref);
            out.push_str(" {\n");
            emit_gblock(out, body, self_is_ref, depth + 1);
            indent(out, depth);
            out.push_str("}\n");
        }
        GStmtKind::Break => {
            indent(out, depth);
            out.push_str("break;\n");
        }
        GStmtKind::Continue => {
            indent(out, depth);
            out.push_str("continue;\n");
        }
        GStmtKind::Defer(body) => {
            indent(out, depth);
            out.push_str("let __blz_defer_guard = __BlzDefer::new(|| {\n");
            emit_gblock(out, body, self_is_ref, depth + 1);
            indent(out, depth);
            out.push_str("});\n");
        }
        GStmtKind::Scope(body) => {
            indent(out, depth);
            out.push_str("::std::thread::scope(|__blz_scope| {\n");
            emit_gblock(out, body, self_is_ref, depth + 1);
            indent(out, depth);
            out.push_str("});\n");
        }
        GStmtKind::Spawn { body, captures } => {
            indent(out, depth);
            out.push_str("{\n");
            for (cname, _) in captures {
                indent(out, depth + 1);
                let _ = writeln!(out, "let {cname} = {cname}.clone();");
            }
            indent(out, depth + 1);
            out.push_str("__blz_scope.spawn(move || {\n");
            emit_gblock(out, body, self_is_ref, depth + 2);
            indent(out, depth + 1);
            out.push_str("});\n");
            indent(out, depth);
            out.push_str("}\n");
        }
        GStmtKind::Select { arms } => {
            emit_select_stmt(out, arms, self_is_ref, depth);
        }
        GStmtKind::Assert { cond } => {
            indent(out, depth);
            out.push_str("assert!(");
            emit_gexpr(out, cond, self_is_ref);
            out.push_str(");\n");
        }
        GStmtKind::AssertEq { left, right } => {
            indent(out, depth);
            out.push_str("assert_eq!(");
            emit_gexpr(out, left, self_is_ref);
            out.push_str(", ");
            emit_gexpr(out, right, self_is_ref);
            out.push_str(");\n");
        }
        GStmtKind::Println(e) => {
            indent(out, depth);
            out.push_str("println!(\"{:?}\", ");
            emit_gexpr(out, e, self_is_ref);
            out.push_str(");\n");
        }
    }
}

fn emit_gexpr(out: &mut String, expr: &GExpr, self_is_ref: bool) {
    match &expr.kind {
        GExprKind::Int(v) => {
            let _ = write!(out, "{v}_u64");
        }
        GExprKind::TypedInt { value, ty } => match ty {
            GType::I32 => {
                if *value == i128::from(i32::MIN) {
                    out.push_str("i32::MIN");
                } else if *value < 0 {
                    let _ = write!(out, "({value}_i32)");
                } else {
                    let _ = write!(out, "{value}_i32");
                }
            }
            GType::I64 => {
                if *value == i128::from(i64::MIN) {
                    out.push_str("i64::MIN");
                } else if *value < 0 {
                    let _ = write!(out, "({value}_i64)");
                } else {
                    let _ = write!(out, "{value}_i64");
                }
            }
            _ => {
                let _ = write!(out, "{value}_u64");
            }
        },
        GExprKind::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        GExprKind::Str(s) => emit_str(out, s),
        GExprKind::Unit => out.push_str("()"),
        GExprKind::Var(n) => out.push_str(n),
        GExprKind::SelfVal => {
            if self_is_ref {
                out.push_str("(*self)");
            } else {
                out.push_str("self");
            }
        }
        GExprKind::FieldAccess { base, field } => {
            emit_gexpr(out, base, false);
            let _ = write!(out, ".{field}");
        }
        GExprKind::UnaryNot(inner) => {
            out.push_str("!(");
            emit_gexpr(out, inner, self_is_ref);
            out.push(')');
        }
        GExprKind::UnaryNeg(inner) => {
            out.push_str("(-(");
            emit_gexpr(out, inner, self_is_ref);
            out.push_str("))");
        }
        GExprKind::Cast {
            expr: inner,
            target,
        } => {
            out.push_str("((");
            emit_gexpr(out, inner, self_is_ref);
            out.push_str(") as ");
            emit_gtype(out, target);
            out.push(')');
        }
        GExprKind::BinOp { op, left, right } => {
            out.push('(');
            emit_gexpr(out, left, self_is_ref);
            out.push_str(match op {
                BinOp::Add => " + ",
                BinOp::Sub => " - ",
                BinOp::Mul => " * ",
                BinOp::Eq => " == ",
                BinOp::Ne => " != ",
                BinOp::Lt => " < ",
                BinOp::Le => " <= ",
                BinOp::Gt => " > ",
                BinOp::Ge => " >= ",
                BinOp::And => " && ",
                BinOp::Or => " || ",
            });
            emit_gexpr(out, right, self_is_ref);
            out.push(')');
        }
        GExprKind::StringNew => out.push_str("String::new()"),
        GExprKind::StringFrom(s) => {
            out.push_str("String::from(");
            emit_str(out, s);
            out.push(')');
        }
        GExprKind::VecNew(opt_t) => {
            if let Some(ty) = opt_t {
                out.push_str("Vec::<");
                emit_gtype(out, ty);
                out.push_str(">::new()");
            } else {
                out.push_str("Vec::new()");
            }
        }
        GExprKind::VecWithCapacity(opt_t, cap) => {
            if let Some(ty) = opt_t {
                out.push_str("Vec::<");
                emit_gtype(out, ty);
                out.push_str(">::with_capacity(<usize as TryFrom<u64>>::try_from(");
            } else {
                out.push_str("Vec::with_capacity(<usize as TryFrom<u64>>::try_from(");
            }
            emit_gexpr(out, cap, self_is_ref);
            out.push_str(").expect(\"capacity exceeds usize::MAX\"))");
        }
        GExprKind::MapNew(opt_kv) => {
            if let Some((k, v)) = opt_kv {
                out.push_str("::std::collections::BTreeMap::<");
                emit_gtype(out, k);
                out.push_str(", ");
                emit_gtype(out, v);
                out.push_str(">::new()");
            } else {
                out.push_str("::std::collections::BTreeMap::new()");
            }
        }
        GExprKind::BytesNew => out.push_str("Vec::<u8>::new()"),
        GExprKind::SaturatingRangeCap { start, end, stride } => {
            out.push_str("u64::min(u64::saturating_mul(u64::try_from(i128::from(");
            emit_gexpr(out, end, self_is_ref);
            out.push_str(").saturating_sub(i128::from(");
            emit_gexpr(out, start, self_is_ref);
            let _ = write!(out, "))).unwrap_or(0_u64), {stride}_u64), 1_048_576_u64)");
        }
        GExprKind::WaitGroupNew => out.push_str("__BlzWaitGroup::new()"),
        GExprKind::AtomicU64New(init) => {
            out.push_str("__BlzAtomicU64::new(");
            emit_gexpr(out, init, self_is_ref);
            out.push(')');
        }
        GExprKind::ChanNew(opt_t, cap) => {
            if let Some(ty) = opt_t {
                out.push_str("__BlzChan::<");
                emit_gtype(out, ty);
                out.push_str(">::new(<usize as TryFrom<u64>>::try_from(");
            } else {
                out.push_str("__BlzChan::new(<usize as TryFrom<u64>>::try_from(");
            }
            emit_gexpr(out, cap, self_is_ref);
            out.push_str(").expect(\"channel capacity exceeds usize::MAX\"))");
        }
        GExprKind::BytesWithCapacity(cap) => {
            out.push_str("Vec::<u8>::with_capacity(<usize as TryFrom<u64>>::try_from(");
            emit_gexpr(out, cap, self_is_ref);
            out.push_str(").expect(\"capacity exceeds usize::MAX\"))");
        }
        GExprKind::SomeVal(v) => {
            out.push_str("Some(");
            emit_gexpr(out, v, self_is_ref);
            out.push(')');
        }
        GExprKind::NoneVal(opt_t) => {
            if let Some(ty) = opt_t {
                out.push_str("Option::<");
                emit_gtype(out, ty);
                out.push_str(">::None");
            } else {
                out.push_str("None");
            }
        }
        GExprKind::OkVal(v) => {
            out.push_str("Ok(");
            emit_gexpr(out, v, self_is_ref);
            out.push(')');
        }
        GExprKind::ErrVal(e) => {
            out.push_str("Err(");
            emit_gexpr(out, e, self_is_ref);
            out.push(')');
        }
        GExprKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_gexpr(out, e, self_is_ref);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        GExprKind::StructLit { name, fields, .. } => {
            let _ = write!(out, "{name} {{ ");
            for (i, (fnm, fval)) in fields.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{fnm}: ");
                emit_gexpr(out, fval, self_is_ref);
            }
            out.push_str(" }");
        }
        GExprKind::EnumLit {
            enum_name,
            variant,
            payload,
            ..
        } => {
            let _ = write!(out, "{enum_name}::{variant}");
            match payload {
                GEnumLitPayload::Unit => {}
                GEnumLitPayload::Tuple(args) => {
                    out.push('(');
                    for (i, a) in args.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        emit_gexpr(out, a, self_is_ref);
                    }
                    out.push(')');
                }
                GEnumLitPayload::Struct(fields) => {
                    out.push_str(" { ");
                    for (i, (fnm, fval)) in fields.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        let _ = write!(out, "{fnm}: ");
                        emit_gexpr(out, fval, self_is_ref);
                    }
                    out.push_str(" }");
                }
            }
        }
        GExprKind::Block(blk) => {
            out.push_str("{\n");
            emit_gblock(out, blk, self_is_ref, 2);
            out.push_str("    }");
        }
        GExprKind::Match { scrutinee, arms } => {
            out.push_str("match ");
            emit_gexpr(out, scrutinee, self_is_ref);
            out.push_str(" {\n");
            for arm in arms {
                out.push_str("        ");
                emit_gpattern(out, &arm.pattern);
                out.push_str(" => ");
                emit_gexpr(out, &arm.body, self_is_ref);
                out.push_str(",\n");
            }
            out.push_str("    }");
        }
        GExprKind::StdCall { module, func, args } => {
            let sig = crate::stdlib::lookup_std_fn(module, func);
            let _ = write!(out, "__blz_std_{module}::{func}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let borrow_str = sig
                    .as_ref()
                    .and_then(|s| s.params.get(i))
                    .is_some_and(|p| *p == crate::stdlib::StdParam::StrLike);
                if borrow_str {
                    out.push_str("&(");
                    emit_gexpr(out, a, self_is_ref);
                    out.push(')');
                } else {
                    emit_gexpr(out, a, self_is_ref);
                }
            }
            out.push(')');
        }
        GExprKind::Call { callee, args, .. } => {
            let _ = write!(out, "{callee}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_gexpr(out, a, self_is_ref);
            }
            out.push(')');
        }
        GExprKind::MethodCall {
            recv,
            method,
            args,
            resolved_trait,
            builtin,
        } => {
            if let Some((target_ty, trait_name, self_mode)) = resolved_trait {
                out.push('<');
                emit_gtype(out, target_ty);
                let _ = write!(out, " as {trait_name}>::{method}(");
                let recv_is_self = matches!(recv.kind, GExprKind::SelfVal) && self_is_ref;
                match self_mode {
                    SelfMode::Ref => {
                        if !recv_is_self {
                            out.push('&');
                        }
                        emit_gexpr(out, recv, false);
                    }
                    SelfMode::MutRef => {
                        if !recv_is_self {
                            out.push_str("&mut ");
                        }
                        emit_gexpr(out, recv, false);
                    }
                    SelfMode::Consume => {
                        emit_gexpr(out, recv, self_is_ref);
                    }
                }
                for a in args {
                    out.push_str(", ");
                    emit_gexpr(out, a, self_is_ref);
                }
                out.push(')');
            } else if let Some(bm) = builtin {
                match bm {
                    BuiltinMethod::LenAsU64 => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(".len() as u64)");
                    }
                    BuiltinMethod::CapAsU64 => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(".capacity() as u64)");
                    }
                    BuiltinMethod::VecGet => {
                        out.push_str("usize::try_from(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(").ok().and_then(|__blz_i| ");
                        emit_gexpr(out, recv, false);
                        out.push_str(".get(__blz_i).cloned())");
                    }
                    BuiltinMethod::VecReserve => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".reserve(usize::try_from(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(").expect(\"capacity exceeds usize::MAX\"))");
                    }
                    BuiltinMethod::MapGet => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".get(&(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(")).cloned()");
                    }
                    BuiltinMethod::MapRemove => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".remove(&(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::MapContainsKey => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".contains_key(&(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::BytesPushByte => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".push(((");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(") & 0xff) as u8)");
                    }
                    BuiltinMethod::BytesExtendStr => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".extend_from_slice((&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(")).as_bytes())");
                    }
                    BuiltinMethod::BytesGetByte => {
                        out.push_str("usize::try_from(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(").ok().and_then(|__blz_i| ");
                        emit_gexpr(out, recv, false);
                        out.push_str(".get(__blz_i).copied().map(u64::from))");
                    }
                    BuiltinMethod::BytesIsEmpty | BuiltinMethod::StrIsEmpty => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").is_empty()");
                    }
                    BuiltinMethod::BytesToAsciiLowercase => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").to_ascii_lowercase()");
                    }
                    BuiltinMethod::BytesContains => {
                        out.push_str("{ let (__blz_h, __blz_n) = (&(");
                        emit_gexpr(out, recv, false);
                        out.push_str("), &(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(
                            ")); if __blz_n.is_empty() { true } else { __blz_h.windows(__blz_n.len()).any(|__blz_w| __blz_w == __blz_n.as_slice()) } }",
                        );
                    }
                    BuiltinMethod::BytesStartsWith => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").starts_with((");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(").as_slice())");
                    }
                    BuiltinMethod::BytesEndsWith => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").ends_with((");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(").as_slice())");
                    }
                    BuiltinMethod::StrContains => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").contains(&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::StrStartsWith => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").starts_with(&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::StrEndsWith => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").ends_with(&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::StrToAsciiLowercase => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").to_ascii_lowercase()");
                    }
                    BuiltinMethod::StrAsBytes => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").as_bytes().to_vec()");
                    }
                    BuiltinMethod::StrTrim => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").trim().to_string()");
                    }
                    BuiltinMethod::StrEqIgnoreAsciiCase => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").eq_ignore_ascii_case(&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::StrToString => {
                        out.push('(');
                        emit_gexpr(out, recv, false);
                        out.push_str(").to_string()");
                    }
                    BuiltinMethod::StringPushStr => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".push_str(&*(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str("))");
                    }
                    BuiltinMethod::IntSaturatingAdd => {
                        out.push('(');
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").saturating_add(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::IntSaturatingSub => {
                        out.push('(');
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").saturating_sub(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::IntCheckedAdd => {
                        out.push('(');
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").checked_add(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::IntCheckedSub => {
                        out.push('(');
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").checked_sub(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::IntTryToI32 => {
                        out.push_str("i32::try_from(");
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").ok()");
                    }
                    BuiltinMethod::IntTryToI64 => {
                        out.push_str("i64::try_from(");
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").ok()");
                    }
                    BuiltinMethod::IntTryToU64 => {
                        out.push_str("u64::try_from(");
                        emit_gexpr(out, recv, self_is_ref);
                        out.push_str(").ok()");
                    }
                    BuiltinMethod::ChanSend => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".send(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::ChanTrySend => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".try_send(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::ChanRecv => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".recv()");
                    }
                    BuiltinMethod::ChanTryRecv => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".try_recv()");
                    }
                    BuiltinMethod::ChanClose => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".close()");
                    }
                    BuiltinMethod::ChanLen => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".len()");
                    }
                    BuiltinMethod::ChanIsClosed => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".is_closed()");
                    }
                    BuiltinMethod::ChanClone => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".clone()");
                    }
                    BuiltinMethod::WgAdd => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".add(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::WgDone => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".done()");
                    }
                    BuiltinMethod::WgWait => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".wait()");
                    }
                    BuiltinMethod::WgClone => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".clone()");
                    }
                    BuiltinMethod::AtomicLoad => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".load()");
                    }
                    BuiltinMethod::AtomicStore => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".store(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::AtomicAdd => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".add(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::AtomicSub => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".sub(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::AtomicCas => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".cas(");
                        emit_gexpr(out, &args[0], self_is_ref);
                        out.push_str(", ");
                        emit_gexpr(out, &args[1], self_is_ref);
                        out.push(')');
                    }
                    BuiltinMethod::AtomicClone => {
                        emit_gexpr(out, recv, false);
                        out.push_str(".clone()");
                    }
                    BuiltinMethod::Plain => {
                        emit_gexpr(out, recv, false);
                        let _ = write!(out, ".{method}(");
                        for (i, a) in args.iter().enumerate() {
                            if i > 0 {
                                out.push_str(", ");
                            }
                            emit_gexpr(out, a, self_is_ref);
                        }
                        out.push(')');
                    }
                }
            } else {
                emit_gexpr(out, recv, false);
                let _ = write!(out, ".{method}(");
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    emit_gexpr(out, a, self_is_ref);
                }
                out.push(')');
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            out.push_str("if ");
            emit_gexpr(out, cond, self_is_ref);
            out.push_str(" {\n");
            emit_gblock(out, then_branch, self_is_ref, 2);
            out.push_str("    }");
            if let Some(eb) = else_branch {
                out.push_str(" else {\n");
                emit_gblock(out, eb, self_is_ref, 2);
                out.push_str("    }");
            }
        }
    }
}

fn emit_gpattern(out: &mut String, pat: &GPattern) {
    match pat {
        GPattern::Wildcard => out.push('_'),
        GPattern::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        GPattern::Int {
            negative,
            value,
            ty,
        } => {
            let signed = if *negative {
                -(i128::from(*value))
            } else {
                i128::from(*value)
            };
            match ty {
                Some(GType::I32) if signed == i128::from(i32::MIN) => out.push_str("i32::MIN"),
                Some(GType::I32) => {
                    let _ = write!(out, "{signed}_i32");
                }
                Some(GType::I64) if signed == i128::from(i64::MIN) => out.push_str("i64::MIN"),
                Some(GType::I64) => {
                    let _ = write!(out, "{signed}_i64");
                }
                Some(GType::U64) => {
                    let _ = write!(out, "{value}_u64");
                }
                _ => {
                    let _ = write!(out, "{signed}");
                }
            }
        }
        GPattern::None => out.push_str("None"),
        GPattern::Some(inner) => {
            out.push_str("Some(");
            emit_gpattern(out, inner);
            out.push(')');
        }
        GPattern::Ok(inner) => {
            out.push_str("Ok(");
            emit_gpattern(out, inner);
            out.push(')');
        }
        GPattern::Err(inner) => {
            out.push_str("Err(");
            emit_gpattern(out, inner);
            out.push(')');
        }
        GPattern::Binding(name) => out.push_str(name),
        GPattern::Enum {
            enum_name,
            variant,
            payload,
        } => {
            let _ = write!(out, "{enum_name}::{variant}");
            match payload {
                GPatPayload::Unit => {}
                GPatPayload::Tuple(ps) => {
                    out.push('(');
                    for (i, p) in ps.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        emit_gpattern(out, p);
                    }
                    out.push(')');
                }
                GPatPayload::Struct(fs) => {
                    out.push_str(" { ");
                    for (i, (fname, fpat)) in fs.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        let _ = write!(out, "{fname}: ");
                        emit_gpattern(out, fpat);
                    }
                    out.push_str(" }");
                }
            }
        }
    }
}

fn emit_str(out: &mut String, s: &str) {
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

const BLZ_DEFER_RUNTIME: &str = r#"struct __BlzDefer<F: FnOnce()>(Option<F>);
impl<F: FnOnce()> __BlzDefer<F> {
    fn new(f: F) -> Self { Self(Some(f)) }
}
impl<F: FnOnce()> Drop for __BlzDefer<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() { f(); }
    }
}

"#;

const BLZ_CHAN_RUNTIME: &str = r#"type __BlzWaiter = ::std::sync::Arc<(::std::sync::Mutex<bool>, ::std::sync::Condvar)>;

#[derive(Debug)]
struct __BlzChanInner<T> {
    buf: ::std::collections::VecDeque<T>,
    closed: bool,
    waiters: Vec<__BlzWaiter>,
}

#[derive(Debug)]
pub struct __BlzChan<T> {
    cap: usize,
    state: ::std::sync::Arc<(::std::sync::Mutex<__BlzChanInner<T>>, ::std::sync::Condvar)>,
}

impl<T> Clone for __BlzChan<T> {
    fn clone(&self) -> Self {
        Self { cap: self.cap, state: ::std::sync::Arc::clone(&self.state) }
    }
}

impl<T> __BlzChan<T> {
    fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            state: ::std::sync::Arc::new((
                ::std::sync::Mutex::new(__BlzChanInner {
                    buf: ::std::collections::VecDeque::with_capacity(cap.min(1024)),
                    closed: false,
                    waiters: Vec::new(),
                }),
                ::std::sync::Condvar::new(),
            )),
        }
    }
    fn notify_waiters(waiters: &[__BlzWaiter]) {
        for w in waiters {
            if let Ok(mut ready) = w.0.lock() {
                *ready = true;
                w.1.notify_all();
            }
        }
    }
    pub fn send(&self, val: T) -> bool {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.buf.len() >= self.cap && !g.closed {
            g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        if g.closed { return false; }
        g.buf.push_back(val);
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
        true
    }
    pub fn try_send(&self, val: T) -> bool {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if g.closed || g.buf.len() >= self.cap { return false; }
        g.buf.push_back(val);
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
        true
    }
    pub fn recv(&self) -> Option<T> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        while g.buf.is_empty() && !g.closed {
            g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner());
        }
        let item = g.buf.pop_front();
        if item.is_some() { self.state.1.notify_all(); }
        item
    }
    pub fn try_recv(&self) -> Option<T> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        let item = g.buf.pop_front();
        if item.is_some() { self.state.1.notify_all(); }
        item
    }
    fn try_recv_select(&self) -> Result<Option<T>, ()> {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(v) = g.buf.pop_front() {
            self.state.1.notify_all();
            Ok(Some(v))
        } else if g.closed {
            Ok(None)
        } else {
            Err(())
        }
    }
    pub fn close(&self) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.closed = true;
        let ws = g.waiters.clone();
        self.state.1.notify_all();
        drop(g);
        Self::notify_waiters(&ws);
    }
    pub fn len(&self) -> u64 {
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.buf.len() as u64
    }
    pub fn is_closed(&self) -> bool {
        let g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.closed
    }
    fn register_waiter(&self, w: &__BlzWaiter) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        if !g.waiters.iter().any(|x| ::std::sync::Arc::ptr_eq(x, w)) {
            g.waiters.push(::std::sync::Arc::clone(w));
        }
    }
    fn unregister_waiter(&self, w: &__BlzWaiter) {
        let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        g.waiters.retain(|x| !::std::sync::Arc::ptr_eq(x, w));
    }
}

static __BLZ_SELECT_TICK: ::std::sync::atomic::AtomicUsize = ::std::sync::atomic::AtomicUsize::new(0);

"#;

fn emit_select_stmt(out: &mut String, arms: &[GSelectArm], self_is_ref: bool, depth: usize) {
    let mut recv_arms: Vec<(usize, &GExpr, &Option<String>, &GBlock)> = Vec::new();
    let mut timeout_arm: Option<(&GExpr, &GBlock)> = None;
    let mut default_arm: Option<&GBlock> = None;
    for arm in arms {
        match arm {
            GSelectArm::Recv {
                chan,
                binding,
                body,
                ..
            } => {
                recv_arms.push((recv_arms.len(), chan, binding, body));
            }
            GSelectArm::Timeout { ms, body, .. } => timeout_arm = Some((ms, body)),
            GSelectArm::Default { body, .. } => default_arm = Some(body),
        }
    }
    let n = recv_arms.len();
    indent(out, depth);
    out.push_str("{\n");
    for (i, ch, _, _) in &recv_arms {
        indent(out, depth + 1);
        let _ = write!(out, "let __blz_sel_ch_{i} = (");
        emit_gexpr(out, ch, self_is_ref);
        out.push_str(").clone();\n");
    }
    if let Some((ms, _)) = timeout_arm {
        indent(out, depth + 1);
        out.push_str("let __blz_sel_deadline = ::std::time::Instant::now() + ::std::time::Duration::from_millis(");
        emit_gexpr(out, ms, self_is_ref);
        out.push_str(");\n");
    }
    if n == 0 {
        if let Some((_, body)) = timeout_arm {
            indent(out, depth + 1);
            out.push_str("let __blz_rem = __blz_sel_deadline.saturating_duration_since(::std::time::Instant::now());\n");
            indent(out, depth + 1);
            out.push_str("if !__blz_rem.is_zero() { ::std::thread::sleep(__blz_rem); }\n");
            emit_gblock(out, body, self_is_ref, depth + 1);
        } else if let Some(body) = default_arm {
            emit_gblock(out, body, self_is_ref, depth + 1);
        }
        indent(out, depth);
        out.push_str("}\n");
        return;
    }
    indent(out, depth + 1);
    let _ = writeln!(
        out,
        "let __blz_sel_start = __BLZ_SELECT_TICK.fetch_add(1, ::std::sync::atomic::Ordering::Relaxed) % {n};"
    );
    if default_arm.is_none() {
        indent(out, depth + 1);
        out.push_str("let __blz_sel_waiter: __BlzWaiter = ::std::sync::Arc::new((::std::sync::Mutex::new(false), ::std::sync::Condvar::new()));\n");
        for (i, _, _, _) in &recv_arms {
            indent(out, depth + 1);
            let _ = writeln!(out, "__blz_sel_ch_{i}.register_waiter(&__blz_sel_waiter);");
        }
    }
    indent(out, depth + 1);
    out.push_str("'__blz_sel: loop {\n");
    indent(out, depth + 2);
    let _ = writeln!(out, "for __blz_step in 0..{n} {{");
    indent(out, depth + 3);
    let _ = writeln!(out, "match (__blz_sel_start + __blz_step) % {n} {{");
    for (i, _, binding, body) in &recv_arms {
        indent(out, depth + 4);
        let _ = writeln!(out, "{i} => {{");
        indent(out, depth + 5);
        let _ = writeln!(
            out,
            "if let Ok(__blz_val) = __blz_sel_ch_{i}.try_recv_select() {{"
        );
        if default_arm.is_none() {
            for (j, _, _, _) in &recv_arms {
                indent(out, depth + 6);
                let _ = writeln!(
                    out,
                    "__blz_sel_ch_{j}.unregister_waiter(&__blz_sel_waiter);"
                );
            }
        }
        if let Some(b) = binding {
            indent(out, depth + 6);
            let _ = writeln!(out, "let {b} = __blz_val;");
        } else {
            indent(out, depth + 6);
            out.push_str("let _ = __blz_val;\n");
        }
        emit_gblock(out, body, self_is_ref, depth + 6);
        indent(out, depth + 6);
        out.push_str("break '__blz_sel;\n");
        indent(out, depth + 5);
        out.push_str("}\n");
        indent(out, depth + 4);
        out.push_str("}\n");
    }
    indent(out, depth + 4);
    out.push_str("_ => {}\n");
    indent(out, depth + 3);
    out.push_str("}\n");
    indent(out, depth + 2);
    out.push_str("}\n");
    if let Some(body) = default_arm {
        emit_gblock(out, body, self_is_ref, depth + 2);
        indent(out, depth + 2);
        out.push_str("break '__blz_sel;\n");
    } else if let Some((_, body)) = timeout_arm {
        indent(out, depth + 2);
        out.push_str("let __blz_now = ::std::time::Instant::now();\n");
        indent(out, depth + 2);
        out.push_str("if __blz_now >= __blz_sel_deadline {\n");
        for (j, _, _, _) in &recv_arms {
            indent(out, depth + 3);
            let _ = writeln!(
                out,
                "__blz_sel_ch_{j}.unregister_waiter(&__blz_sel_waiter);"
            );
        }
        emit_gblock(out, body, self_is_ref, depth + 3);
        indent(out, depth + 3);
        out.push_str("break '__blz_sel;\n");
        indent(out, depth + 2);
        out.push_str("}\n");
        indent(out, depth + 2);
        out.push_str(
            "let mut __blz_wg = __blz_sel_waiter.0.lock().unwrap_or_else(|e| e.into_inner());\n",
        );
        indent(out, depth + 2);
        out.push_str("if !*__blz_wg { let (__blz_ng, _) = __blz_sel_waiter.1.wait_timeout(__blz_wg, __blz_sel_deadline.saturating_duration_since(__blz_now)).unwrap_or_else(|e| e.into_inner()); __blz_wg = __blz_ng; }\n");
        indent(out, depth + 2);
        out.push_str("*__blz_wg = false;\n");
    } else {
        indent(out, depth + 2);
        out.push_str(
            "let mut __blz_wg = __blz_sel_waiter.0.lock().unwrap_or_else(|e| e.into_inner());\n",
        );
        indent(out, depth + 2);
        out.push_str("if !*__blz_wg { __blz_wg = __blz_sel_waiter.1.wait(__blz_wg).unwrap_or_else(|e| e.into_inner()); }\n");
        indent(out, depth + 2);
        out.push_str("*__blz_wg = false;\n");
    }
    indent(out, depth + 1);
    out.push_str("}\n");
    indent(out, depth);
    out.push_str("}\n");
}

fn scan_mono_features(
    mono: &MonoPlan,
    include_tests: bool,
    include_benches: bool,
) -> (bool, bool, bool, ::std::collections::BTreeSet<String>) {
    let mut uses_defer = false;
    let mut uses_chan = false;
    let mut uses_sync = false;
    let mut std_mods = ::std::collections::BTreeSet::new();
    for st in &mono.structs {
        for (_, ty) in &st.fields {
            scan_type_chan(ty, &mut uses_chan, &mut uses_sync);
        }
    }
    for en in &mono.enums {
        for v in &en.variants {
            match &v.kind {
                MonoVariantKind::Unit => {}
                MonoVariantKind::Tuple(ts) => {
                    for t in ts {
                        scan_type_chan(t, &mut uses_chan, &mut uses_sync);
                    }
                }
                MonoVariantKind::Struct(fs) => {
                    for (_, t) in fs {
                        scan_type_chan(t, &mut uses_chan, &mut uses_sync);
                    }
                }
            }
        }
    }
    for imp in &mono.impls {
        scan_type_chan(&imp.target, &mut uses_chan, &mut uses_sync);
        for m in &imp.methods {
            for (_, t) in &m.params {
                scan_type_chan(t, &mut uses_chan, &mut uses_sync);
            }
            scan_type_chan(&m.ret, &mut uses_chan, &mut uses_sync);
            scan_block_features(
                &m.body,
                &mut uses_defer,
                &mut uses_chan,
                &mut uses_sync,
                &mut std_mods,
            );
        }
    }
    for f in &mono.functions {
        for p in &f.params {
            scan_type_chan(&p.ty, &mut uses_chan, &mut uses_sync);
        }
        scan_type_chan(&f.ret, &mut uses_chan, &mut uses_sync);
        scan_block_features(
            &f.body,
            &mut uses_defer,
            &mut uses_chan,
            &mut uses_sync,
            &mut std_mods,
        );
    }
    if include_tests {
        for t in &mono.tests {
            scan_block_features(
                &t.body,
                &mut uses_defer,
                &mut uses_chan,
                &mut uses_sync,
                &mut std_mods,
            );
        }
    }
    if include_benches {
        for b in &mono.benches {
            scan_block_features(
                &b.body,
                &mut uses_defer,
                &mut uses_chan,
                &mut uses_sync,
                &mut std_mods,
            );
        }
    }
    (uses_defer, uses_chan, uses_sync, std_mods)
}

fn scan_type_chan(ty: &GType, uses_chan: &mut bool, uses_sync: &mut bool) {
    match ty {
        GType::Chan(_) => *uses_chan = true,
        GType::WaitGroup | GType::AtomicU64 => *uses_sync = true,
        GType::Vec(t) | GType::Option(t) => scan_type_chan(t, uses_chan, uses_sync),
        GType::Map(a, b) | GType::Result(a, b) => {
            scan_type_chan(a, uses_chan, uses_sync);
            scan_type_chan(b, uses_chan, uses_sync);
        }
        GType::Tuple(ts) => {
            for t in ts {
                scan_type_chan(t, uses_chan, uses_sync);
            }
        }
        GType::Named { args, .. } => {
            for t in args {
                scan_type_chan(t, uses_chan, uses_sync);
            }
        }
        _ => {}
    }
}

fn scan_block_features(
    block: &GBlock,
    uses_defer: &mut bool,
    uses_chan: &mut bool,
    uses_sync: &mut bool,
    std_mods: &mut ::std::collections::BTreeSet<String>,
) {
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Let { ty, init, .. } => {
                if let Some(t) = ty {
                    scan_type_chan(t, uses_chan, uses_sync);
                }
                scan_expr_features(init, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::Assign { value, .. } => {
                scan_expr_features(value, uses_defer, uses_chan, uses_sync, std_mods)
            }
            GStmtKind::Expr(e) => scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods),
            GStmtKind::Println(e) => {
                scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods)
            }
            GStmtKind::Return(opt) => {
                if let Some(e) = opt {
                    scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods);
                }
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                scan_expr_features(cond, uses_defer, uses_chan, uses_sync, std_mods);
                scan_block_features(then_branch, uses_defer, uses_chan, uses_sync, std_mods);
                if let Some(eb) = else_branch {
                    scan_block_features(eb, uses_defer, uses_chan, uses_sync, std_mods);
                }
            }
            GStmtKind::ForRange {
                start, end, body, ..
            } => {
                scan_expr_features(start, uses_defer, uses_chan, uses_sync, std_mods);
                scan_expr_features(end, uses_defer, uses_chan, uses_sync, std_mods);
                scan_block_features(body, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::While { cond, body } => {
                scan_expr_features(cond, uses_defer, uses_chan, uses_sync, std_mods);
                scan_block_features(body, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::Defer(b) => {
                *uses_defer = true;
                scan_block_features(b, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
                scan_block_features(b, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::Select { arms } => {
                *uses_chan = true;
                for arm in arms {
                    match arm {
                        GSelectArm::Recv { chan, body, .. } => {
                            scan_expr_features(chan, uses_defer, uses_chan, uses_sync, std_mods);
                            scan_block_features(body, uses_defer, uses_chan, uses_sync, std_mods);
                        }
                        GSelectArm::Timeout { ms, body, .. } => {
                            scan_expr_features(ms, uses_defer, uses_chan, uses_sync, std_mods);
                            scan_block_features(body, uses_defer, uses_chan, uses_sync, std_mods);
                        }
                        GSelectArm::Default { body, .. } => {
                            scan_block_features(body, uses_defer, uses_chan, uses_sync, std_mods)
                        }
                    }
                }
            }
            GStmtKind::Assert { cond } => {
                scan_expr_features(cond, uses_defer, uses_chan, uses_sync, std_mods)
            }
            GStmtKind::AssertEq { left, right } => {
                scan_expr_features(left, uses_defer, uses_chan, uses_sync, std_mods);
                scan_expr_features(right, uses_defer, uses_chan, uses_sync, std_mods);
            }
            GStmtKind::Break | GStmtKind::Continue => {}
        }
    }
    if let Some(t) = &block.tail {
        scan_expr_features(t, uses_defer, uses_chan, uses_sync, std_mods);
    }
}

fn scan_expr_features(
    expr: &GExpr,
    uses_defer: &mut bool,
    uses_chan: &mut bool,
    uses_sync: &mut bool,
    std_mods: &mut ::std::collections::BTreeSet<String>,
) {
    match &expr.kind {
        GExprKind::StdCall { module, args, .. } => {
            std_mods.insert(module.clone());
            for a in args {
                scan_expr_features(a, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        GExprKind::WaitGroupNew => {
            *uses_sync = true;
        }
        GExprKind::AtomicU64New(init) => {
            *uses_sync = true;
            scan_expr_features(init, uses_defer, uses_chan, uses_sync, std_mods);
        }
        GExprKind::ChanNew(_, cap) => {
            *uses_chan = true;
            scan_expr_features(cap, uses_defer, uses_chan, uses_sync, std_mods);
        }
        GExprKind::FieldAccess { base, .. }
        | GExprKind::UnaryNot(base)
        | GExprKind::UnaryNeg(base)
        | GExprKind::Cast { expr: base, .. }
        | GExprKind::VecWithCapacity(_, base)
        | GExprKind::BytesWithCapacity(base)
        | GExprKind::SomeVal(base)
        | GExprKind::OkVal(base)
        | GExprKind::ErrVal(base) => {
            scan_expr_features(base, uses_defer, uses_chan, uses_sync, std_mods)
        }
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => {
            scan_expr_features(left, uses_defer, uses_chan, uses_sync, std_mods);
            scan_expr_features(right, uses_defer, uses_chan, uses_sync, std_mods);
        }
        GExprKind::Tuple(es) | GExprKind::Call { args: es, .. } => {
            for e in es {
                scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        GExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => {}
            GEnumLitPayload::Tuple(es) => {
                for e in es {
                    scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods);
                }
            }
            GEnumLitPayload::Struct(fs) => {
                for (_, e) in fs {
                    scan_expr_features(e, uses_defer, uses_chan, uses_sync, std_mods);
                }
            }
        },
        GExprKind::Match { scrutinee, arms } => {
            scan_expr_features(scrutinee, uses_defer, uses_chan, uses_sync, std_mods);
            for a in arms {
                scan_expr_features(&a.body, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        GExprKind::Block(b) => scan_block_features(b, uses_defer, uses_chan, uses_sync, std_mods),
        GExprKind::MethodCall { recv, args, .. } => {
            scan_expr_features(recv, uses_defer, uses_chan, uses_sync, std_mods);
            for a in args {
                scan_expr_features(a, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            scan_expr_features(cond, uses_defer, uses_chan, uses_sync, std_mods);
            scan_block_features(then_branch, uses_defer, uses_chan, uses_sync, std_mods);
            if let Some(eb) = else_branch {
                scan_block_features(eb, uses_defer, uses_chan, uses_sync, std_mods);
            }
        }
        _ => {}
    }
}

const BLZ_SYNC_RUNTIME: &str = r#"#[derive(Clone, Debug)]
pub struct __BlzWaitGroup {
    state: ::std::sync::Arc<(::std::sync::Mutex<u64>, ::std::sync::Condvar)>,
}
impl __BlzWaitGroup {
    pub fn new() -> Self { Self { state: ::std::sync::Arc::new((::std::sync::Mutex::new(0), ::std::sync::Condvar::new())) } }
    pub fn add(&self, n: u64) { let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner()); *g = g.saturating_add(n); }
    pub fn done(&self) { let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner()); *g = g.saturating_sub(1); if *g == 0 { self.state.1.notify_all(); } }
    pub fn wait(&self) { let mut g = self.state.0.lock().unwrap_or_else(|e| e.into_inner()); while *g > 0 { g = self.state.1.wait(g).unwrap_or_else(|e| e.into_inner()); } }
}
#[derive(Clone, Debug)]
pub struct __BlzAtomicU64 {
    inner: ::std::sync::Arc<::std::sync::atomic::AtomicU64>,
}
impl __BlzAtomicU64 {
    pub fn new(v: u64) -> Self { Self { inner: ::std::sync::Arc::new(::std::sync::atomic::AtomicU64::new(v)) } }
    pub fn load(&self) -> u64 { self.inner.load(::std::sync::atomic::Ordering::SeqCst) }
    pub fn store(&self, v: u64) { self.inner.store(v, ::std::sync::atomic::Ordering::SeqCst); }
    pub fn add(&self, d: u64) -> u64 { self.inner.fetch_add(d, ::std::sync::atomic::Ordering::SeqCst).wrapping_add(d) }
    pub fn sub(&self, d: u64) -> u64 { self.inner.fetch_sub(d, ::std::sync::atomic::Ordering::SeqCst).wrapping_sub(d) }
    pub fn cas(&self, expected: u64, new_val: u64) -> bool { self.inner.compare_exchange(expected, new_val, ::std::sync::atomic::Ordering::SeqCst, ::std::sync::atomic::Ordering::SeqCst).is_ok() }
}

"#;
