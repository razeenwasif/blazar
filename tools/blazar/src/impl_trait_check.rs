//! Phase 3a static checker for `impl Trait` via closures and general inline `impl Trait { ... }`.
//!
//! Enforces:
//! - Trait existence, method signature matching, and `Fn <: FnMut <: FnOnce` bounds (`E-TRAIT-003`)
//! - Capture mode inference (`&`, `&mut`, `move`) and `&self` immutability (`E-CAPTURE-001`)
//! - Transitive borrow-escape rejection on return-position `impl Trait` (`E-CAPTURE-002`)
//! - Single-concrete-type unification on return-position `impl Trait` (`E-IMPL-001`)
//! - Linear-resource capture propagation, function-boundary obligations, early-return / branch /
//!   shadowing safety, and single consumption (`E-LIN-001`, `E-LIN-002`)

use std::collections::{HashMap, HashSet};

use super::*;
use crate::impl_trait::*;

type CheckResult<T = ()> = std::result::Result<T, Diagnostic>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum AnonOrigin {
    None,
    Closure(usize),
    InlineImpl(usize),
    Param(String),
    Capture(String),
    FnReturn(String, Vec<AnonOrigin>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinearState {
    NotLinear,
    Live,
    Consumed(usize),
}

#[derive(Debug, Clone)]
struct VarInfo {
    ty: ItType,
    mutable: bool,
    is_param: bool,
    is_linear: bool,
    linear_state: LinearState,
    borrows_local: bool,
    origin: AnonOrigin,
    closure_kind: Option<FnKind>,
    moved_line: Option<usize>,
}

#[derive(Debug, Clone)]
struct ExprInfo {
    ty: ItType,
    is_linear: bool,
    borrows_local: bool,
    origin: AnonOrigin,
    closure_kind: Option<FnKind>,
}

impl ExprInfo {
    fn plain(ty: ItType) -> Self {
        let is_linear = ty.is_linear();
        Self {
            ty,
            is_linear,
            borrows_local: false,
            origin: AnonOrigin::None,
            closure_kind: None,
        }
    }
}

struct Env {
    scopes: Vec<HashMap<String, VarInfo>>,
}

impl Env {
    fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
        }
    }

    fn push(&mut self) {
        self.scopes.push(HashMap::new());
    }

    fn pop_and_check_linear(&mut self, line: usize) -> CheckResult {
        if let Some(scope) = self.scopes.pop() {
            for (name, info) in scope {
                if info.is_linear && info.linear_state == LinearState::Live {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        line,
                        format!("linear value `{name}` must be consumed before scope exit"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn check_all_linear_consumed(&self, line: usize) -> CheckResult {
        for scope in &self.scopes {
            for (name, info) in scope {
                if info.is_linear && info.linear_state == LinearState::Live {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        line,
                        format!("linear value `{name}` must be consumed before returning"),
                    ));
                }
            }
        }
        Ok(())
    }

    fn insert_checked(&mut self, name: String, info: VarInfo, line: usize) -> CheckResult {
        if let Some(top) = self.scopes.last_mut() {
            if let Some(prev) = top.get(&name)
                && prev.is_linear
                && prev.linear_state == LinearState::Live
            {
                return Err(Diagnostic::new(
                    "E-LIN-001",
                    line,
                    format!("cannot shadow unconsumed linear value `{name}`"),
                ));
            }
            top.insert(name, info);
        }
        Ok(())
    }

    fn get(&self, name: &str) -> Option<&VarInfo> {
        for scope in self.scopes.iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        None
    }

    fn get_mut(&mut self, name: &str) -> Option<&mut VarInfo> {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(v) = scope.get_mut(name) {
                return Some(v);
            }
        }
        None
    }

    fn snapshot(&self) -> Vec<(usize, String, LinearState, Option<usize>)> {
        let mut snap = Vec::new();
        for (idx, scope) in self.scopes.iter().enumerate() {
            for (name, info) in scope {
                snap.push((idx, name.clone(), info.linear_state, info.moved_line));
            }
        }
        snap.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        snap
    }

    fn restore(&mut self, snap: &[(usize, String, LinearState, Option<usize>)]) {
        for (idx, name, state, moved) in snap {
            if let Some(scope) = self.scopes.get_mut(*idx)
                && let Some(info) = scope.get_mut(name)
            {
                info.linear_state = *state;
                info.moved_line = *moved;
            }
        }
    }
}

/// Compare ONLY semantic linear liveness across branches (ignoring diagnostic line numbers
/// and ignoring non-linear `moved_line`).
fn linear_states_equal(
    a: &[(usize, String, LinearState, Option<usize>)],
    b: &[(usize, String, LinearState, Option<usize>)],
) -> bool {
    fn norm(s: &[(usize, String, LinearState, Option<usize>)]) -> Vec<(usize, &str, bool)> {
        s.iter()
            .filter(|(_, _, st, _)| *st != LinearState::NotLinear)
            .map(|(idx, n, st, _)| (*idx, n.as_str(), *st == LinearState::Live))
            .collect()
    }
    norm(a) == norm(b)
}

struct Checker<'a> {
    traits: HashMap<String, &'a ItTraitDef>,
    fns: HashMap<String, &'a ItFn>,
    linear_types: HashMap<String, &'a LinearType>,
    resolved_captures: HashMap<usize, Vec<ResolvedCapture>>,
    resolved_closures: HashMap<usize, ResolvedClosureSig>,
    mut_params: HashMap<String, HashSet<String>>,
    string_len_calls: HashSet<(usize, String)>,
    current_fn: String,
    current_ret: ItType,
    return_origin: Option<AnonOrigin>,
    in_loop: bool,
}

pub(super) fn verify(program: &mut Program) -> CheckResult {
    if program.impl_traits.is_empty() {
        return Ok(());
    }

    let mut traits = HashMap::new();
    let mut linear_types = HashMap::new();
    for lt in &program.linear_types {
        linear_types.insert(lt.name.clone(), lt);
    }

    for tr in &program.impl_traits.traits {
        if tr.methods.is_empty() {
            return Err(Diagnostic::new(
                "E-TRAIT-003",
                tr.line,
                format!("trait `{}` must declare at least one method", tr.name),
            ));
        }
        if tr.is_linear && !tr.methods.iter().any(|m| m.self_mode == SelfMode::Consume) {
            return Err(Diagnostic::new(
                "E-LIN-001",
                tr.line,
                format!(
                    "`linear trait {}` must declare at least one `consume fn` method",
                    tr.name
                ),
            ));
        }
        let mut seen = HashSet::new();
        for m in &tr.methods {
            if !seen.insert(m.name.as_str()) {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    m.line,
                    format!("duplicate method `{}` in trait `{}`", m.name, tr.name),
                ));
            }
            let mut pseen = HashSet::new();
            for (pn, _) in &m.params {
                if !pseen.insert(pn.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        m.line,
                        format!("duplicate parameter `{pn}` in method `{}`", m.name),
                    ));
                }
            }
        }
        traits.insert(tr.name.clone(), tr);
    }

    for tr in &program.impl_traits.traits {
        for m in &tr.methods {
            for (_, pty) in &m.params {
                validate_type(pty, m.line, &traits, &linear_types, false)?;
            }
            validate_type(&m.ret, m.line, &traits, &linear_types, false)?;
        }
    }

    let mut fns = HashMap::new();
    for f in &program.impl_traits.functions {
        let mut pseen = HashSet::new();
        for p in &f.params {
            if !pseen.insert(p.name.as_str()) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    p.line,
                    format!("duplicate parameter `{}` in `{}`", p.name, f.name),
                ));
            }
            validate_type(&p.ty, p.line, &traits, &linear_types, false)?;
        }
        validate_type(&f.ret, f.line, &traits, &linear_types, false)?;
        fns.insert(f.name.clone(), f);
    }

    let mut checker = Checker {
        traits,
        fns,
        linear_types,
        resolved_captures: HashMap::new(),
        resolved_closures: HashMap::new(),
        mut_params: HashMap::new(),
        string_len_calls: HashSet::new(),
        current_fn: String::new(),
        current_ret: ItType::Unit,
        return_origin: None,
        in_loop: false,
    };

    for f in &program.impl_traits.functions {
        checker.check_fn(f)?;
    }

    program.impl_traits.resolved_captures = checker.resolved_captures;
    program.impl_traits.resolved_closures = checker.resolved_closures;
    program.impl_traits.string_len_calls = checker.string_len_calls;
    program.impl_traits.mut_params = checker
        .mut_params
        .into_iter()
        .map(|(k, v)| {
            let mut list: Vec<_> = v.into_iter().collect();
            list.sort();
            (k, list)
        })
        .collect();

    Ok(())
}

fn validate_type(
    ty: &ItType,
    line: usize,
    traits: &HashMap<String, &ItTraitDef>,
    linear_types: &HashMap<String, &LinearType>,
    inside_fn_bound: bool,
) -> CheckResult {
    match ty {
        ItType::Unit | ItType::U64 | ItType::I64 | ItType::Bool | ItType::Str | ItType::String => {
            Ok(())
        }
        ItType::Tuple(elems) => {
            for e in elems {
                validate_type(e, line, traits, linear_types, inside_fn_bound)?;
            }
            Ok(())
        }
        ItType::Linear(name) => {
            if !linear_types.contains_key(name) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("unknown type `{name}`"),
                ));
            }
            Ok(())
        }
        ItType::ImplTrait(bound) => {
            if inside_fn_bound {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    line,
                    "nested `impl Trait` is not allowed inside `Fn` trait bounds",
                ));
            }
            match bound {
                ItBound::Fn { params, ret, .. } => {
                    for p in params {
                        validate_type(p, line, traits, linear_types, true)?;
                    }
                    validate_type(ret, line, traits, linear_types, true)
                }
                ItBound::Named(name) => {
                    if !traits.contains_key(name) {
                        return Err(Diagnostic::new(
                            "E-TRAIT-003",
                            line,
                            format!("unknown trait `{name}`"),
                        ));
                    }
                    Ok(())
                }
            }
        }
    }
}

impl<'a> Checker<'a> {
    fn mark_mut_param(&mut self, param_name: &str) {
        self.mut_params
            .entry(self.current_fn.clone())
            .or_default()
            .insert(param_name.to_string());
    }

    fn is_type_linear(&self, ty: &ItType) -> bool {
        match ty {
            ItType::Linear(_) => true,
            ItType::Tuple(elems) => elems.iter().any(|e| self.is_type_linear(e)),
            ItType::ImplTrait(ItBound::Fn {
                kind: FnKind::FnOnce,
                ..
            }) => true,
            ItType::ImplTrait(ItBound::Named(name)) => {
                self.traits.get(name).is_some_and(|t| t.is_linear)
            }
            _ => false,
        }
    }

    fn trait_is_consuming(&self, trait_name: &str) -> bool {
        self.traits
            .get(trait_name)
            .is_some_and(|tr| tr.methods.iter().any(|m| m.self_mode == SelfMode::Consume))
    }

    fn check_fn(&mut self, f: &ItFn) -> CheckResult {
        self.current_fn = f.name.clone();
        self.current_ret = f.ret.clone();
        self.return_origin = None;
        self.in_loop = false;

        let mut env = Env::new();
        for p in &f.params {
            let is_linear = self.is_type_linear(&p.ty);
            let closure_kind = match &p.ty {
                ItType::ImplTrait(ItBound::Fn { kind, .. }) => Some(*kind),
                _ => None,
            };
            let is_fn_mut = matches!(
                p.ty,
                ItType::ImplTrait(ItBound::Fn {
                    kind: FnKind::FnMut,
                    ..
                })
            );
            if p.mutable || is_fn_mut {
                self.mark_mut_param(&p.name);
            }
            env.insert_checked(
                p.name.clone(),
                VarInfo {
                    ty: p.ty.clone(),
                    mutable: p.mutable || matches!(p.ty, ItType::ImplTrait(_)),
                    is_param: true,
                    is_linear,
                    linear_state: if is_linear {
                        LinearState::Live
                    } else {
                        LinearState::NotLinear
                    },
                    borrows_local: false,
                    origin: AnonOrigin::Param(p.name.clone()),
                    closure_kind,
                    moved_line: None,
                },
                p.line,
            )?;
        }

        let expected = Some(&f.ret);
        let tail_info = self.check_block(&f.body, &mut env, expected, true, f.line)?;
        if let Some(tail) = &f.body.tail {
            if !expr_always_returns(tail) {
                self.check_return_value(&tail_info, f.line)?;
            }
        } else if f.ret != ItType::Unit && !block_always_returns(&f.body) {
            return Err(Diagnostic::new(
                "E-TYPE",
                f.line,
                format!("function `{}` must return `{:?}`", f.name, f.ret),
            ));
        }

        env.pop_and_check_linear(f.line)?;
        Ok(())
    }

    fn check_return_value(&mut self, info: &ExprInfo, line: usize) -> CheckResult {
        let expected = self.current_ret.clone();
        self.check_type_compat(&expected, info, line)?;

        if matches!(expected, ItType::ImplTrait(_)) {
            if info.borrows_local {
                return Err(Diagnostic::new(
                    "E-CAPTURE-002",
                    line,
                    "closure or inline `impl Trait` cannot escape with borrowed local captures",
                ));
            }
            match &self.return_origin {
                None => {
                    self.return_origin = Some(info.origin.clone());
                }
                Some(prev) => {
                    if *prev != info.origin {
                        return Err(Diagnostic::new(
                            "E-IMPL-001",
                            line,
                            "incompatible concrete types in `-> impl Trait` return paths",
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    fn check_type_compat(&self, expected: &ItType, actual: &ExprInfo, line: usize) -> CheckResult {
        match (expected, &actual.ty) {
            (
                ItType::ImplTrait(ItBound::Fn {
                    kind: req_kind,
                    params: req_params,
                    ret: req_ret,
                }),
                ItType::ImplTrait(ItBound::Fn {
                    kind: act_kind,
                    params: act_params,
                    ret: act_ret,
                }),
            ) => {
                let effective_kind = actual.closure_kind.unwrap_or(*act_kind);
                if !effective_kind.satisfies(*req_kind) {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        line,
                        format!(
                            "closure requires `{}` and does not satisfy `{}`",
                            effective_kind.rust_name(),
                            req_kind.rust_name()
                        ),
                    ));
                }
                if req_params != act_params || req_ret != act_ret {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        line,
                        "closure signature does not match `impl Fn` bound",
                    ));
                }
                Ok(())
            }
            (
                ItType::ImplTrait(ItBound::Named(req_trait)),
                ItType::ImplTrait(ItBound::Named(act_trait)),
            ) => {
                if req_trait != act_trait {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        line,
                        format!("expected `impl {req_trait}`, found `impl {act_trait}`"),
                    ));
                }
                Ok(())
            }
            (ItType::ImplTrait(_), _) => Err(Diagnostic::new(
                "E-TRAIT-003",
                line,
                "expression does not satisfy `impl Trait` bound",
            )),
            (a, b) if a == b => Ok(()),
            _ => Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!(
                    "type mismatch: expected `{expected:?}`, found `{:?}`",
                    actual.ty
                ),
            )),
        }
    }

    fn check_block(
        &mut self,
        block: &ItBlock,
        env: &mut Env,
        expected: Option<&ItType>,
        is_fn_root: bool,
        end_line: usize,
    ) -> CheckResult<ExprInfo> {
        if !is_fn_root {
            env.push();
        }
        for stmt in &block.stmts {
            self.check_stmt(stmt, env)?;
        }
        let result = if let Some(tail) = &block.tail {
            self.check_expr(tail, env, expected)?
        } else {
            ExprInfo::plain(ItType::Unit)
        };
        if !is_fn_root {
            env.pop_and_check_linear(end_line)?;
        }
        Ok(result)
    }

    fn check_stmt(&mut self, stmt: &ItStmt, env: &mut Env) -> CheckResult {
        match &stmt.kind {
            ItStmtKind::Let {
                mutable,
                name,
                ty,
                init,
            } => {
                let info = self.check_expr(init, env, ty.as_ref())?;
                let bound_ty = if let Some(ann) = ty {
                    self.check_type_compat(ann, &info, stmt.line)?;
                    ann.clone()
                } else {
                    info.ty.clone()
                };
                let is_linear = info.is_linear || self.is_type_linear(&bound_ty);
                env.insert_checked(
                    name.clone(),
                    VarInfo {
                        ty: bound_ty,
                        mutable: *mutable,
                        is_param: false,
                        is_linear,
                        linear_state: if is_linear {
                            LinearState::Live
                        } else {
                            LinearState::NotLinear
                        },
                        borrows_local: info.borrows_local,
                        origin: info.origin,
                        closure_kind: info.closure_kind,
                        moved_line: None,
                    },
                    stmt.line,
                )?;
                Ok(())
            }
            ItStmtKind::Assign { target, op, value } => {
                let (target_ty, target_mut, target_is_param) = {
                    let Some(v) = env.get(target) else {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            format!("undefined variable `{target}`"),
                        ));
                    };
                    if v.is_linear && v.linear_state == LinearState::Live && *op == AssignOp::Set {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            format!("cannot overwrite unconsumed linear value `{target}`"),
                        ));
                    }
                    (v.ty.clone(), v.mutable, v.is_param)
                };
                if !target_mut {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        stmt.line,
                        format!("cannot mutate immutable variable `{target}`"),
                    ));
                }
                if target_is_param {
                    self.mark_mut_param(target);
                }
                let val_info = self.check_expr(value, env, Some(&target_ty))?;
                match op {
                    AssignOp::Set => {
                        self.check_type_compat(&target_ty, &val_info, stmt.line)?;
                        if let Some(v) = env.get_mut(target) {
                            if v.is_linear {
                                v.linear_state = LinearState::Live;
                            }
                            v.moved_line = None;
                        }
                    }
                    AssignOp::AddAssign | AssignOp::SubAssign => {
                        if !matches!(target_ty, ItType::U64 | ItType::I64)
                            || val_info.ty != target_ty
                        {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                stmt.line,
                                "compound assignment requires matching integer operands",
                            ));
                        }
                    }
                }
                Ok(())
            }
            ItStmtKind::Expr(expr) => {
                let info = self.check_expr(expr, env, None)?;
                if info.is_linear {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        stmt.line,
                        "discarding a linear value without consuming it",
                    ));
                }
                Ok(())
            }
            ItStmtKind::Return(opt_expr) => {
                let expected = self.current_ret.clone();
                let info = if let Some(expr) = opt_expr {
                    self.check_expr(expr, env, Some(&expected))?
                } else {
                    ExprInfo::plain(ItType::Unit)
                };
                self.check_return_value(&info, stmt.line)?;
                // Early return MUST NOT leave any linear variable unconsumed!
                env.check_all_linear_consumed(stmt.line)?;
                Ok(())
            }
            ItStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let cinfo = self.check_expr(cond, env, Some(&ItType::Bool))?;
                if cinfo.ty != ItType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`if` condition must be `bool`",
                    ));
                }
                let before = env.snapshot();
                self.check_block(then_branch, env, None, false, stmt.line)?;
                let after_then = env.snapshot();
                let then_returns = block_always_returns(then_branch);

                if let Some(eb) = else_branch {
                    env.restore(&before);
                    self.check_block(eb, env, None, false, stmt.line)?;
                    let after_else = env.snapshot();
                    let else_returns = block_always_returns(eb);
                    if !then_returns
                        && !else_returns
                        && !linear_states_equal(&after_then, &after_else)
                    {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "inconsistent linear consumption across `if`/`else` branches",
                        ));
                    }
                    if then_returns && !else_returns {
                        env.restore(&after_else);
                    } else if !then_returns && else_returns {
                        env.restore(&after_then);
                    }
                } else if !then_returns && !linear_states_equal(&after_then, &before) {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        stmt.line,
                        "linear value consumed inside `if` without matching `else`",
                    ));
                } else if then_returns {
                    env.restore(&before);
                }
                Ok(())
            }
            ItStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let s = self.check_expr(start, env, Some(&ItType::U64))?;
                let e = self.check_expr(end, env, Some(&ItType::U64))?;
                if s.ty != ItType::U64 || e.ty != ItType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`for` range bounds must be `u64`",
                    ));
                }
                let before = env.snapshot();
                let prev_loop = self.in_loop;
                self.in_loop = true;
                env.push();
                env.insert_checked(
                    var.clone(),
                    VarInfo {
                        ty: ItType::U64,
                        mutable: false,
                        is_param: false,
                        is_linear: false,
                        linear_state: LinearState::NotLinear,
                        borrows_local: false,
                        origin: AnonOrigin::None,
                        closure_kind: None,
                        moved_line: None,
                    },
                    stmt.line,
                )?;
                for s in &body.stmts {
                    self.check_stmt(s, env)?;
                }
                if let Some(tail) = &body.tail {
                    let t = self.check_expr(tail, env, None)?;
                    if t.is_linear {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            stmt.line,
                            "discarding linear value in loop body",
                        ));
                    }
                }
                env.pop_and_check_linear(stmt.line)?;
                self.in_loop = prev_loop;
                let after = env.snapshot();
                if !linear_states_equal(&after, &before) {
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

    fn consume_var(&mut self, name: &str, env: &mut Env, line: usize) -> CheckResult<ExprInfo> {
        let Some(v) = env.get_mut(name) else {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("undefined variable `{name}`"),
            ));
        };
        if let Some(moved_at) = v.moved_line {
            return Err(Diagnostic::new(
                "E-LIN-002",
                line,
                format!("value `{name}` was already moved at line {moved_at}"),
            ));
        }
        if v.is_linear {
            if let LinearState::Consumed(at) = v.linear_state {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("linear value `{name}` was already consumed at line {at}"),
                ));
            }
            if self.in_loop {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("cannot consume linear value `{name}` inside a loop"),
                ));
            }
            v.linear_state = LinearState::Consumed(line);
        } else if !v.ty.is_copy() {
            v.moved_line = Some(line);
        }
        Ok(ExprInfo {
            ty: v.ty.clone(),
            is_linear: v.is_linear,
            borrows_local: v.borrows_local,
            origin: v.origin.clone(),
            closure_kind: v.closure_kind,
        })
    }

    fn check_expr(
        &mut self,
        expr: &ItExpr,
        env: &mut Env,
        expected: Option<&ItType>,
    ) -> CheckResult<ExprInfo> {
        match &expr.kind {
            ItExprKind::Int(_) => Ok(ExprInfo::plain(ItType::U64)),
            ItExprKind::Bool(_) => Ok(ExprInfo::plain(ItType::Bool)),
            ItExprKind::Str(_) => Ok(ExprInfo::plain(ItType::Str)),
            ItExprKind::Unit => Ok(ExprInfo::plain(ItType::Unit)),
            ItExprKind::StringNew | ItExprKind::StringFrom(_) => {
                Ok(ExprInfo::plain(ItType::String))
            }
            ItExprKind::Var(name) => self.consume_var(name, env, expr.line),
            ItExprKind::UnaryNot(inner) => {
                let info = self.check_expr(inner, env, Some(&ItType::Bool))?;
                if info.ty != ItType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`!` operator requires `bool`",
                    ));
                }
                Ok(ExprInfo::plain(ItType::Bool))
            }
            ItExprKind::BinOp { op, left, right } => {
                let l = self.check_expr(left, env, None)?;
                let r = self.check_expr(right, env, Some(&l.ty))?;
                if l.ty != r.ty {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "binary operator operands must have matching types",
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
                            && matches!(right.kind, ItExprKind::Int(n) if n >= 64)
                        {
                            return Err(Diagnostic::new(
                                "E-ARITH-002",
                                right.line,
                                "shift amount must be from 0 to 63",
                            ));
                        }
                        if matches!(op, BinOp::Div | BinOp::Rem)
                            && matches!(right.kind, ItExprKind::Int(0))
                        {
                            return Err(Diagnostic::new(
                                "E-ARITH-001",
                                right.line,
                                "division by a literal zero always fails",
                            ));
                        }
                        if !matches!(l.ty, ItType::U64 | ItType::I64) {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                "arithmetic operators require integer operands",
                            ));
                        }
                        Ok(ExprInfo::plain(l.ty))
                    }
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                        Ok(ExprInfo::plain(ItType::Bool))
                    }
                    BinOp::And | BinOp::Or => {
                        if l.ty != ItType::Bool {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                "logical operators require `bool` operands",
                            ));
                        }
                        Ok(ExprInfo::plain(ItType::Bool))
                    }
                }
            }
            ItExprKind::Tuple(elems) => {
                let mut tys = Vec::with_capacity(elems.len());
                let mut any_linear = false;
                let mut any_borrows = false;
                for e in elems {
                    let info = self.check_expr(e, env, None)?;
                    any_linear |= info.is_linear;
                    any_borrows |= info.borrows_local;
                    tys.push(info.ty);
                }
                Ok(ExprInfo {
                    ty: ItType::Tuple(tys),
                    is_linear: any_linear,
                    borrows_local: any_borrows,
                    origin: AnonOrigin::None,
                    closure_kind: None,
                })
            }
            ItExprKind::LinearNew { ty, ctor, arg } => {
                if !self.linear_types.contains_key(ty) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown linear type `{ty}`"),
                    ));
                }
                if ctor != "begin" && ctor != "new" {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unsupported constructor `{ty}::{ctor}`"),
                    ));
                }
                let a = self.check_expr(arg, env, Some(&ItType::U64))?;
                if a.ty != ItType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("`{ty}::{ctor}` expects a `u64` argument"),
                    ));
                }
                Ok(ExprInfo {
                    ty: ItType::Linear(ty.clone()),
                    is_linear: true,
                    borrows_local: false,
                    origin: AnonOrigin::None,
                    closure_kind: None,
                })
            }
            ItExprKind::Call { callee, args } => {
                if let Some(var) = env.get(callee).cloned() {
                    if let Some(moved_at) = var.moved_line {
                        return Err(Diagnostic::new(
                            "E-LIN-002",
                            expr.line,
                            format!("closure `{callee}` was already consumed at line {moved_at}"),
                        ));
                    }
                    if var.is_linear
                        && let LinearState::Consumed(at) = var.linear_state
                    {
                        return Err(Diagnostic::new(
                            "E-LIN-002",
                            expr.line,
                            format!("linear closure `{callee}` was already consumed at line {at}"),
                        ));
                    }
                    if let ItType::ImplTrait(ItBound::Fn { kind, params, ret }) = var.ty {
                        if args.len() != params.len() {
                            return Err(Diagnostic::new(
                                "E-TRAIT-003",
                                expr.line,
                                format!(
                                    "closure `{callee}` expects {} arguments, got {}",
                                    params.len(),
                                    args.len()
                                ),
                            ));
                        }
                        for (arg, expected_ty) in args.iter().zip(&params) {
                            let ainfo = self.check_expr(arg, env, Some(expected_ty))?;
                            self.check_type_compat(expected_ty, &ainfo, arg.line)?;
                        }
                        match kind {
                            FnKind::Fn => {}
                            FnKind::FnMut => {
                                if !var.mutable {
                                    return Err(Diagnostic::new(
                                        "E-CAPTURE-001",
                                        expr.line,
                                        format!(
                                            "calling `FnMut` closure `{callee}` requires `mut`"
                                        ),
                                    ));
                                }
                                if var.is_param {
                                    self.mark_mut_param(callee);
                                }
                            }
                            FnKind::FnOnce => {
                                if self.in_loop && var.is_linear {
                                    return Err(Diagnostic::new(
                                        "E-LIN-002",
                                        expr.line,
                                        format!(
                                            "cannot consume linear closure `{callee}` inside a loop"
                                        ),
                                    ));
                                }
                                if let Some(v) = env.get_mut(callee) {
                                    if v.is_linear {
                                        v.linear_state = LinearState::Consumed(expr.line);
                                    } else {
                                        v.moved_line = Some(expr.line);
                                    }
                                }
                            }
                        }
                        let ret_linear = self.is_type_linear(&ret);
                        return Ok(ExprInfo {
                            ty: *ret,
                            is_linear: ret_linear,
                            borrows_local: false,
                            origin: AnonOrigin::None,
                            closure_kind: None,
                        });
                    }
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("`{callee}` is not callable"),
                    ));
                }

                let Some(func) = self.fns.get(callee).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown function `{callee}`"),
                    ));
                };
                if args.len() != func.params.len() {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        expr.line,
                        format!(
                            "function `{callee}` expects {} arguments, got {}",
                            func.params.len(),
                            args.len()
                        ),
                    ));
                }
                let mut any_arg_borrows = false;
                let mut arg_origins = Vec::with_capacity(args.len());
                for (arg, param) in args.iter().zip(&func.params) {
                    let ainfo = self.check_expr(arg, env, Some(&param.ty))?;
                    self.check_type_compat(&param.ty, &ainfo, arg.line)?;
                    if ainfo.borrows_local {
                        any_arg_borrows = true;
                    }
                    if matches!(param.ty, ItType::ImplTrait(_)) {
                        arg_origins.push(ainfo.origin);
                    }
                }
                let ret_ty = func.ret.clone();
                let is_linear = self.is_type_linear(&ret_ty);
                let borrows_local = matches!(ret_ty, ItType::ImplTrait(_)) && any_arg_borrows;
                Ok(ExprInfo {
                    ty: ret_ty,
                    is_linear,
                    borrows_local,
                    origin: AnonOrigin::FnReturn(callee.clone(), arg_origins),
                    closure_kind: match &func.ret {
                        ItType::ImplTrait(ItBound::Fn { kind, .. }) => Some(*kind),
                        _ => None,
                    },
                })
            }
            ItExprKind::MethodCall { recv, method, args } => {
                let Some(var) = env.get(recv).cloned() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("undefined receiver `{recv}`"),
                    ));
                };
                if let Some(at) = var.moved_line {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        expr.line,
                        format!("receiver `{recv}` was already moved at line {at}"),
                    ));
                }
                if var.is_linear
                    && let LinearState::Consumed(at) = var.linear_state
                {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        expr.line,
                        format!("linear receiver `{recv}` was already consumed at line {at}"),
                    ));
                }
                match &var.ty {
                    ItType::String => match method.as_str() {
                        "push_str" => {
                            if !var.mutable {
                                return Err(Diagnostic::new(
                                    "E-CAPTURE-001",
                                    expr.line,
                                    format!("cannot mutate immutable `String` `{recv}`"),
                                ));
                            }
                            if var.is_param {
                                self.mark_mut_param(recv);
                            }
                            if args.len() != 1 {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    expr.line,
                                    "`push_str` expects 1 argument",
                                ));
                            }
                            let a = self.check_expr(&args[0], env, Some(&ItType::Str))?;
                            if a.ty != ItType::Str {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    expr.line,
                                    "`push_str` expects `&str`",
                                ));
                            }
                            Ok(ExprInfo::plain(ItType::Unit))
                        }
                        "len" => {
                            if !args.is_empty() {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    expr.line,
                                    "`len` takes no arguments",
                                ));
                            }
                            self.string_len_calls.insert((expr.line, recv.clone()));
                            Ok(ExprInfo::plain(ItType::U64))
                        }
                        _ => Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!("unknown method `{method}` on `String`"),
                        )),
                    },
                    ItType::Linear(lty) => {
                        let Some(def) = self.linear_types.get(lty).copied() else {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                format!("unknown linear type `{lty}`"),
                            ));
                        };
                        let Some((_, larg)) = def.methods.iter().find(|(m, _)| m == method) else {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                format!("unknown consuming method `{method}` on `{lty}`"),
                            ));
                        };
                        match larg {
                            LArg::None => {
                                if !args.is_empty() {
                                    return Err(Diagnostic::new(
                                        "E-TYPE",
                                        expr.line,
                                        format!("`{lty}::{method}` takes no arguments"),
                                    ));
                                }
                            }
                            LArg::Text => {
                                if args.len() != 1 {
                                    return Err(Diagnostic::new(
                                        "E-TYPE",
                                        expr.line,
                                        format!("`{lty}::{method}` expects 1 `&str` argument"),
                                    ));
                                }
                                let a = self.check_expr(&args[0], env, Some(&ItType::Str))?;
                                if a.ty != ItType::Str {
                                    return Err(Diagnostic::new(
                                        "E-TYPE",
                                        expr.line,
                                        format!("`{lty}::{method}` expects `&str`"),
                                    ));
                                }
                            }
                            LArg::Error => {
                                if args.len() != 1 {
                                    return Err(Diagnostic::new(
                                        "E-TYPE",
                                        expr.line,
                                        format!("`{lty}::{method}` expects 1 argument"),
                                    ));
                                }
                                self.check_expr(&args[0], env, None)?;
                            }
                        }
                        if self.in_loop {
                            return Err(Diagnostic::new(
                                "E-LIN-002",
                                expr.line,
                                format!("cannot consume linear value `{recv}` inside a loop"),
                            ));
                        }
                        if let Some(v) = env.get_mut(recv) {
                            v.linear_state = LinearState::Consumed(expr.line);
                        }
                        Ok(ExprInfo::plain(ItType::Unit))
                    }
                    ItType::ImplTrait(ItBound::Named(trait_name)) => {
                        let Some(tr) = self.traits.get(trait_name).copied() else {
                            return Err(Diagnostic::new(
                                "E-TRAIT-003",
                                expr.line,
                                format!("unknown trait `{trait_name}`"),
                            ));
                        };
                        let Some(msig) = tr.methods.iter().find(|m| m.name == *method) else {
                            return Err(Diagnostic::new(
                                "E-TRAIT-003",
                                expr.line,
                                format!("method `{method}` not found on trait `{trait_name}`"),
                            ));
                        };
                        if args.len() != msig.params.len() {
                            return Err(Diagnostic::new(
                                "E-TRAIT-003",
                                expr.line,
                                format!(
                                    "method `{method}` expects {} arguments, got {}",
                                    msig.params.len(),
                                    args.len()
                                ),
                            ));
                        }
                        for (arg, (_, pty)) in args.iter().zip(&msig.params) {
                            let a = self.check_expr(arg, env, Some(pty))?;
                            self.check_type_compat(pty, &a, arg.line)?;
                        }
                        match msig.self_mode {
                            SelfMode::Ref => {}
                            SelfMode::MutRef => {
                                if !var.mutable {
                                    return Err(Diagnostic::new(
                                        "E-CAPTURE-001",
                                        expr.line,
                                        format!(
                                            "calling `&mut self` method `{method}` on immutable `{recv}`"
                                        ),
                                    ));
                                }
                                if var.is_param {
                                    self.mark_mut_param(recv);
                                }
                            }
                            SelfMode::Consume => {
                                if self.in_loop && var.is_linear {
                                    return Err(Diagnostic::new(
                                        "E-LIN-002",
                                        expr.line,
                                        format!(
                                            "cannot consume linear value `{recv}` inside a loop"
                                        ),
                                    ));
                                }
                                if let Some(v) = env.get_mut(recv) {
                                    if v.is_linear {
                                        v.linear_state = LinearState::Consumed(expr.line);
                                    } else {
                                        v.moved_line = Some(expr.line);
                                    }
                                }
                            }
                        }
                        let ret_linear = self.is_type_linear(&msig.ret);
                        Ok(ExprInfo {
                            ty: msig.ret.clone(),
                            is_linear: ret_linear,
                            borrows_local: false,
                            origin: AnonOrigin::None,
                            closure_kind: None,
                        })
                    }
                    _ => Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("type `{:?}` has no method `{method}`", var.ty),
                    )),
                }
            }
            ItExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.check_expr(cond, env, Some(&ItType::Bool))?;
                if c.ty != ItType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`if` condition must be `bool`",
                    ));
                }
                let before = env.snapshot();
                let then_info = self.check_block(then_branch, env, expected, false, expr.line)?;
                let after_then = env.snapshot();
                let then_returns = block_always_returns(then_branch);

                let Some(eb) = else_branch else {
                    // Tail `if` without `else` MUST NOT consume any outer linear variable!
                    if !then_returns && !linear_states_equal(&after_then, &before) {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            expr.line,
                            "linear value consumed inside `if` without matching `else`",
                        ));
                    }
                    if then_returns {
                        env.restore(&before);
                    }
                    return Ok(ExprInfo::plain(ItType::Unit));
                };
                env.restore(&before);
                let else_info = self.check_block(eb, env, expected, false, expr.line)?;
                let after_else = env.snapshot();
                let else_returns = block_always_returns(eb);

                if !then_returns && !else_returns && !linear_states_equal(&after_then, &after_else)
                {
                    return Err(Diagnostic::new(
                        "E-LIN-001",
                        expr.line,
                        "inconsistent linear consumption across `if`/`else` branches",
                    ));
                }
                if then_returns && !else_returns {
                    env.restore(&after_else);
                } else if !then_returns && else_returns {
                    env.restore(&after_then);
                }
                if !then_returns && !else_returns {
                    if matches!(then_info.ty, ItType::ImplTrait(_))
                        && then_info.origin != else_info.origin
                    {
                        return Err(Diagnostic::new(
                            "E-IMPL-001",
                            expr.line,
                            "incompatible concrete types in `-> impl Trait` branches",
                        ));
                    }
                    if then_info.ty != else_info.ty {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "`if` and `else` branches must have the same type",
                        ));
                    }
                }
                Ok(then_info)
            }
            ItExprKind::Closure {
                site_id,
                is_move,
                params,
                ret,
                body,
            } => self.check_closure(
                *site_id,
                *is_move,
                params,
                ret.as_ref(),
                body,
                env,
                expected,
                expr.line,
            ),
            ItExprKind::InlineImpl {
                site_id,
                is_move,
                trait_name,
                methods,
            } => self.check_inline_impl(*site_id, *is_move, trait_name, methods, env, expr.line),
        }
    }

    /// Classify how a free variable `name` of type `outer.ty` is used according to `usage`.
    fn classify_var_usage(&self, name: &str, outer: &VarInfo, usage: &Usage) -> (bool, bool) {
        let mut is_mutated = usage.mutated.contains(name);
        let mut is_consumed = usage.consumed.contains(name);

        // If `name` was called as a closure `name(...)`
        if usage.called.contains(name)
            && let ItType::ImplTrait(ItBound::Fn { kind, .. }) = &outer.ty
        {
            match outer.closure_kind.unwrap_or(*kind) {
                FnKind::Fn => {}
                FnKind::FnMut => is_mutated = true,
                FnKind::FnOnce => is_consumed = true,
            }
        }
        // If methods were called on `name` (`name.m(...)`)
        if let Some(methods) = usage.methods.get(name) {
            for m in methods {
                match &outer.ty {
                    ItType::String => {
                        if m == "push_str" {
                            is_mutated = true;
                        }
                    }
                    ItType::Linear(_) => {
                        is_consumed = true;
                    }
                    ItType::ImplTrait(ItBound::Named(tname)) => {
                        if let Some(tr) = self.traits.get(tname)
                            && let Some(sig) = tr.methods.iter().find(|s| s.name == *m)
                        {
                            match sig.self_mode {
                                SelfMode::Ref => {}
                                SelfMode::MutRef => is_mutated = true,
                                SelfMode::Consume => is_consumed = true,
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        (is_mutated, is_consumed)
    }

    #[allow(clippy::too_many_arguments)]
    fn check_closure(
        &mut self,
        site_id: usize,
        is_move: bool,
        params: &[(String, Option<ItType>)],
        ret_ann: Option<&ItType>,
        body: &ItBlock,
        env: &mut Env,
        expected: Option<&ItType>,
        line: usize,
    ) -> CheckResult<ExprInfo> {
        let expected_fn = match expected {
            Some(ItType::ImplTrait(ItBound::Fn {
                kind,
                params: ep,
                ret: er,
            })) => Some((*kind, ep.clone(), (**er).clone())),
            _ => None,
        };

        let mut resolved_params = Vec::with_capacity(params.len());
        if let Some((_, ref ep, _)) = expected_fn
            && ep.len() != params.len()
        {
            return Err(Diagnostic::new(
                "E-TRAIT-003",
                line,
                format!(
                    "closure has {} parameter(s), expected {}",
                    params.len(),
                    ep.len()
                ),
            ));
        }
        for (idx, (pname, pty)) in params.iter().enumerate() {
            let ty = if let Some(t) = pty {
                validate_type(t, line, &self.traits, &self.linear_types, true)?;
                t.clone()
            } else if let Some((_, ref ep, _)) = expected_fn {
                ep[idx].clone()
            } else {
                ItType::U64
            };
            resolved_params.push((pname.clone(), ty));
        }

        let expected_ret = ret_ann
            .cloned()
            .or_else(|| expected_fn.as_ref().map(|(_, _, r)| r.clone()));

        let mut initial_bound: HashSet<String> =
            resolved_params.iter().map(|(n, _)| n.clone()).collect();
        let usage = collect_block_usage(body, &mut initial_bound);

        let mut captures = Vec::new();
        let mut captures_linear = false;
        let mut mutates_capture = false;
        let mut consumes_non_copy_capture = false;
        let mut borrows_local = false;

        for name in &usage.order {
            let Some(outer) = env.get(name).cloned() else {
                continue;
            };
            if let Some(at) = outer.moved_line {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("value `{name}` was already moved at line {at}"),
                ));
            }
            let (is_mutated, is_consumed) = self.classify_var_usage(name, &outer, &usage);

            // Transitive borrow-escape propagation!
            if outer.borrows_local {
                borrows_local = true;
            }

            if outer.is_linear {
                if let LinearState::Consumed(at) = outer.linear_state {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        line,
                        format!("linear value `{name}` was already consumed at line {at}"),
                    ));
                }
                if self.in_loop {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        line,
                        format!("cannot capture linear value `{name}` inside a loop"),
                    ));
                }
                if let Some(v) = env.get_mut(name) {
                    v.linear_state = LinearState::Consumed(line);
                }
                captures_linear = true;
                consumes_non_copy_capture = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::Move,
                });
            } else if is_move {
                if !outer.ty.is_copy() {
                    if let Some(v) = env.get_mut(name) {
                        v.moved_line = Some(line);
                    }
                    if is_consumed {
                        consumes_non_copy_capture = true;
                    }
                }
                if is_mutated {
                    mutates_capture = true;
                }
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::Move,
                });
            } else if is_mutated {
                if !outer.mutable {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        line,
                        format!("cannot mutably capture immutable local `{name}`"),
                    ));
                }
                mutates_capture = true;
                borrows_local = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::MutRef,
                });
            } else if !outer.ty.is_copy() && is_consumed {
                consumes_non_copy_capture = true;
                if let Some(v) = env.get_mut(name) {
                    v.moved_line = Some(line);
                }
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::Move,
                });
            } else {
                borrows_local = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::SharedRef,
                });
            }
        }

        let mut inner_env = Env::new();
        for cap in &captures {
            let outer_info = env.get(&cap.name);
            let cap_linear =
                self.is_type_linear(&cap.ty) || outer_info.is_some_and(|v| v.is_linear);
            let cap_mutable = matches!(cap.mode, CaptureMode::MutRef)
                || (matches!(cap.mode, CaptureMode::Move) && outer_info.is_some_and(|v| v.mutable));
            inner_env.insert_checked(
                cap.name.clone(),
                VarInfo {
                    ty: cap.ty.clone(),
                    mutable: cap_mutable,
                    is_param: false,
                    is_linear: cap_linear,
                    linear_state: if cap_linear {
                        LinearState::Live
                    } else {
                        LinearState::NotLinear
                    },
                    borrows_local: outer_info.is_some_and(|v| v.borrows_local),
                    origin: AnonOrigin::Capture(cap.name.clone()),
                    closure_kind: outer_info.and_then(|v| v.closure_kind).or({
                        match &cap.ty {
                            ItType::ImplTrait(ItBound::Fn { kind, .. }) => Some(*kind),
                            _ => None,
                        }
                    }),
                    moved_line: None,
                },
                line,
            )?;
        }
        for (pname, pty) in &resolved_params {
            let p_linear = self.is_type_linear(pty);
            inner_env.insert_checked(
                pname.clone(),
                VarInfo {
                    ty: pty.clone(),
                    mutable: false,
                    is_param: false,
                    is_linear: p_linear,
                    linear_state: if p_linear {
                        LinearState::Live
                    } else {
                        LinearState::NotLinear
                    },
                    borrows_local: false,
                    origin: AnonOrigin::Param(pname.clone()),
                    closure_kind: None,
                    moved_line: None,
                },
                line,
            )?;
        }

        let saved_ret = std::mem::replace(
            &mut self.current_ret,
            expected_ret.clone().unwrap_or(ItType::Unit),
        );
        let saved_origin = self.return_origin.take();
        let saved_loop = self.in_loop;
        self.in_loop = false;

        let body_info =
            self.check_block(body, &mut inner_env, expected_ret.as_ref(), true, line)?;
        if let Some(exp_r) = &expected_ret {
            if body.tail.is_some() {
                self.check_type_compat(exp_r, &body_info, line)?;
            } else if *exp_r != ItType::Unit && !block_always_returns(body) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("closure must return `{exp_r:?}`"),
                ));
            }
        }
        inner_env.pop_and_check_linear(line)?;

        self.in_loop = saved_loop;
        self.return_origin = saved_origin;
        self.current_ret = saved_ret;

        let actual_ret = expected_ret.unwrap_or_else(|| body_info.ty.clone());

        let inferred_kind = if captures_linear || consumes_non_copy_capture {
            FnKind::FnOnce
        } else if mutates_capture {
            FnKind::FnMut
        } else {
            FnKind::Fn
        };

        let effective_move = is_move || captures_linear;
        self.resolved_captures.insert(site_id, captures);
        self.resolved_closures.insert(
            site_id,
            ResolvedClosureSig {
                params: resolved_params.clone(),
                ret: actual_ret.clone(),
                kind: inferred_kind,
                is_move: effective_move,
            },
        );

        let bound_kind = expected_fn
            .as_ref()
            .map(|(k, _, _)| *k)
            .unwrap_or(inferred_kind);

        if let Some((req_kind, _, _)) = &expected_fn
            && !inferred_kind.satisfies(*req_kind)
        {
            return Err(Diagnostic::new(
                "E-TRAIT-003",
                line,
                format!(
                    "closure requires `{}` and does not satisfy `{}`",
                    inferred_kind.rust_name(),
                    req_kind.rust_name()
                ),
            ));
        }

        Ok(ExprInfo {
            ty: ItType::ImplTrait(ItBound::Fn {
                kind: bound_kind,
                params: resolved_params.into_iter().map(|(_, t)| t).collect(),
                ret: Box::new(actual_ret),
            }),
            is_linear: captures_linear,
            borrows_local,
            origin: AnonOrigin::Closure(site_id),
            closure_kind: Some(inferred_kind),
        })
    }

    fn check_inline_impl(
        &mut self,
        site_id: usize,
        is_move: bool,
        trait_name: &str,
        methods: &[InlineMethod],
        env: &mut Env,
        line: usize,
    ) -> CheckResult<ExprInfo> {
        let Some(tr) = self.traits.get(trait_name).copied() else {
            return Err(Diagnostic::new(
                "E-TRAIT-003",
                line,
                format!("unknown trait `{trait_name}`"),
            ));
        };

        if methods.len() != tr.methods.len() {
            return Err(Diagnostic::new(
                "E-TRAIT-003",
                line,
                format!(
                    "inline `impl {trait_name}` must implement all {} method(s), found {}",
                    tr.methods.len(),
                    methods.len()
                ),
            ));
        }
        let mut seen = HashSet::new();
        for m in methods {
            if !seen.insert(m.name.as_str()) {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    m.line,
                    format!(
                        "duplicate method `{}` in inline `impl {trait_name}`",
                        m.name
                    ),
                ));
            }
            let Some(sig) = tr.methods.iter().find(|s| s.name == m.name) else {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    m.line,
                    format!("method `{}` is not part of trait `{trait_name}`", m.name),
                ));
            };
            if m.self_mode != sig.self_mode
                || m.params.len() != sig.params.len()
                || m.ret != sig.ret
                || m.params
                    .iter()
                    .zip(&sig.params)
                    .any(|((_, a), (_, b))| a != b)
            {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    m.line,
                    format!(
                        "method `{}` signature does not match trait `{trait_name}`",
                        m.name
                    ),
                ));
            }
        }

        let mut all_order = Vec::new();
        let mut all_seen = HashSet::new();
        let mut method_usages = Vec::with_capacity(methods.len());
        for m in methods {
            let mut bound: HashSet<String> = m.params.iter().map(|(n, _)| n.clone()).collect();
            let usage = collect_block_usage(&m.body, &mut bound);
            for n in &usage.order {
                if all_seen.insert(n.clone()) {
                    all_order.push(n.clone());
                }
            }
            method_usages.push((m.self_mode, usage));
        }

        let mut captures = Vec::new();
        let mut captures_linear = false;
        let mut borrows_local = false;

        for name in &all_order {
            let Some(outer) = env.get(name).cloned() else {
                continue;
            };
            if let Some(at) = outer.moved_line {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!("value `{name}` was already moved at line {at}"),
                ));
            }
            if outer.borrows_local {
                borrows_local = true;
            }

            let mut any_mutated = false;
            let mut ref_mutated = false;
            let mut any_consumed = false;
            let mut non_consume_consumed = false;

            for (smode, u) in &method_usages {
                let (mutated, consumed) = self.classify_var_usage(name, &outer, u);
                if mutated {
                    any_mutated = true;
                    if *smode == SelfMode::Ref {
                        ref_mutated = true;
                    }
                }
                if consumed {
                    any_consumed = true;
                    if *smode != SelfMode::Consume {
                        non_consume_consumed = true;
                    }
                }
            }

            if ref_mutated {
                return Err(Diagnostic::new(
                    "E-CAPTURE-001",
                    line,
                    format!("cannot mutate captured variable `{name}` in `&self` method"),
                ));
            }
            if non_consume_consumed && !outer.ty.is_copy() {
                return Err(Diagnostic::new(
                    "E-LIN-002",
                    line,
                    format!(
                        "cannot consume non-Copy capture `{name}` inside `&self` or `&mut self` method"
                    ),
                ));
            }

            if outer.is_linear {
                if let LinearState::Consumed(at) = outer.linear_state {
                    return Err(Diagnostic::new(
                        "E-LIN-002",
                        line,
                        format!("linear value `{name}` was already consumed at line {at}"),
                    ));
                }
                if let Some(v) = env.get_mut(name) {
                    v.linear_state = LinearState::Consumed(line);
                }
                captures_linear = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::Move,
                });
            } else if is_move || (!outer.ty.is_copy() && any_consumed) {
                if !outer.ty.is_copy()
                    && let Some(v) = env.get_mut(name)
                {
                    v.moved_line = Some(line);
                }
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::Move,
                });
            } else if any_mutated {
                if !outer.mutable {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        line,
                        format!("cannot mutably capture immutable local `{name}`"),
                    ));
                }
                borrows_local = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::MutRef,
                });
            } else {
                borrows_local = true;
                captures.push(ResolvedCapture {
                    name: name.clone(),
                    ty: outer.ty.clone(),
                    mode: CaptureMode::SharedRef,
                });
            }
        }

        if captures_linear && !self.trait_is_consuming(trait_name) {
            return Err(Diagnostic::new(
                "E-LIN-001",
                line,
                format!(
                    "inline `impl {trait_name}` captures a linear value but `{trait_name}` has no `consume fn` method"
                ),
            ));
        }

        for m in methods {
            let mut inner_env = Env::new();
            for cap in &captures {
                let outer_info = env.get(&cap.name);
                let cap_linear =
                    self.is_type_linear(&cap.ty) || outer_info.is_some_and(|v| v.is_linear);
                let cap_mutable = m.self_mode != SelfMode::Ref
                    && matches!(cap.mode, CaptureMode::MutRef | CaptureMode::Move);
                inner_env.insert_checked(
                    cap.name.clone(),
                    VarInfo {
                        ty: cap.ty.clone(),
                        mutable: cap_mutable,
                        is_param: false,
                        is_linear: cap_linear && m.self_mode == SelfMode::Consume,
                        linear_state: if cap_linear && m.self_mode == SelfMode::Consume {
                            LinearState::Live
                        } else {
                            LinearState::NotLinear
                        },
                        borrows_local: outer_info.is_some_and(|v| v.borrows_local),
                        origin: AnonOrigin::Capture(cap.name.clone()),
                        closure_kind: outer_info.and_then(|v| v.closure_kind),
                        moved_line: None,
                    },
                    m.line,
                )?;
            }
            for (pname, pty) in &m.params {
                let p_linear = self.is_type_linear(pty);
                inner_env.insert_checked(
                    pname.clone(),
                    VarInfo {
                        ty: pty.clone(),
                        mutable: false,
                        is_param: false,
                        is_linear: p_linear,
                        linear_state: if p_linear {
                            LinearState::Live
                        } else {
                            LinearState::NotLinear
                        },
                        borrows_local: false,
                        origin: AnonOrigin::Param(pname.clone()),
                        closure_kind: None,
                        moved_line: None,
                    },
                    m.line,
                )?;
            }

            let saved_ret = std::mem::replace(&mut self.current_ret, m.ret.clone());
            let saved_origin = self.return_origin.take();
            let saved_loop = self.in_loop;
            self.in_loop = false;

            let body_info =
                self.check_block(&m.body, &mut inner_env, Some(&m.ret), true, m.line)?;
            if m.body.tail.is_some() {
                self.check_type_compat(&m.ret, &body_info, m.line)?;
            } else if m.ret != ItType::Unit && !block_always_returns(&m.body) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    m.line,
                    format!("method `{}` must return `{:?}`", m.name, m.ret),
                ));
            }
            inner_env.pop_and_check_linear(m.line)?;

            self.in_loop = saved_loop;
            self.return_origin = saved_origin;
            self.current_ret = saved_ret;
        }

        self.resolved_captures.insert(site_id, captures);

        Ok(ExprInfo {
            ty: ItType::ImplTrait(ItBound::Named(trait_name.to_string())),
            is_linear: captures_linear || tr.is_linear,
            borrows_local,
            origin: AnonOrigin::InlineImpl(site_id),
            closure_kind: None,
        })
    }
}

fn expr_always_returns(expr: &ItExpr) -> bool {
    match &expr.kind {
        ItExprKind::If {
            then_branch,
            else_branch: Some(eb),
            ..
        } => block_always_returns(then_branch) && block_always_returns(eb),
        _ => false,
    }
}

fn block_always_returns(block: &ItBlock) -> bool {
    for stmt in &block.stmts {
        match &stmt.kind {
            ItStmtKind::Return(_) => return true,
            ItStmtKind::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } if block_always_returns(then_branch) && block_always_returns(eb) => return true,
            _ => {}
        }
    }
    block.tail.as_deref().is_some_and(expr_always_returns)
}

#[derive(Default)]
struct Usage {
    order: Vec<String>,
    seen: HashSet<String>,
    mutated: HashSet<String>,
    consumed: HashSet<String>,
    called: HashSet<String>,
    methods: HashMap<String, HashSet<String>>,
}

impl Usage {
    fn touch(&mut self, name: &str, bound: &HashSet<String>) {
        if !bound.contains(name) && self.seen.insert(name.to_string()) {
            self.order.push(name.to_string());
        }
    }
}

fn collect_block_usage(block: &ItBlock, bound: &mut HashSet<String>) -> Usage {
    let mut u = Usage::default();
    let mut local_bound = bound.clone();
    for stmt in &block.stmts {
        collect_stmt_usage(stmt, &mut local_bound, &mut u);
    }
    if let Some(tail) = &block.tail {
        collect_expr_usage(tail, &local_bound, &mut u, true);
    }
    u
}

fn collect_stmt_usage(stmt: &ItStmt, bound: &mut HashSet<String>, u: &mut Usage) {
    match &stmt.kind {
        ItStmtKind::Let { name, init, .. } => {
            collect_expr_usage(init, bound, u, true);
            bound.insert(name.clone());
        }
        ItStmtKind::Assign { target, value, .. } => {
            u.touch(target, bound);
            if !bound.contains(target) {
                u.mutated.insert(target.clone());
            }
            collect_expr_usage(value, bound, u, true);
        }
        ItStmtKind::Expr(e) => collect_expr_usage(e, bound, u, true),
        ItStmtKind::Return(Some(e)) => collect_expr_usage(e, bound, u, true),
        ItStmtKind::Return(None) => {}
        ItStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr_usage(cond, bound, u, false);
            let mut tb = bound.clone();
            for s in &then_branch.stmts {
                collect_stmt_usage(s, &mut tb, u);
            }
            if let Some(t) = &then_branch.tail {
                collect_expr_usage(t, &tb, u, true);
            }
            if let Some(eb) = else_branch {
                let mut eb_bound = bound.clone();
                for s in &eb.stmts {
                    collect_stmt_usage(s, &mut eb_bound, u);
                }
                if let Some(t) = &eb.tail {
                    collect_expr_usage(t, &eb_bound, u, true);
                }
            }
        }
        ItStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            collect_expr_usage(start, bound, u, false);
            collect_expr_usage(end, bound, u, false);
            let mut lb = bound.clone();
            lb.insert(var.clone());
            for s in &body.stmts {
                collect_stmt_usage(s, &mut lb, u);
            }
            if let Some(t) = &body.tail {
                collect_expr_usage(t, &lb, u, true);
            }
        }
    }
}

fn collect_expr_usage(expr: &ItExpr, bound: &HashSet<String>, u: &mut Usage, by_value: bool) {
    match &expr.kind {
        ItExprKind::Int(_)
        | ItExprKind::Bool(_)
        | ItExprKind::Str(_)
        | ItExprKind::Unit
        | ItExprKind::StringNew
        | ItExprKind::StringFrom(_) => {}
        ItExprKind::Var(name) => {
            u.touch(name, bound);
            if by_value && !bound.contains(name) {
                u.consumed.insert(name.clone());
            }
        }
        ItExprKind::UnaryNot(e) => collect_expr_usage(e, bound, u, false),
        ItExprKind::BinOp { left, right, .. } => {
            collect_expr_usage(left, bound, u, false);
            collect_expr_usage(right, bound, u, false);
        }
        ItExprKind::Tuple(elems) => {
            for e in elems {
                collect_expr_usage(e, bound, u, true);
            }
        }
        ItExprKind::LinearNew { arg, .. } => collect_expr_usage(arg, bound, u, false),
        ItExprKind::Call { callee, args } => {
            u.touch(callee, bound);
            if !bound.contains(callee) {
                u.called.insert(callee.clone());
            }
            for a in args {
                collect_expr_usage(a, bound, u, true);
            }
        }
        ItExprKind::MethodCall { recv, method, args } => {
            u.touch(recv, bound);
            if !bound.contains(recv) {
                u.methods
                    .entry(recv.clone())
                    .or_default()
                    .insert(method.clone());
            }
            for a in args {
                collect_expr_usage(a, bound, u, true);
            }
        }
        ItExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr_usage(cond, bound, u, false);
            let mut tb = bound.clone();
            for s in &then_branch.stmts {
                collect_stmt_usage(s, &mut tb, u);
            }
            if let Some(t) = &then_branch.tail {
                collect_expr_usage(t, &tb, u, true);
            }
            if let Some(eb) = else_branch {
                let mut ebd = bound.clone();
                for s in &eb.stmts {
                    collect_stmt_usage(s, &mut ebd, u);
                }
                if let Some(t) = &eb.tail {
                    collect_expr_usage(t, &ebd, u, true);
                }
            }
        }
        ItExprKind::Closure { params, body, .. } => {
            let mut cb = bound.clone();
            for (p, _) in params {
                cb.insert(p.clone());
            }
            for s in &body.stmts {
                collect_stmt_usage(s, &mut cb, u);
            }
            if let Some(t) = &body.tail {
                collect_expr_usage(t, &cb, u, true);
            }
        }
        ItExprKind::InlineImpl { methods, .. } => {
            for m in methods {
                let mut mb = bound.clone();
                for (p, _) in &m.params {
                    mb.insert(p.clone());
                }
                for s in &m.body.stmts {
                    collect_stmt_usage(s, &mut mb, u);
                }
                if let Some(t) = &m.body.tail {
                    collect_expr_usage(t, &mb, u, true);
                }
            }
        }
    }
}
