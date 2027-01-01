//! Phase 3d `#![forbid(unsafe_code)]` Rust 2024 emitter for generalized
//! resource-safe async control flow (`__BlzArmed`, `LinearCancel`, `on cancel`,
//! `__blz_join`, `__blz_race`).

use std::collections::HashSet;
use std::fmt::Write as _;

use super::*;
use crate::async_gen::*;
use crate::impl_trait::{AssignOp, BinOp};

const ARMED_PRELUDE: &str = r#"
pub trait LinearCancel {
    fn cancel(self);
}

struct __BlzArmed<T, F: FnOnce(T)> {
    inner: Option<(T, F)>,
}

impl<T, F: FnOnce(T)> __BlzArmed<T, F> {
    fn new(value: T, fallback: F) -> Self {
        Self { inner: Some((value, fallback)) }
    }

    fn take(mut self) -> T {
        self.inner.take().expect("armed resource already disarmed").0
    }
}

impl<T, F: FnOnce(T)> Drop for __BlzArmed<T, F> {
    fn drop(&mut self) {
        if let Some((value, fallback)) = self.inner.take() {
            fallback(value);
        }
    }
}

#[allow(dead_code)]
async fn __blz_join<A, B, FA, FB>(fa: FA, fb: FB) -> (A, B)
where
    FA: ::std::future::Future<Output = A>,
    FB: ::std::future::Future<Output = B>,
{
    let mut fa = ::std::pin::pin!(fa);
    let mut fb = ::std::pin::pin!(fb);
    let mut out_a: Option<A> = None;
    let mut out_b: Option<B> = None;
    ::std::future::poll_fn(|cx| {
        if out_a.is_none() {
            if let ::std::task::Poll::Ready(v) = ::std::future::Future::poll(fa.as_mut(), cx) {
                out_a = Some(v);
            }
        }
        if out_b.is_none() {
            if let ::std::task::Poll::Ready(v) = ::std::future::Future::poll(fb.as_mut(), cx) {
                out_b = Some(v);
            }
        }
        if out_a.is_some() && out_b.is_some() {
            ::std::task::Poll::Ready((out_a.take().unwrap(), out_b.take().unwrap()))
        } else {
            ::std::task::Poll::Pending
        }
    })
    .await
}

#[allow(dead_code)]
async fn __blz_race<T, FA, FB>(fa: FA, fb: FB) -> T
where
    FA: ::std::future::Future<Output = T>,
    FB: ::std::future::Future<Output = T>,
{
    let mut fa = ::std::pin::pin!(fa);
    let mut fb = ::std::pin::pin!(fb);
    ::std::future::poll_fn(|cx| {
        if let ::std::task::Poll::Ready(v) = ::std::future::Future::poll(fa.as_mut(), cx) {
            return ::std::task::Poll::Ready(v);
        }
        if let ::std::task::Poll::Ready(v) = ::std::future::Future::poll(fb.as_mut(), cx) {
            return ::std::task::Poll::Ready(v);
        }
        ::std::task::Poll::Pending
    })
    .await
}

"#;

pub(super) fn emit(program: &Program) -> String {
    if program.async_gen.is_empty() {
        return String::new();
    }
    let mut out = String::from(ARMED_PRELUDE);

    // 1. Emit linear structs + constructors + consuming methods
    for s in &program.async_gen.linear_structs {
        emit_linear_struct(&mut out, s);
    }

    // 2. Emit `impl LinearCancel for T`
    for c in &program.async_gen.cancel_impls {
        let _ = writeln!(out, "impl LinearCancel for {} {{", c.target);
        out.push_str("    #[allow(dead_code, unused_variables, unused_mut, unused_parens)]\n");
        out.push_str("    fn cancel(self) {\n");
        let empty = HashSet::new();
        emit_block(&mut out, &c.body, &empty, 2);
        out.push_str("    }\n}\n\n");
    }

    // 3. Emit functions
    for f in &program.async_gen.functions {
        emit_fn(&mut out, f, &program.async_gen);
    }

    out
}

fn emit_type(out: &mut String, ty: &AgType) {
    match ty {
        AgType::Unit => out.push_str("()"),
        AgType::U64 => out.push_str("u64"),
        AgType::I64 => out.push_str("i64"),
        AgType::Bool => out.push_str("bool"),
        AgType::Str => out.push_str("&str"),
        AgType::String => out.push_str("String"),
        AgType::Linear(n) => out.push_str(n),
        AgType::Tuple(elems) => {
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
        AgType::LinearFuture(inner) => {
            out.push_str("impl ::std::future::Future<Output = ");
            emit_type(out, inner);
            out.push_str("> + use<>");
        }
    }
}

fn emit_linear_struct(out: &mut String, s: &AgLinearStruct) {
    let _ = writeln!(out, "#[derive(Debug)]\npub struct {} {{", s.name);
    for (fnm, fty, _) in &s.fields {
        let _ = write!(out, "    pub {fnm}: ");
        emit_type(out, fty);
        out.push_str(",\n");
    }
    out.push_str("}\n");

    let _ = writeln!(out, "impl {} {{", s.name);
    let empty = HashSet::new();
    for ctor in &s.ctors {
        out.push_str("    #[allow(dead_code, unused_variables, unused_parens)]\n");
        let _ = write!(out, "    pub fn {}(", ctor.name);
        for (i, (pn, pt)) in ctor.params.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{pn}: ");
            emit_type(out, pt);
        }
        out.push_str(") -> Self {\n        Self { ");
        for (i, (fnm, fexpr)) in ctor.field_inits.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "{fnm}: ");
            emit_expr(out, fexpr, &empty);
        }
        out.push_str(" }\n    }\n");
    }
    for m in &s.methods {
        out.push_str("    #[allow(dead_code, unused_variables, unused_mut, unused_parens)]\n");
        let _ = write!(out, "    pub fn {}(self", m.name);
        for (pn, pt) in &m.params {
            let _ = write!(out, ", {pn}: ");
            emit_type(out, pt);
        }
        out.push(')');
        if m.ret != AgType::Unit {
            out.push_str(" -> ");
            emit_type(out, &m.ret);
        }
        out.push_str(" {\n");
        emit_block(out, &m.body, &empty, 2);
        out.push_str("    }\n");
    }
    out.push_str("}\n\n");
}

fn emit_fn(out: &mut String, f: &AgFn, prog: &AsyncGenProgram) {
    out.push_str("#[allow(dead_code, unused_variables, unused_mut, unused_parens)]\n");
    if f.public {
        out.push_str("pub ");
    }
    let _ = write!(out, "fn {}(", f.name);
    for (i, p) in f.params.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        if p.mutable {
            out.push_str("mut ");
        }
        let _ = write!(out, "{}: ", p.name);
        emit_type(out, &p.ty);
    }
    out.push(')');

    let mut armed: HashSet<String> = HashSet::new();
    if f.is_async {
        for p in &f.params {
            if matches!(p.ty, AgType::Linear(_))
                && prog.armed_vars.contains(&(f.name.clone(), p.name.clone()))
            {
                armed.insert(p.name.clone());
            }
        }
    }

    if f.is_async {
        out.push_str(" -> impl ::std::future::Future<Output = ");
        emit_type(out, &f.ret);
        out.push_str("> + use<> {\n");
        // Synchronous pre-first-poll arming of all linear parameters!
        for p in &f.params {
            if let AgType::Linear(lty) = &p.ty
                && armed.contains(&p.name)
            {
                let _ = writeln!(
                    out,
                    "    let {} = __BlzArmed::new({}, <{lty} as LinearCancel>::cancel);",
                    p.name, p.name
                );
            }
        }
        out.push_str("    async move {\n");
        // Force capture of all armed guards into the future even on early-return paths
        for p in &f.params {
            if armed.contains(&p.name) {
                let _ = writeln!(out, "        let {} = {};", p.name, p.name);
            }
        }
        let mut body_armed = armed;
        emit_block_mut(out, &f.body, &mut body_armed, 2);
        out.push_str("    }\n}\n\n");
    } else {
        if f.ret != AgType::Unit {
            out.push_str(" -> ");
            emit_type(out, &f.ret);
        }
        out.push_str(" {\n");
        let mut body_armed = armed;
        emit_block_mut(out, &f.body, &mut body_armed, 1);
        out.push_str("}\n\n");
    }
}

fn indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("    ");
    }
}

fn emit_block(out: &mut String, block: &AgBlock, armed: &HashSet<String>, depth: usize) {
    let mut local_armed = armed.clone();
    emit_block_mut(out, block, &mut local_armed, depth);
}

fn emit_block_mut(out: &mut String, block: &AgBlock, armed: &mut HashSet<String>, depth: usize) {
    for s in &block.stmts {
        emit_stmt(out, s, armed, depth);
    }
    if let Some(t) = &block.tail {
        indent(out, depth);
        emit_expr(out, t, armed);
        out.push('\n');
    }
}

fn emit_stmt(out: &mut String, stmt: &AgStmt, armed: &mut HashSet<String>, depth: usize) {
    match &stmt.kind {
        AgStmtKind::Let {
            mutable,
            name,
            ty,
            init,
            on_cancel,
        } => {
            if let Some(handler) = on_cancel {
                indent(out, depth);
                let _ = write!(out, "let {name} = __BlzArmed::new(");
                emit_expr(out, init, armed);
                let _ = writeln!(out, ", move |{name}| {{");
                let empty = HashSet::new();
                emit_block(out, handler, &empty, depth + 1);
                indent(out, depth);
                out.push_str("});\n");
                armed.insert(name.clone());
            } else {
                indent(out, depth);
                out.push_str("let ");
                if *mutable {
                    out.push_str("mut ");
                }
                out.push_str(name);
                if let Some(t) = ty
                    && !matches!(t, AgType::LinearFuture(_))
                {
                    out.push_str(": ");
                    emit_type(out, t);
                }
                out.push_str(" = ");
                emit_expr(out, init, armed);
                out.push_str(";\n");
                armed.remove(name);
            }
        }
        AgStmtKind::Assign { target, op, value } => {
            indent(out, depth);
            out.push_str(target);
            match op {
                AssignOp::Set => out.push_str(" = "),
                AssignOp::AddAssign => out.push_str(" += "),
                AssignOp::SubAssign => out.push_str(" -= "),
            }
            emit_expr(out, value, armed);
            out.push_str(";\n");
        }
        AgStmtKind::Expr(e) => {
            indent(out, depth);
            emit_expr(out, e, armed);
            out.push_str(";\n");
        }
        AgStmtKind::Cancel(target) => {
            indent(out, depth);
            let _ = writeln!(out, "drop({target});");
        }
        AgStmtKind::Return(opt) => {
            indent(out, depth);
            out.push_str("return");
            if let Some(e) = opt {
                out.push(' ');
                emit_expr(out, e, armed);
            }
            out.push_str(";\n");
        }
        AgStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            indent(out, depth);
            out.push_str("if ");
            emit_expr(out, cond, armed);
            out.push_str(" {\n");
            emit_block(out, then_branch, armed, depth + 1);
            indent(out, depth);
            out.push('}');
            if let Some(eb) = else_branch {
                out.push_str(" else {\n");
                emit_block(out, eb, armed, depth + 1);
                indent(out, depth);
                out.push('}');
            }
            out.push('\n');
        }
        AgStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            indent(out, depth);
            let _ = write!(out, "for {var} in ");
            emit_expr(out, start, armed);
            out.push_str("..");
            emit_expr(out, end, armed);
            out.push_str(" {\n");
            let mut loop_armed = armed.clone();
            loop_armed.remove(var);
            emit_block_mut(out, body, &mut loop_armed, depth + 1);
            indent(out, depth);
            out.push_str("}\n");
        }
    }
}

fn emit_expr(out: &mut String, expr: &AgExpr, armed: &HashSet<String>) {
    match &expr.kind {
        AgExprKind::Int(v) => {
            let _ = write!(out, "{v}");
        }
        AgExprKind::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        AgExprKind::Str(s) => {
            let _ = write!(out, "{s:?}");
        }
        AgExprKind::Unit => out.push_str("()"),
        AgExprKind::Var(n) => {
            if armed.contains(n) {
                let _ = write!(out, "{n}.take()");
            } else {
                out.push_str(n);
            }
        }
        AgExprKind::SelfField(f) => {
            let _ = write!(out, "self.{f}");
        }
        AgExprKind::UnaryNot(inner) => {
            out.push('!');
            emit_expr(out, inner, armed);
        }
        AgExprKind::BinOp { op, left, right } => {
            out.push('(');
            emit_expr(out, left, armed);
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
            emit_expr(out, right, armed);
            out.push(')');
        }
        AgExprKind::Tuple(elems) => {
            out.push('(');
            for (i, e) in elems.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, e, armed);
            }
            if elems.len() == 1 {
                out.push(',');
            }
            out.push(')');
        }
        AgExprKind::CtorCall { ty, ctor, args } => {
            let _ = write!(out, "{ty}::{ctor}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a, armed);
            }
            out.push(')');
        }
        AgExprKind::Call { callee, args } => {
            let _ = write!(out, "{callee}(");
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a, armed);
            }
            out.push(')');
        }
        AgExprKind::MethodCall { recv, method, args } => {
            if armed.contains(recv) {
                let _ = write!(out, "{recv}.take().{method}(");
            } else {
                let _ = write!(out, "{recv}.{method}(");
            }
            for (i, a) in args.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                emit_expr(out, a, armed);
            }
            out.push(')');
        }
        AgExprKind::Await(inner) => {
            emit_expr(out, inner, armed);
            out.push_str(".await");
        }
        AgExprKind::Join(a, b) => {
            let _ = write!(out, "__blz_join({a}, {b}).await");
        }
        AgExprKind::Race(a, b) => {
            let _ = write!(out, "__blz_race({a}, {b}).await");
        }
    }
}
