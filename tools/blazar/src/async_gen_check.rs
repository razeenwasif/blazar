//! Phase 3d static checker for generalized resource-safe async control flow.
//!
//! Enforces:
//! - `E-CANCEL-001`: `async fn` linear parameter type must implement `LinearCancel` (no tuple-wrapped linear params)
//! - `E-CANCEL-002`: local linear resource held across `.await`/`join`/`race` must be armed with `on cancel`;
//!   no suspension after linear subexpression in same expression; no linear `join` outputs; no `.await` in cancel handlers
//! - `E-CANCEL-003`: `LinearFuture` must be `.await`ed, `cancel(...)`ed, or `join`/`race`d — never dropped
//! - `E-LIN-001`: unconsumed linear resource at scope exit, early return, branch mismatch, shadowing, or nested linear fields
//! - `E-LIN-002`: double-consume, linear reassignment, double-await/cancel, or outer linear consumption inside loop
//! - `E-TYPE`: type mismatches, linear operands in binary ops, unknown names, `race` output mismatch, `.await` outside `async fn`

use std::collections::{HashMap, HashSet};

use super::*;
use crate::async_gen::*;
use crate::impl_trait::{AssignOp, BinOp};

type AResult<T = ()> = std::result::Result<T, Diagnostic>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LState {
    NotLinear,
    Live,
    Consumed(usize),
}

#[derive(Debug, Clone)]
struct AVar {
    ty: AgType,
    mutable: bool,
    is_linear: bool,
    is_future: bool,
    armed: bool,
    state: LState,
}

struct AEnv {
    scopes: Vec<HashMap<String, AVar>>,
}

impl AEnv {
    fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
        }
    }
    fn depth(&self) -> usize {
        self.scopes.len()
    }
    fn push(&mut self) {
        self.scopes.push(HashMap::new());
    }
    fn pop_and_check(&mut self, line: usize) -> AResult {
        if let Some(scope) = self.scopes.pop() {
            for (name, v) in scope {
                if v.is_linear && v.state == LState::Live {
                    let code = if v.is_future {
                        "E-CANCEL-003"
                    } else {
                        "E-LIN-001"
                    };
                    return Err(Diagnostic::new(
                        code,
                        line,
                        format!("linear value `{name}` must be consumed before scope exit"),
                    ));
                }
            }
        }
        Ok(())
    }
    fn check_all_consumed(&self, line: usize) -> AResult {
        for scope in &self.scopes {
            for (name, v) in scope {
                if v.is_linear && v.state == LState::Live {
                    let code = if v.is_future {
                        "E-CANCEL-003"
                    } else {
                        "E-LIN-001"
                    };
                    return Err(Diagnostic::new(
                        code,
                        line,
                        format!("linear value `{name}` must be consumed before returning"),
                    ));
                }
            }
        }
        Ok(())
    }
    fn check_all_live_linear_armed(&self, line: usize) -> AResult {
        for scope in &self.scopes {
            for (name, v) in scope {
                if v.is_linear && !v.is_future && v.state == LState::Live && !v.armed {
                    return Err(Diagnostic::new(
                        "E-CANCEL-002",
                        line,
                        format!(
                            "linear resource `{name}` held across suspension point without `on cancel` handler"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }
    fn insert_checked(&mut self, name: String, var: AVar, line: usize) -> AResult {
        if let Some(top) = self.scopes.last_mut() {
            if let Some(prev) = top.get(&name)
                && prev.is_linear
                && prev.state == LState::Live
            {
                let code = if prev.is_future {
                    "E-CANCEL-003"
                } else {
                    "E-LIN-001"
                };
                return Err(Diagnostic::new(
                    code,
                    line,
                    format!("cannot shadow unconsumed linear value `{name}`"),
                ));
            }
            top.insert(name, var);
        }
        Ok(())
    }
    fn get(&self, name: &str) -> Option<&AVar> {
        for s in self.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v);
            }
        }
        None
    }
    /// Returns `(scope_index, &mut AVar)` so callers can distinguish outer vs loop-local bindings!
    fn get_mut_with_depth(&mut self, name: &str) -> Option<(usize, &mut AVar)> {
        for (idx, s) in self.scopes.iter_mut().enumerate().rev() {
            if let Some(v) = s.get_mut(name) {
                return Some((idx, v));
            }
        }
        None
    }
    fn snapshot(&self) -> Vec<(usize, String, LState)> {
        let mut out = Vec::new();
        for (idx, s) in self.scopes.iter().enumerate() {
            for (n, v) in s {
                if v.is_linear {
                    out.push((idx, n.clone(), v.state));
                }
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        out
    }
    fn restore(&mut self, snap: &[(usize, String, LState)]) {
        for (idx, n, st) in snap {
            if let Some(s) = self.scopes.get_mut(*idx)
                && let Some(v) = s.get_mut(n)
            {
                v.state = *st;
            }
        }
    }
}

fn snaps_equal(a: &[(usize, String, LState)], b: &[(usize, String, LState)]) -> bool {
    fn norm(s: &[(usize, String, LState)]) -> Vec<(usize, &str, bool)> {
        s.iter()
            .map(|(i, n, st)| (*i, n.as_str(), *st == LState::Live))
            .collect()
    }
    norm(a) == norm(b)
}

fn expr_has_suspension(expr: &AgExpr) -> bool {
    match &expr.kind {
        AgExprKind::Await(_) | AgExprKind::Join(_, _) | AgExprKind::Race(_, _) => true,
        AgExprKind::UnaryNot(e) => expr_has_suspension(e),
        AgExprKind::BinOp { left, right, .. } => {
            expr_has_suspension(left) || expr_has_suspension(right)
        }
        AgExprKind::Tuple(es)
        | AgExprKind::CtorCall { args: es, .. }
        | AgExprKind::Call { args: es, .. }
        | AgExprKind::MethodCall { args: es, .. } => es.iter().any(expr_has_suspension),
        AgExprKind::Int(_)
        | AgExprKind::Bool(_)
        | AgExprKind::Str(_)
        | AgExprKind::Unit
        | AgExprKind::Var(_)
        | AgExprKind::SelfField(_) => false,
    }
}

struct AChecker<'a> {
    externs: HashMap<String, &'a AgExternFn>,
    structs: HashMap<String, &'a AgLinearStruct>,
    cancel_types: HashSet<String>,
    fns: HashMap<String, &'a AgFn>,
    armed_vars: HashSet<(String, String)>,
    current_fn: String,
    in_async: bool,
    in_cancel_handler: bool,
    /// Scope depth at the innermost active `for` loop entry (None if not in a loop).
    loop_scope_depth: Option<usize>,
    self_struct: Option<&'a AgLinearStruct>,
    ret_ty: AgType,
}

pub(super) fn verify(program: &mut Program) -> AResult {
    if program.async_gen.is_empty() {
        return Ok(());
    }

    let mut externs = HashMap::new();
    let mut structs = HashMap::new();
    let mut cancel_types = HashSet::new();
    let mut fns = HashMap::new();

    for e in &program.async_gen.externs {
        externs.insert(e.name.clone(), e);
    }
    for s in &program.async_gen.linear_structs {
        let mut fseen = HashSet::new();
        for (fnm, _, fline) in &s.fields {
            if !fseen.insert(fnm.as_str()) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    *fline,
                    format!("duplicate field `{fnm}` in `{}`", s.name),
                ));
            }
        }
        structs.insert(s.name.clone(), s);
    }
    for c in &program.async_gen.cancel_impls {
        if !structs.contains_key(&c.target) {
            return Err(Diagnostic::new(
                "E-TYPE",
                c.line,
                format!(
                    "`impl LinearCancel` for unknown linear struct `{}`",
                    c.target
                ),
            ));
        }
        if !cancel_types.insert(c.target.clone()) {
            return Err(Diagnostic::new(
                "E-TYPE",
                c.line,
                format!("duplicate `impl LinearCancel for {}`", c.target),
            ));
        }
    }
    for f in &program.async_gen.functions {
        fns.insert(f.name.clone(), f);
    }

    let mut checker = AChecker {
        externs,
        structs,
        cancel_types,
        fns,
        armed_vars: HashSet::new(),
        current_fn: String::new(),
        in_async: false,
        in_cancel_handler: false,
        loop_scope_depth: None,
        self_struct: None,
        ret_ty: AgType::Unit,
    };

    // Validate all extern function signatures
    for e in &program.async_gen.externs {
        for (_, pt) in &e.params {
            checker.validate_type(pt, e.line)?;
        }
        checker.validate_type(&e.ret, e.line)?;
    }

    // Validate all linear struct field types (reject nested linear fields)
    for s in &program.async_gen.linear_structs {
        for (fnm, fty, fline) in &s.fields {
            checker.validate_type(fty, *fline)?;
            if fty.is_linear() {
                return Err(Diagnostic::new(
                    "E-LIN-001",
                    *fline,
                    format!(
                        "nested linear field `{fnm}` inside `linear struct {}` is not supported",
                        s.name
                    ),
                ));
            }
        }
    }

    // Check linear struct ctors & consume methods
    for s in &program.async_gen.linear_structs {
        for ctor in &s.ctors {
            let mut env = AEnv::new();
            for (pn, pt) in &ctor.params {
                checker.validate_type(pt, ctor.line)?;
                env.insert_checked(
                    pn.clone(),
                    AVar {
                        ty: pt.clone(),
                        mutable: false,
                        is_linear: pt.is_linear(),
                        is_future: false,
                        armed: false,
                        state: if pt.is_linear() {
                            LState::Live
                        } else {
                            LState::NotLinear
                        },
                    },
                    ctor.line,
                )?;
            }
            if ctor.field_inits.len() != s.fields.len() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    ctor.line,
                    format!(
                        "constructor `{}::{}` must initialize all fields",
                        s.name, ctor.name
                    ),
                ));
            }
            for (fnm, fexpr) in &ctor.field_inits {
                let Some((_, expected_ty, _)) = s.fields.iter().find(|(n, _, _)| n == fnm) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        fexpr.line,
                        format!("unknown field `{fnm}` on `{}`", s.name),
                    ));
                };
                let got = checker.check_expr(fexpr, &mut env)?;
                if got != *expected_ty {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        fexpr.line,
                        format!("field `{fnm}` type mismatch"),
                    ));
                }
            }
            env.pop_and_check(ctor.line)?;
        }
        for m in &s.methods {
            checker.validate_type(&m.ret, m.line)?;
            checker.self_struct = Some(s);
            checker.in_async = false;
            checker.in_cancel_handler = false;
            checker.ret_ty = m.ret.clone();
            let mut env = AEnv::new();
            for (pn, pt) in &m.params {
                checker.validate_type(pt, m.line)?;
                env.insert_checked(
                    pn.clone(),
                    AVar {
                        ty: pt.clone(),
                        mutable: false,
                        is_linear: pt.is_linear(),
                        is_future: false,
                        armed: false,
                        state: if pt.is_linear() {
                            LState::Live
                        } else {
                            LState::NotLinear
                        },
                    },
                    m.line,
                )?;
            }
            let tail_ty = checker.check_block(&m.body, &mut env, true, m.line)?;
            if let Some(tail) = &m.body.tail {
                if tail_ty != m.ret {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        tail.line,
                        format!(
                            "method `{}` return mismatch: expected `{:?}`, found `{tail_ty:?}`",
                            m.name, m.ret
                        ),
                    ));
                }
            } else if m.ret != AgType::Unit && !ag_block_always_returns(&m.body) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    m.line,
                    format!("method `{}` must return `{:?}`", m.name, m.ret),
                ));
            }
            env.pop_and_check(m.line)?;
            checker.self_struct = None;
        }
    }

    // Check `impl LinearCancel` bodies (synchronous, unit-returning)
    for c in &program.async_gen.cancel_impls {
        let s = checker.structs[&c.target];
        checker.self_struct = Some(s);
        checker.in_async = false;
        checker.in_cancel_handler = true;
        checker.ret_ty = AgType::Unit;
        let mut env = AEnv::new();
        let tail_ty = checker.check_block(&c.body, &mut env, true, c.line)?;
        if tail_ty != AgType::Unit {
            return Err(Diagnostic::new(
                "E-TYPE",
                c.line,
                "`LinearCancel::cancel` must return `()`",
            ));
        }
        env.pop_and_check(c.line)?;
        checker.self_struct = None;
        checker.in_cancel_handler = false;
    }

    for f in &program.async_gen.functions {
        checker.check_fn(f)?;
    }

    program.async_gen.armed_vars = checker.armed_vars;
    Ok(())
}

impl<'a> AChecker<'a> {
    fn validate_type(&self, ty: &AgType, line: usize) -> AResult {
        match ty {
            AgType::Unit
            | AgType::U64
            | AgType::I64
            | AgType::Bool
            | AgType::Str
            | AgType::String => Ok(()),
            AgType::Tuple(elems) => {
                for e in elems {
                    self.validate_type(e, line)?;
                }
                Ok(())
            }
            AgType::Linear(name) => {
                if !self.structs.contains_key(name) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("unknown linear type `{name}`"),
                    ));
                }
                Ok(())
            }
            AgType::LinearFuture(inner) => self.validate_type(inner, line),
        }
    }

    fn check_fn(&mut self, f: &AgFn) -> AResult {
        self.current_fn = f.name.clone();
        self.in_async = f.is_async;
        self.in_cancel_handler = false;
        self.loop_scope_depth = None;
        self.self_struct = None;
        self.ret_ty = f.ret.clone();
        self.validate_type(&f.ret, f.line)?;

        let mut env = AEnv::new();
        for p in &f.params {
            self.validate_type(&p.ty, p.line)?;
            let is_linear = p.ty.is_linear();
            let mut armed = false;
            if f.is_async && is_linear {
                match &p.ty {
                    AgType::Linear(lty) => {
                        if !self.cancel_types.contains(lty) {
                            return Err(Diagnostic::new(
                                "E-CANCEL-001",
                                p.line,
                                format!(
                                    "async parameter `{}` of linear type `{lty}` requires `impl LinearCancel for {lty}`",
                                    p.name
                                ),
                            ));
                        }
                        armed = true;
                        self.armed_vars.insert((f.name.clone(), p.name.clone()));
                    }
                    AgType::Tuple(_) => {
                        return Err(Diagnostic::new(
                            "E-CANCEL-001",
                            p.line,
                            format!(
                                "async parameter `{}` cannot wrap linear resources in a tuple; pass each linear resource directly",
                                p.name
                            ),
                        ));
                    }
                    _ => {}
                }
            }
            env.insert_checked(
                p.name.clone(),
                AVar {
                    ty: p.ty.clone(),
                    mutable: p.mutable,
                    is_linear,
                    is_future: matches!(p.ty, AgType::LinearFuture(_)),
                    armed,
                    state: if is_linear {
                        LState::Live
                    } else {
                        LState::NotLinear
                    },
                },
                p.line,
            )?;
        }

        let tail_ty = self.check_block(&f.body, &mut env, true, f.line)?;
        if let Some(tail) = &f.body.tail {
            if tail_ty != f.ret {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    tail.line,
                    format!(
                        "return type mismatch: expected `{:?}`, found `{tail_ty:?}`",
                        f.ret
                    ),
                ));
            }
        } else if f.ret != AgType::Unit && !ag_block_always_returns(&f.body) {
            return Err(Diagnostic::new(
                "E-TYPE",
                f.line,
                format!("function `{}` must return `{:?}`", f.name, f.ret),
            ));
        }

        env.pop_and_check(f.line)?;
        Ok(())
    }

    fn check_block(
        &mut self,
        block: &AgBlock,
        env: &mut AEnv,
        is_root: bool,
        end_line: usize,
    ) -> AResult<AgType> {
        if !is_root {
            env.push();
        }
        for s in &block.stmts {
            self.check_stmt(s, env)?;
        }
        let ty = if let Some(t) = &block.tail {
            self.check_expr(t, env)?
        } else {
            AgType::Unit
        };
        if !is_root {
            env.pop_and_check(end_line)?;
        }
        Ok(ty)
    }

    fn check_stmt(&mut self, stmt: &AgStmt, env: &mut AEnv) -> AResult {
        match &stmt.kind {
            AgStmtKind::Let {
                mutable,
                name,
                ty,
                init,
                on_cancel,
            } => {
                let init_ty = self.check_expr(init, env)?;
                let bound_ty = if let Some(ann) = ty {
                    self.validate_type(ann, stmt.line)?;
                    if *ann != init_ty {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            format!(
                                "type mismatch in `let {name}`: expected `{ann:?}`, found `{init_ty:?}`"
                            ),
                        ));
                    }
                    ann.clone()
                } else {
                    init_ty
                };
                let is_linear = bound_ty.is_linear();
                let is_future = matches!(bound_ty, AgType::LinearFuture(_));
                let mut armed = false;

                if let Some(handler) = on_cancel {
                    if !matches!(bound_ty, AgType::Linear(_)) {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            "`on cancel` handler is only valid on linear resources",
                        ));
                    }
                    let mut h_env = AEnv::new();
                    h_env.insert_checked(
                        name.clone(),
                        AVar {
                            ty: bound_ty.clone(),
                            mutable: false,
                            is_linear: true,
                            is_future: false,
                            armed: false,
                            state: LState::Live,
                        },
                        stmt.line,
                    )?;
                    let prev_in_cancel = self.in_cancel_handler;
                    let prev_in_async = self.in_async;
                    let prev_loop = self.loop_scope_depth;
                    let prev_ret = std::mem::replace(&mut self.ret_ty, AgType::Unit);
                    self.in_cancel_handler = true;
                    self.in_async = false;
                    self.loop_scope_depth = None;
                    let h_tail = self.check_block(handler, &mut h_env, true, stmt.line)?;
                    if h_tail.is_linear() {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "`on cancel` handler must consume its linear resource, not return it",
                        ));
                    }
                    if h_tail != AgType::Unit {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            "`on cancel` handler must evaluate to `()`",
                        ));
                    }
                    h_env.pop_and_check(stmt.line)?;
                    self.ret_ty = prev_ret;
                    self.loop_scope_depth = prev_loop;
                    self.in_cancel_handler = prev_in_cancel;
                    self.in_async = prev_in_async;
                    armed = true;
                }

                env.insert_checked(
                    name.clone(),
                    AVar {
                        ty: bound_ty,
                        mutable: *mutable,
                        is_linear,
                        is_future,
                        armed,
                        state: if is_linear {
                            LState::Live
                        } else {
                            LState::NotLinear
                        },
                    },
                    stmt.line,
                )?;
                Ok(())
            }
            AgStmtKind::Assign { target, op, value } => {
                let (tty, tmut) = {
                    let Some(v) = env.get(target) else {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            format!("undefined variable `{target}`"),
                        ));
                    };
                    if v.is_linear {
                        return Err(Diagnostic::new(
                            "E-LIN-002",
                            stmt.line,
                            format!(
                                "cannot reassign linear variable `{target}`; bind a new `let` instead"
                            ),
                        ));
                    }
                    (v.ty.clone(), v.mutable)
                };
                if !tmut {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        stmt.line,
                        format!("cannot mutate immutable variable `{target}`"),
                    ));
                }
                let vty = self.check_expr(value, env)?;
                match op {
                    AssignOp::Set if vty != tty => {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            "assignment type mismatch",
                        ));
                    }
                    AssignOp::AddAssign | AssignOp::SubAssign
                        if !matches!(tty, AgType::U64 | AgType::I64) || vty != tty =>
                    {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            "compound assignment requires matching integer operands",
                        ));
                    }
                    _ => {}
                }
                Ok(())
            }
            AgStmtKind::Expr(e) => {
                let ty = self.check_expr(e, env)?;
                if matches!(ty, AgType::LinearFuture(_)) {
                    return Err(Diagnostic::new(
                        "E-CANCEL-003",
                        stmt.line,
                        "discarding a `LinearFuture` without awaiting or cancelling it",
                    ));
                }
                if ty.is_linear() {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        stmt.line,
                        "discarding a linear value without consuming it",
                    ));
                }
                Ok(())
            }
            AgStmtKind::Cancel(target) => {
                let Some((decl_depth, v)) = env.get_mut_with_depth(target) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        format!("undefined future `{target}`"),
                    ));
                };
                if !v.is_future {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        format!("`cancel` expects a `LinearFuture`, found `{target}`"),
                    ));
                }
                if let LState::Consumed(at) = v.state {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        stmt.line,
                        format!("future `{target}` was already consumed at line {at}"),
                    ));
                }
                if let Some(ld) = self.loop_scope_depth
                    && decl_depth < ld
                {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        stmt.line,
                        format!("cannot cancel outer future `{target}` inside a loop"),
                    ));
                }
                v.state = LState::Consumed(stmt.line);
                Ok(())
            }
            AgStmtKind::Return(opt) => {
                let got = if let Some(e) = opt {
                    self.check_expr(e, env)?
                } else {
                    AgType::Unit
                };
                if got != self.ret_ty {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        format!(
                            "return type mismatch: expected `{:?}`, found `{got:?}`",
                            self.ret_ty
                        ),
                    ));
                }
                env.check_all_consumed(stmt.line)?;
                Ok(())
            }
            AgStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.check_expr(cond, env)?;
                if c != AgType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`if` condition must be `bool`",
                    ));
                }
                let before = env.snapshot();
                let then_ty = self.check_block(then_branch, env, false, stmt.line)?;
                if matches!(then_ty, AgType::LinearFuture(_)) {
                    return Err(Diagnostic::new(
                        "E-CANCEL-003",
                        stmt.line,
                        "discarding a `LinearFuture` in `if` branch",
                    ));
                }
                if then_ty.is_linear() {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        stmt.line,
                        "discarding a linear value in `if` branch",
                    ));
                }
                let after_then = env.snapshot();
                let then_ret = ag_block_always_returns(then_branch);

                if let Some(eb) = else_branch {
                    env.restore(&before);
                    let else_ty = self.check_block(eb, env, false, stmt.line)?;
                    if matches!(else_ty, AgType::LinearFuture(_)) {
                        return Err(Diagnostic::new(
                            "E-CANCEL-003",
                            stmt.line,
                            "discarding a `LinearFuture` in `else` branch",
                        ));
                    }
                    if else_ty.is_linear() {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "discarding a linear value in `else` branch",
                        ));
                    }
                    let after_else = env.snapshot();
                    let else_ret = ag_block_always_returns(eb);
                    if !then_ret && !else_ret && !snaps_equal(&after_then, &after_else) {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "inconsistent linear consumption across `if`/`else` branches",
                        ));
                    }
                    if then_ret && !else_ret {
                        env.restore(&after_else);
                    } else if !then_ret && else_ret {
                        env.restore(&after_then);
                    }
                } else if !then_ret && !snaps_equal(&after_then, &before) {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        stmt.line,
                        "linear value consumed in `if` without matching `else`",
                    ));
                } else if then_ret {
                    env.restore(&before);
                }
                Ok(())
            }
            AgStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let s = self.check_expr(start, env)?;
                let e = self.check_expr(end, env)?;
                if s != AgType::U64 || e != AgType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`for` range bounds must be `u64`",
                    ));
                }
                let before = env.snapshot();
                let prev_loop = self.loop_scope_depth;
                env.push();
                // Any variable declared at scope depth >= loop_body_depth is loop-local!
                self.loop_scope_depth = Some(env.depth() - 1);
                env.insert_checked(
                    var.clone(),
                    AVar {
                        ty: AgType::U64,
                        mutable: false,
                        is_linear: false,
                        is_future: false,
                        armed: false,
                        state: LState::NotLinear,
                    },
                    stmt.line,
                )?;
                for st in &body.stmts {
                    self.check_stmt(st, env)?;
                }
                if let Some(t) = &body.tail {
                    let tty = self.check_expr(t, env)?;
                    if matches!(tty, AgType::LinearFuture(_)) {
                        return Err(Diagnostic::new(
                            "E-CANCEL-003",
                            stmt.line,
                            "discarding a `LinearFuture` in loop body",
                        ));
                    }
                    if tty.is_linear() {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "discarding linear value in loop body",
                        ));
                    }
                }
                env.pop_and_check(stmt.line)?;
                self.loop_scope_depth = prev_loop;
                let after = env.snapshot();
                if !snaps_equal(&after, &before) {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        stmt.line,
                        "cannot consume outer linear value inside a loop",
                    ));
                }
                Ok(())
            }
        }
    }

    fn consume_var(&mut self, name: &str, env: &mut AEnv, line: usize) -> AResult<AgType> {
        let Some((decl_depth, v)) = env.get_mut_with_depth(name) else {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("undefined variable `{name}`"),
            ));
        };
        if v.is_linear {
            if let LState::Consumed(at) = v.state {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("linear value `{name}` was already consumed at line {at}"),
                ));
            }
            if let Some(ld) = self.loop_scope_depth
                && decl_depth < ld
            {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("cannot consume outer linear value `{name}` inside a loop"),
                ));
            }
            v.state = LState::Consumed(line);
        }
        Ok(v.ty.clone())
    }

    fn consume_future(&mut self, name: &str, env: &mut AEnv, line: usize) -> AResult<AgType> {
        let ty = self.consume_var(name, env, line)?;
        let AgType::LinearFuture(inner) = ty else {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("expected `LinearFuture`, found `{name}`"),
            ));
        };
        Ok(*inner)
    }

    fn check_args_no_suspend_after_linear(
        &mut self,
        args: &[AgExpr],
        initial_linear_in_flight: bool,
        env: &mut AEnv,
    ) -> AResult<Vec<AgType>> {
        let mut linear_in_flight = initial_linear_in_flight;
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            if linear_in_flight && expr_has_suspension(a) {
                return Err(Diagnostic::new(
                    "E-CANCEL-002",
                    a.line,
                    "cannot suspend (`.await`) after evaluating a linear value in the same expression; bind intermediate results first",
                ));
            }
            let ty = self.check_expr(a, env)?;
            if ty.is_linear() {
                linear_in_flight = true;
            }
            out.push(ty);
        }
        Ok(out)
    }

    fn check_expr(&mut self, expr: &AgExpr, env: &mut AEnv) -> AResult<AgType> {
        match &expr.kind {
            AgExprKind::Int(_) => Ok(AgType::U64),
            AgExprKind::Bool(_) => Ok(AgType::Bool),
            AgExprKind::Str(_) => Ok(AgType::Str),
            AgExprKind::Unit => Ok(AgType::Unit),
            AgExprKind::Var(name) => self.consume_var(name, env, expr.line),
            AgExprKind::SelfField(field) => {
                let Some(s) = self.self_struct else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`self` field access outside linear method",
                    ));
                };
                let Some((_, fty, _)) = s.fields.iter().find(|(n, _, _)| n == field) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown field `{field}` on `{}`", s.name),
                    ));
                };
                Ok(fty.clone())
            }
            AgExprKind::UnaryNot(inner) => {
                let t = self.check_expr(inner, env)?;
                if t != AgType::Bool {
                    return Err(Diagnostic::new("E-TYPE", expr.line, "`!` requires `bool`"));
                }
                Ok(AgType::Bool)
            }
            AgExprKind::BinOp { op, left, right } => {
                let l = self.check_expr(left, env)?;
                if l.is_linear() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        left.line,
                        "binary operators cannot be applied to linear values",
                    ));
                }
                let r = self.check_expr(right, env)?;
                if r.is_linear() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        right.line,
                        "binary operators cannot be applied to linear values",
                    ));
                }
                if l != r {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "operand type mismatch",
                    ));
                }
                match op {
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Rem
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr => {
                        if matches!(op, BinOp::Shl | BinOp::Shr)
                            && matches!(right.kind, AgExprKind::Int(n) if n >= 64)
                        {
                            return Err(Diagnostic::new(
                                "E-ARITH-002",
                                right.line,
                                "shift amount must be from 0 to 63",
                            ));
                        }
                        if matches!(op, BinOp::Div | BinOp::Rem)
                            && matches!(right.kind, AgExprKind::Int(0))
                        {
                            return Err(Diagnostic::new(
                                "E-ARITH-001",
                                right.line,
                                "division by a literal zero always fails",
                            ));
                        }
                        if !matches!(l, AgType::U64 | AgType::I64) {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                "arithmetic requires integers",
                            ));
                        }
                        Ok(l)
                    }
                    BinOp::And | BinOp::Or => {
                        if l != AgType::Bool {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                "logical operators require `bool` operands",
                            ));
                        }
                        Ok(AgType::Bool)
                    }
                    _ => Ok(AgType::Bool),
                }
            }
            AgExprKind::Tuple(elems) => {
                let tys = self.check_args_no_suspend_after_linear(elems, false, env)?;
                Ok(AgType::Tuple(tys))
            }
            AgExprKind::CtorCall { ty, ctor, args } => {
                let Some(s) = self.structs.get(ty).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown linear struct `{ty}`"),
                    ));
                };
                let Some(cdef) = s.ctors.iter().find(|c| c.name == *ctor) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown constructor `{ty}::{ctor}`"),
                    ));
                };
                if args.len() != cdef.params.len() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("`{ty}::{ctor}` expects {} arg(s)", cdef.params.len()),
                    ));
                }
                let got_tys = self.check_args_no_suspend_after_linear(args, false, env)?;
                for ((got, (_, pt)), a) in got_tys.iter().zip(&cdef.params).zip(args) {
                    if got != pt {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            a.line,
                            "constructor arg mismatch",
                        ));
                    }
                }
                Ok(AgType::Linear(ty.clone()))
            }
            AgExprKind::Call { callee, args } => {
                if let Some(ext) = self.externs.get(callee).copied() {
                    if args.len() != ext.params.len() {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!("`{callee}` expects {} arg(s)", ext.params.len()),
                        ));
                    }
                    let got_tys = self.check_args_no_suspend_after_linear(args, false, env)?;
                    for ((got, (_, pt)), a) in got_tys.iter().zip(&ext.params).zip(args) {
                        if got != pt {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                a.line,
                                "argument type mismatch",
                            ));
                        }
                    }
                    return Ok(if ext.is_async {
                        AgType::LinearFuture(Box::new(ext.ret.clone()))
                    } else {
                        ext.ret.clone()
                    });
                }
                let Some(f) = self.fns.get(callee).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown function `{callee}`"),
                    ));
                };
                if args.len() != f.params.len() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("`{callee}` expects {} arg(s)", f.params.len()),
                    ));
                }
                let got_tys = self.check_args_no_suspend_after_linear(args, false, env)?;
                for ((got, p), a) in got_tys.iter().zip(&f.params).zip(args) {
                    if *got != p.ty {
                        return Err(Diagnostic::new("E-TYPE", a.line, "argument type mismatch"));
                    }
                }
                Ok(if f.is_async {
                    AgType::LinearFuture(Box::new(f.ret.clone()))
                } else {
                    f.ret.clone()
                })
            }
            AgExprKind::MethodCall { recv, method, args } => {
                let rty = self.consume_var(recv, env, expr.line)?;
                let AgType::Linear(lty) = rty else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("method `{method}` requires a linear receiver"),
                    ));
                };
                let Some(s) = self.structs.get(&lty).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown linear struct `{lty}`"),
                    ));
                };
                let Some(mdef) = s.methods.iter().find(|m| m.name == *method) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown method `{method}` on `{lty}`"),
                    ));
                };
                if args.len() != mdef.params.len() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("`{lty}::{method}` expects {} arg(s)", mdef.params.len()),
                    ));
                }
                // Receiver `recv` was ALREADY consumed/disarmed -> forbid `.await` in method args!
                let got_tys = self.check_args_no_suspend_after_linear(args, true, env)?;
                for ((got, (_, pt)), a) in got_tys.iter().zip(&mdef.params).zip(args) {
                    if got != pt {
                        return Err(Diagnostic::new("E-TYPE", a.line, "method arg mismatch"));
                    }
                }
                Ok(mdef.ret.clone())
            }
            AgExprKind::Await(inner) => {
                if self.in_cancel_handler {
                    return Err(Diagnostic::new(
                        "E-CANCEL-002",
                        expr.line,
                        "`.await` is forbidden inside `on cancel` / `LinearCancel` handlers",
                    ));
                }
                if !self.in_async {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`.await` is only allowed inside `async fn`",
                    ));
                }
                let fut_ty = self.check_expr(inner, env)?;
                let AgType::LinearFuture(out) = fut_ty else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`.await` requires an async future",
                    ));
                };
                env.check_all_live_linear_armed(expr.line)?;
                Ok(*out)
            }
            AgExprKind::Join(a, b) => {
                if !self.in_async {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`join` is only allowed inside `async fn`",
                    ));
                }
                let ta = self.consume_future(a, env, expr.line)?;
                let tb = self.consume_future(b, env, expr.line)?;
                if ta.is_linear() || tb.is_linear() {
                    return Err(Diagnostic::new(
                        "E-CANCEL-002",
                        expr.line,
                        "`join` outputs cannot be linear resources (partial-join cancellation would drop the completed result)",
                    ));
                }
                env.check_all_live_linear_armed(expr.line)?;
                Ok(AgType::Tuple(vec![ta, tb]))
            }
            AgExprKind::Race(a, b) => {
                if !self.in_async {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`race` is only allowed inside `async fn`",
                    ));
                }
                let ta = self.consume_future(a, env, expr.line)?;
                let tb = self.consume_future(b, env, expr.line)?;
                if ta != tb {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!(
                            "`race` branches must have identical output types: `{ta:?}` vs `{tb:?}`"
                        ),
                    ));
                }
                env.check_all_live_linear_armed(expr.line)?;
                Ok(ta)
            }
        }
    }
}

fn ag_block_always_returns(block: &AgBlock) -> bool {
    for s in &block.stmts {
        match &s.kind {
            AgStmtKind::Return(_) => return true,
            AgStmtKind::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } if ag_block_always_returns(then_branch) && ag_block_always_returns(eb) => {
                return true;
            }
            _ => {}
        }
    }
    false
}
