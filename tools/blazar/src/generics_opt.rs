//! Phase 3f compiler-driven optimization passes on monomorphized `MonoPlan`.
//!
//! Passes (semantics-preserving, zero `unsafe`, debug/`-O` parity safe):
//! 1. Checked constant folding & algebraic identities (`+ 0`, `- 0`, `* 1`, `* 0` on pure ops),
//!    plus constant `if` branch pruning and empty `for a..b` (`a >= b`) loop pruning.
//! 2. Adjacent `Bytes::extend_str` string-literal fusion.
//! 3. Loop-driven & straight-line capacity hoisting (`Vec::new()` / `Bytes::new()` ->
//!    `with_capacity(...)`), guarded so programs observing `.capacity()` are untouched.
//! 4. Dead pure-binding & dead local pure-collection elimination (respecting shadowing).

use std::collections::{HashMap, HashSet};

use crate::generics::*;
use crate::impl_trait::BinOp;

/// Summary of Phase 3f compiler optimizations applied to a `MonoPlan`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct OptStats {
    pub const_folds: usize,
    pub branches_pruned: usize,
    pub empty_loops_pruned: usize,
    pub capacities_hoisted: usize,
    pub bytes_extends_fused: usize,
    pub dead_bindings_eliminated: usize,
}

impl OptStats {
    pub fn total(&self) -> usize {
        self.const_folds
            + self.branches_pruned
            + self.empty_loops_pruned
            + self.capacities_hoisted
            + self.bytes_extends_fused
            + self.dead_bindings_eliminated
    }
}

pub(crate) fn optimize(plan: &mut MonoPlan) -> OptStats {
    let mut stats = OptStats::default();
    for imp in &mut plan.impls {
        for m in &mut imp.methods {
            optimize_block(&mut m.body, &mut stats);
        }
    }
    for f in &mut plan.functions {
        optimize_block(&mut f.body, &mut stats);
    }
    stats
}

fn optimize_block(block: &mut GBlock, stats: &mut OptStats) {
    // Run up to 4 fixed-point iterations (each pass is strictly monotonic).
    for _ in 0..4 {
        let before = stats.total();
        fold_block(block, stats);
        fuse_bytes_extends(block, stats);
        hoist_capacities(block, stats);
        eliminate_dead_bindings(block, stats);
        if stats.total() == before {
            break;
        }
    }
}

// ------------------------------------------------ Pass 1: Const Folding & Pruning

fn fold_block(block: &mut GBlock, stats: &mut OptStats) {
    let old_stmts = std::mem::take(&mut block.stmts);
    let mut new_stmts = Vec::with_capacity(old_stmts.len());
    for mut stmt in old_stmts {
        match &mut stmt.kind {
            GStmtKind::Let { init, .. } => {
                fold_expr(init, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::Assign { value, .. } => {
                fold_expr(value, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::Expr(e) => {
                fold_expr(e, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::Return(opt) => {
                if let Some(e) = opt {
                    fold_expr(e, stats);
                }
                new_stmts.push(stmt);
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                fold_expr(cond, stats);
                fold_block(then_branch, stats);
                if let Some(eb) = else_branch {
                    fold_block(eb, stats);
                }
                match cond.kind {
                    GExprKind::Bool(true)
                        if block_is_splice_safe(then_branch)
                            && !block_contains_return(then_branch) =>
                    {
                        stats.branches_pruned += 1;
                        new_stmts.extend(std::mem::take(&mut then_branch.stmts));
                        if let Some(tail) = then_branch.tail.take() {
                            new_stmts.push(GStmt {
                                line: tail.line,
                                kind: GStmtKind::Expr(*tail),
                            });
                        }
                    }
                    GExprKind::Bool(false) => {
                        if let Some(eb) = else_branch {
                            if block_is_splice_safe(eb) && !block_contains_return(eb) {
                                stats.branches_pruned += 1;
                                new_stmts.extend(std::mem::take(&mut eb.stmts));
                                if let Some(tail) = eb.tail.take() {
                                    new_stmts.push(GStmt {
                                        line: tail.line,
                                        kind: GStmtKind::Expr(*tail),
                                    });
                                }
                            } else {
                                new_stmts.push(stmt);
                            }
                        } else {
                            stats.branches_pruned += 1;
                        }
                    }
                    _ => new_stmts.push(stmt),
                }
            }
            GStmtKind::ForRange {
                start, end, body, ..
            } => {
                fold_expr(start, stats);
                fold_expr(end, stats);
                fold_block(body, stats);
                let is_empty = match (&start.kind, &end.kind) {
                    (GExprKind::Int(s), GExprKind::Int(e)) => *s >= *e,
                    (
                        GExprKind::TypedInt { value: s, .. },
                        GExprKind::TypedInt { value: e, .. },
                    ) => *s >= *e,
                    _ => false,
                };
                if is_empty {
                    stats.empty_loops_pruned += 1;
                } else {
                    new_stmts.push(stmt);
                }
            }
            GStmtKind::While { cond, body } => {
                fold_expr(cond, stats);
                fold_block(body, stats);
                if matches!(cond.kind, GExprKind::Bool(false)) {
                    stats.empty_loops_pruned += 1;
                } else {
                    new_stmts.push(stmt);
                }
            }
            GStmtKind::Break | GStmtKind::Continue => {
                new_stmts.push(stmt);
            }
            GStmtKind::Defer(body) | GStmtKind::Scope(body) | GStmtKind::Spawn { body, .. } => {
                fold_block(body, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::Select { arms } => {
                for arm in arms.iter_mut() {
                    match arm {
                        GSelectArm::Recv { chan, body, .. } => {
                            fold_expr(chan, stats);
                            fold_block(body, stats);
                        }
                        GSelectArm::Timeout { ms, body, .. } => {
                            fold_expr(ms, stats);
                            fold_block(body, stats);
                        }
                        GSelectArm::Default { body, .. } => fold_block(body, stats),
                    }
                }
                new_stmts.push(stmt);
            }
            GStmtKind::Assert { cond } => {
                fold_expr(cond, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::AssertEq { left, right } => {
                fold_expr(left, stats);
                fold_expr(right, stats);
                new_stmts.push(stmt);
            }
            GStmtKind::Println(e) => {
                fold_expr(e, stats);
                new_stmts.push(stmt);
            }
        }
    }
    block.stmts = new_stmts;
    if let Some(tail) = &mut block.tail {
        fold_expr(tail, stats);
    }
}

/// A `let` would leak into the enclosing block, and a `defer` would run at its end instead.
fn block_is_splice_safe(block: &GBlock) -> bool {
    block
        .stmts
        .iter()
        .all(|s| !matches!(s.kind, GStmtKind::Let { .. } | GStmtKind::Defer(_)))
}

fn fold_expr(expr: &mut GExpr, stats: &mut OptStats) {
    match &mut expr.kind {
        GExprKind::FieldAccess { base, .. } => fold_expr(base, stats),
        GExprKind::UnaryNot(inner) => {
            fold_expr(inner, stats);
            if let GExprKind::Bool(b) = inner.kind {
                expr.kind = GExprKind::Bool(!b);
                stats.const_folds += 1;
            }
        }
        GExprKind::UnaryNeg(inner) => {
            fold_expr(inner, stats);
            if let GExprKind::TypedInt { value, ty } = &inner.kind {
                let negated = match ty {
                    GType::I32 => i32::try_from(*value)
                        .ok()
                        .and_then(i32::checked_neg)
                        .map(i128::from),
                    GType::I64 => i64::try_from(*value)
                        .ok()
                        .and_then(i64::checked_neg)
                        .map(i128::from),
                    _ => None,
                };
                if let Some(nv) = negated {
                    expr.kind = GExprKind::TypedInt {
                        value: nv,
                        ty: ty.clone(),
                    };
                    stats.const_folds += 1;
                }
            }
        }
        GExprKind::Cast { expr: inner, .. } => {
            fold_expr(inner, stats);
        }
        GExprKind::BinOp { op, left, right } => {
            fold_expr(left, stats);
            fold_expr(right, stats);
            let folded = match (*op, &left.kind, &right.kind) {
                // Checked integer folding (never fold overflowing ops so debug/opt stay identical)
                (BinOp::Add, GExprKind::Int(a), GExprKind::Int(b)) => {
                    a.checked_add(*b).map(GExprKind::Int)
                }
                (BinOp::Sub, GExprKind::Int(a), GExprKind::Int(b)) => {
                    a.checked_sub(*b).map(GExprKind::Int)
                }
                (BinOp::Mul, GExprKind::Int(a), GExprKind::Int(b)) => {
                    a.checked_mul(*b).map(GExprKind::Int)
                }
                (BinOp::Div, GExprKind::Int(a), GExprKind::Int(b)) => {
                    a.checked_div(*b).map(GExprKind::Int)
                }
                (BinOp::Rem, GExprKind::Int(a), GExprKind::Int(b)) => {
                    a.checked_rem(*b).map(GExprKind::Int)
                }
                (
                    BinOp::Add,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => checked_signed_op(*op, *a, *b, ta).map(|v| GExprKind::TypedInt {
                    value: v,
                    ty: ta.clone(),
                }),
                (
                    BinOp::Sub,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => checked_signed_op(*op, *a, *b, ta).map(|v| GExprKind::TypedInt {
                    value: v,
                    ty: ta.clone(),
                }),
                (
                    BinOp::Mul | BinOp::Div | BinOp::Rem,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => checked_signed_op(*op, *a, *b, ta).map(|v| GExprKind::TypedInt {
                    value: v,
                    ty: ta.clone(),
                }),
                (BinOp::Eq, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a == b)),
                (BinOp::Ne, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a != b)),
                (BinOp::Lt, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a < b)),
                (BinOp::Le, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a <= b)),
                (BinOp::Gt, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a > b)),
                (BinOp::Ge, GExprKind::Int(a), GExprKind::Int(b)) => Some(GExprKind::Bool(a >= b)),
                (
                    BinOp::Eq,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a == b)),
                (
                    BinOp::Ne,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a != b)),
                (
                    BinOp::Lt,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a < b)),
                (
                    BinOp::Le,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a <= b)),
                (
                    BinOp::Gt,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a > b)),
                (
                    BinOp::Ge,
                    GExprKind::TypedInt { value: a, ty: ta },
                    GExprKind::TypedInt { value: b, ty: tb },
                ) if ta == tb => Some(GExprKind::Bool(a >= b)),
                (BinOp::Eq, GExprKind::Bool(a), GExprKind::Bool(b)) => {
                    Some(GExprKind::Bool(a == b))
                }
                (BinOp::Ne, GExprKind::Bool(a), GExprKind::Bool(b)) => {
                    Some(GExprKind::Bool(a != b))
                }
                // Short-circuiting logical constant folds (strictly preserving RHS non-evaluation)
                (BinOp::And, GExprKind::Bool(false), _) => Some(GExprKind::Bool(false)),
                (BinOp::And, GExprKind::Bool(true), _) => Some(right.kind.clone()),
                (BinOp::Or, GExprKind::Bool(true), _) => Some(GExprKind::Bool(true)),
                (BinOp::Or, GExprKind::Bool(false), _) => Some(right.kind.clone()),
                // Pure algebraic identities
                (BinOp::Add, _, GExprKind::Int(0)) if is_strictly_pure(left) => {
                    Some(left.kind.clone())
                }
                (BinOp::Add, GExprKind::Int(0), _) if is_strictly_pure(right) => {
                    Some(right.kind.clone())
                }
                (BinOp::Sub, _, GExprKind::Int(0)) if is_strictly_pure(left) => {
                    Some(left.kind.clone())
                }
                (BinOp::Mul, _, GExprKind::Int(1)) if is_strictly_pure(left) => {
                    Some(left.kind.clone())
                }
                (BinOp::Div, _, GExprKind::Int(1)) if is_strictly_pure(left) => {
                    Some(left.kind.clone())
                }
                (BinOp::Mul, GExprKind::Int(1), _) if is_strictly_pure(right) => {
                    Some(right.kind.clone())
                }
                (BinOp::Mul, _, GExprKind::Int(0)) if is_strictly_pure(left) => {
                    Some(GExprKind::Int(0))
                }
                (BinOp::Mul, GExprKind::Int(0), _) if is_strictly_pure(right) => {
                    Some(GExprKind::Int(0))
                }
                _ => None,
            };
            if let Some(new_kind) = folded {
                expr.kind = new_kind;
                stats.const_folds += 1;
            }
        }
        GExprKind::VecWithCapacity(_, cap)
        | GExprKind::BytesWithCapacity(cap)
        | GExprKind::ChanNew(_, cap)
        | GExprKind::AtomicU64New(cap) => {
            fold_expr(cap, stats);
        }
        GExprKind::SaturatingRangeCap { start, end, stride } => {
            fold_expr(start, stats);
            fold_expr(end, stats);
            if let (GExprKind::Int(s), GExprKind::Int(e)) = (&start.kind, &end.kind) {
                expr.kind = GExprKind::Int(e.saturating_sub(*s).saturating_mul(*stride));
                stats.const_folds += 1;
            }
        }
        GExprKind::SomeVal(e)
        | GExprKind::OkVal(e)
        | GExprKind::ErrVal(e)
        | GExprKind::RefineCheck { arg: e, .. }
        | GExprKind::RefineConstNew { arg: e, .. } => fold_expr(e, stats),
        GExprKind::Tuple(es) => {
            for e in es {
                fold_expr(e, stats);
            }
        }
        GExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                fold_expr(e, stats);
            }
        }
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => {}
            GEnumLitPayload::Tuple(es) => {
                for e in es {
                    fold_expr(e, stats);
                }
            }
            GEnumLitPayload::Struct(fs) => {
                for (_, e) in fs {
                    fold_expr(e, stats);
                }
            }
        },
        GExprKind::Match { scrutinee, arms } => {
            fold_expr(scrutinee, stats);
            for arm in arms {
                fold_expr(&mut arm.body, stats);
            }
        }
        GExprKind::Block(blk) => fold_block(blk, stats),
        GExprKind::Call { args, .. } | GExprKind::StdCall { args, .. } => {
            for a in args {
                fold_expr(a, stats);
            }
        }
        GExprKind::MethodCall { recv, args, .. } => {
            fold_expr(recv, stats);
            for a in args {
                fold_expr(a, stats);
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            fold_expr(cond, stats);
            fold_block(then_branch, stats);
            if let Some(eb) = else_branch {
                fold_block(eb, stats);
            }
            if let GExprKind::Bool(true) = cond.kind {
                if then_branch.stmts.is_empty()
                    && let Some(t) = then_branch.tail.take()
                {
                    expr.kind = t.kind;
                    stats.branches_pruned += 1;
                }
            } else if let GExprKind::Bool(false) = cond.kind
                && let Some(eb) = else_branch
                && eb.stmts.is_empty()
                && let Some(t) = eb.tail.take()
            {
                expr.kind = t.kind;
                stats.branches_pruned += 1;
            }
        }
        GExprKind::Int(_)
        | GExprKind::TypedInt { .. }
        | GExprKind::Bool(_)
        | GExprKind::Str(_)
        | GExprKind::Unit
        | GExprKind::Var(_)
        | GExprKind::SelfVal
        | GExprKind::StringNew
        | GExprKind::StringFrom(_)
        | GExprKind::VecNew(_)
        | GExprKind::MapNew(_)
        | GExprKind::BytesNew
        | GExprKind::NoneVal(_)
        | GExprKind::WaitGroupNew => {}
    }
}

fn checked_signed_op(op: BinOp, a: i128, b: i128, ty: &GType) -> Option<i128> {
    match ty {
        GType::I32 => {
            let x = i32::try_from(a).ok()?;
            let y = i32::try_from(b).ok()?;
            match op {
                BinOp::Add => x.checked_add(y).map(i128::from),
                BinOp::Sub => x.checked_sub(y).map(i128::from),
                BinOp::Mul => x.checked_mul(y).map(i128::from),
                BinOp::Div => x.checked_div(y).map(i128::from),
                BinOp::Rem => x.checked_rem(y).map(i128::from),
                _ => None,
            }
        }
        GType::I64 => {
            let x = i64::try_from(a).ok()?;
            let y = i64::try_from(b).ok()?;
            match op {
                BinOp::Add => x.checked_add(y).map(i128::from),
                BinOp::Sub => x.checked_sub(y).map(i128::from),
                BinOp::Mul => x.checked_mul(y).map(i128::from),
                BinOp::Div => x.checked_div(y).map(i128::from),
                BinOp::Rem => x.checked_rem(y).map(i128::from),
                _ => None,
            }
        }
        _ => None,
    }
}

// ------------------------------------------------ Pass 2: Adjacent Bytes::extend_str Fusion

fn fuse_bytes_extends(block: &mut GBlock, stats: &mut OptStats) {
    // Recurse into nested blocks first.
    for s in &mut block.stmts {
        match &mut s.kind {
            GStmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                fuse_bytes_extends(then_branch, stats);
                if let Some(eb) = else_branch {
                    fuse_bytes_extends(eb, stats);
                }
            }
            GStmtKind::ForRange { body, .. } | GStmtKind::While { body, .. } => {
                fuse_bytes_extends(body, stats);
            }
            _ => {}
        }
    }

    // Precompute per-statement capacity-insensitivity for the *current* lexical binding,
    // so a later shadowing `let mut b = Bytes::new()` can never authorize fusing an earlier
    // shadowed binding `b` whose `.capacity()` was observed.
    let mut cur_safe: HashMap<String, bool> = HashMap::new();
    let mut stmt_safe_to_fuse: Vec<bool> = vec![false; block.stmts.len()];
    for (i, s) in block.stmts.iter().enumerate() {
        if let GStmtKind::Let {
            mutable,
            name,
            init,
            ..
        } = &s.kind
        {
            let is_safe = *mutable
                && matches!(
                    init.kind,
                    GExprKind::BytesNew | GExprKind::BytesWithCapacity(_)
                )
                && var_is_local_capacity_insensitive(
                    &block.stmts[i + 1..],
                    block.tail.as_deref(),
                    name,
                );
            cur_safe.insert(name.clone(), is_safe);
        } else if let Some((v_cur, _)) = as_bytes_extend_str_lit(s) {
            stmt_safe_to_fuse[i] = cur_safe.get(v_cur).copied().unwrap_or(false);
        }
    }

    let old_stmts = std::mem::take(&mut block.stmts);
    let mut out: Vec<GStmt> = Vec::with_capacity(old_stmts.len());
    for (i, stmt) in old_stmts.into_iter().enumerate() {
        if stmt_safe_to_fuse[i]
            && let Some(prev) = out.last_mut()
            && let Some((v_prev, s_prev)) = as_bytes_extend_str_lit_mut(prev)
            && let Some((v_cur, s_cur)) = as_bytes_extend_str_lit(&stmt)
            && v_prev == v_cur
        {
            s_prev.push_str(s_cur);
            stats.bytes_extends_fused += 1;
            continue;
        }
        out.push(stmt);
    }
    block.stmts = out;
}

fn as_bytes_extend_str_lit(stmt: &GStmt) -> Option<(&str, &str)> {
    if let GStmtKind::Expr(GExpr {
        kind:
            GExprKind::MethodCall {
                recv,
                args,
                builtin: Some(BuiltinMethod::BytesExtendStr),
                ..
            },
        ..
    }) = &stmt.kind
        && let GExprKind::Var(v) = &recv.kind
        && let [
            GExpr {
                kind: GExprKind::Str(s),
                ..
            },
        ] = args.as_slice()
    {
        return Some((v.as_str(), s.as_str()));
    }
    None
}

fn as_bytes_extend_str_lit_mut(stmt: &mut GStmt) -> Option<(&str, &mut String)> {
    if let GStmtKind::Expr(GExpr {
        kind:
            GExprKind::MethodCall {
                recv,
                args,
                builtin: Some(BuiltinMethod::BytesExtendStr),
                ..
            },
        ..
    }) = &mut stmt.kind
        && let GExprKind::Var(v) = &recv.kind
        && let [
            GExpr {
                kind: GExprKind::Str(s),
                ..
            },
        ] = args.as_mut_slice()
    {
        return Some((v.as_str(), s));
    }
    None
}

// ------------------------------------------------ Pass 3: Capacity Hoisting

#[derive(Clone, Copy, PartialEq, Eq)]
enum HoistKind {
    Vec,
    Bytes,
}

fn hoist_capacities(block: &mut GBlock, stats: &mut OptStats) {
    // Recurse into nested blocks first.
    for s in &mut block.stmts {
        match &mut s.kind {
            GStmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                hoist_capacities(then_branch, stats);
                if let Some(eb) = else_branch {
                    hoist_capacities(eb, stats);
                }
            }
            GStmtKind::ForRange { body, .. } | GStmtKind::While { body, .. } => {
                hoist_capacities(body, stats);
            }
            _ => {}
        }
    }

    let len = block.stmts.len();
    for i in 0..len {
        let (name, kind, opt_ty, line) = match &block.stmts[i].kind {
            GStmtKind::Let {
                mutable: true,
                name,
                init:
                    GExpr {
                        line,
                        kind: GExprKind::VecNew(opt_t),
                    },
                ..
            } => (name.clone(), HoistKind::Vec, opt_t.clone(), *line),
            GStmtKind::Let {
                mutable: true,
                name,
                init:
                    GExpr {
                        line,
                        kind: GExprKind::BytesNew,
                    },
                ..
            } => (name.clone(), HoistKind::Bytes, None, *line),
            _ => continue,
        };

        // Positive soundness proof: only hoist if `name` never escapes and never
        // observes `.capacity()` anywhere in the remainder of the block.
        if !var_is_local_capacity_insensitive(&block.stmts[i + 1..], block.tail.as_deref(), &name) {
            continue;
        }

        // Case A: immediately followed by a `for` loop unconditionally pushing into `name`.
        if i + 1 < len
            && let GStmtKind::ForRange {
                var: loop_var,
                start,
                end,
                body,
            } = &block.stmts[i + 1].kind
            && let Some(cap_expr) =
                analyze_loop_capacity(&name, kind, loop_var, start, end, body, line)
        {
            if let GStmtKind::Let { init, .. } = &mut block.stmts[i].kind {
                init.kind = match kind {
                    HoistKind::Vec => GExprKind::VecWithCapacity(opt_ty, Box::new(cap_expr)),
                    HoistKind::Bytes => GExprKind::BytesWithCapacity(Box::new(cap_expr)),
                };
                stats.capacities_hoisted += 1;
            }
            continue;
        }

        // Case B: immediately followed by straight-line pushes / `Bytes::extend_str`.
        let mut straight_cap: u64 = 0;
        for stmt in &block.stmts[i + 1..] {
            match count_straight_push(stmt, &name, kind) {
                Some(delta) => {
                    straight_cap = straight_cap.saturating_add(delta);
                }
                None => break,
            }
        }
        if straight_cap > 0
            && let GStmtKind::Let { init, .. } = &mut block.stmts[i].kind
        {
            let cap_expr = GExpr {
                line,
                kind: GExprKind::Int(straight_cap),
            };
            init.kind = match kind {
                HoistKind::Vec => GExprKind::VecWithCapacity(opt_ty, Box::new(cap_expr)),
                HoistKind::Bytes => GExprKind::BytesWithCapacity(Box::new(cap_expr)),
            };
            stats.capacities_hoisted += 1;
        }
    }
}

fn analyze_loop_capacity(
    target: &str,
    kind: HoistKind,
    loop_var: &str,
    start: &GExpr,
    end: &GExpr,
    body: &GBlock,
    line: usize,
) -> Option<GExpr> {
    if !is_pure_cap_bound(start) || !is_pure_cap_bound(end) {
        return None;
    }
    let mut bound_vars = HashSet::new();
    collect_expr_vars(start, &mut bound_vars);
    collect_expr_vars(end, &mut bound_vars);
    if bound_vars.contains(target) || bound_vars.contains(loop_var) {
        return None;
    }
    if body.tail.is_some() {
        return None;
    }

    let mut pushes_per_iter: u64 = 0;
    for stmt in &body.stmts {
        // Stop immediately if the loop body shadows `target` with a new `let` binding!
        if let GStmtKind::Let { name, .. } = &stmt.kind
            && name == target
        {
            return None;
        }
        if let Some(delta) = count_straight_push(stmt, target, kind) {
            // Do not speculatively preallocate across a push whose argument can
            // call arbitrary functions or panic/return early.
            if stmt_contains_return(stmt) || stmt_contains_call(stmt) {
                return None;
            }
            pushes_per_iter = pushes_per_iter.saturating_add(delta);
            continue;
        }
        // Any other statement in the loop body must not touch `target`, must not return early,
        // must not call arbitrary functions, and must not mutate any var in `start`/`end`.
        if stmt_contains_return(stmt)
            || stmt_contains_call(stmt)
            || stmt_mentions_var(stmt, target)
            || stmt_mutates_any(stmt, &bound_vars)
        {
            return None;
        }
    }
    if pushes_per_iter == 0 {
        return None;
    }

    let cap_kind = match (&start.kind, &end.kind) {
        (GExprKind::Int(s), GExprKind::Int(e)) => {
            let exact = e.saturating_sub(*s).saturating_mul(pushes_per_iter);
            if exact > 1_048_576 {
                return None;
            }
            GExprKind::Int(exact)
        }
        _ => GExprKind::SaturatingRangeCap {
            start: Box::new(start.clone()),
            end: Box::new(end.clone()),
            stride: pushes_per_iter,
        },
    };
    Some(GExpr {
        line,
        kind: cap_kind,
    })
}

fn count_straight_push(stmt: &GStmt, target: &str, kind: HoistKind) -> Option<u64> {
    let GStmtKind::Expr(GExpr {
        kind:
            GExprKind::MethodCall {
                recv,
                method,
                args,
                builtin,
                ..
            },
        ..
    }) = &stmt.kind
    else {
        return None;
    };
    let GExprKind::Var(v) = &recv.kind else {
        return None;
    };
    if v != target {
        return None;
    }
    match kind {
        HoistKind::Vec
            if method == "push" && args.len() == 1 && !expr_mentions_var(&args[0], target) =>
        {
            Some(1)
        }
        HoistKind::Bytes
            if *builtin == Some(BuiltinMethod::BytesPushByte)
                && args.len() == 1
                && !expr_mentions_var(&args[0], target) =>
        {
            Some(1)
        }
        HoistKind::Bytes if *builtin == Some(BuiltinMethod::BytesExtendStr) && args.len() == 1 => {
            if let GExprKind::Str(s) = &args[0].kind {
                u64::try_from(s.len()).ok()
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Positive soundness check: returns `true` iff `target` NEVER escapes (never
/// moved, assigned, returned, stored in a struct/tuple, or passed as an argument)
/// and EVERY use of `target` in `stmts` + `tail` (up to shadowing) is a known
/// capacity-insensitive built-in method call.
fn var_is_local_capacity_insensitive(stmts: &[GStmt], tail: Option<&GExpr>, target: &str) -> bool {
    for s in stmts {
        if let GStmtKind::Let { name, init, .. } = &s.kind {
            if !expr_uses_var_capacity_insensitively(init, target) {
                return false;
            }
            if name == target {
                return true;
            }
            continue;
        }
        if !stmt_uses_var_capacity_insensitively(s, target) {
            return false;
        }
    }
    tail.is_none_or(|t| expr_uses_var_capacity_insensitively(t, target))
}

fn stmt_uses_var_capacity_insensitively(stmt: &GStmt, target: &str) -> bool {
    match &stmt.kind {
        GStmtKind::Let { init, .. } => expr_uses_var_capacity_insensitively(init, target),
        GStmtKind::Assign {
            target: lhs, value, ..
        } => lhs != target && expr_uses_var_capacity_insensitively(value, target),
        GStmtKind::Expr(e) => expr_uses_var_capacity_insensitively(e, target),
        GStmtKind::Return(opt) => opt
            .as_ref()
            .is_none_or(|e| expr_uses_var_capacity_insensitively(e, target)),
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses_var_capacity_insensitively(cond, target)
                && var_is_local_capacity_insensitive(
                    &then_branch.stmts,
                    then_branch.tail.as_deref(),
                    target,
                )
                && else_branch.as_ref().is_none_or(|eb| {
                    var_is_local_capacity_insensitive(&eb.stmts, eb.tail.as_deref(), target)
                })
        }
        GStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            expr_uses_var_capacity_insensitively(start, target)
                && expr_uses_var_capacity_insensitively(end, target)
                && (var == target
                    || var_is_local_capacity_insensitive(&body.stmts, body.tail.as_deref(), target))
        }
        GStmtKind::While { cond, body } => {
            expr_uses_var_capacity_insensitively(cond, target)
                && var_is_local_capacity_insensitive(&body.stmts, body.tail.as_deref(), target)
        }
        GStmtKind::Break | GStmtKind::Continue => true,
        GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
            block_uses_var_capacity_insensitively(b, target)
        }
        GStmtKind::Select { arms } => arms.iter().all(|a| match a {
            GSelectArm::Recv { chan, body, .. } => {
                expr_uses_var_capacity_insensitively(chan, target)
                    && block_uses_var_capacity_insensitively(body, target)
            }
            GSelectArm::Timeout { ms, body, .. } => {
                expr_uses_var_capacity_insensitively(ms, target)
                    && block_uses_var_capacity_insensitively(body, target)
            }
            GSelectArm::Default { body, .. } => block_uses_var_capacity_insensitively(body, target),
        }),
        GStmtKind::Assert { cond } => expr_uses_var_capacity_insensitively(cond, target),
        GStmtKind::AssertEq { left, right } => {
            expr_uses_var_capacity_insensitively(left, target)
                && expr_uses_var_capacity_insensitively(right, target)
        }
        GStmtKind::Println(e) => expr_uses_var_capacity_insensitively(e, target),
    }
}

fn block_uses_var_capacity_insensitively(block: &GBlock, target: &str) -> bool {
    block
        .stmts
        .iter()
        .all(|s| stmt_uses_var_capacity_insensitively(s, target))
        && block
            .tail
            .as_deref()
            .is_none_or(|t| expr_uses_var_capacity_insensitively(t, target))
}

fn expr_uses_var_capacity_insensitively(expr: &GExpr, target: &str) -> bool {
    match &expr.kind {
        // Any bare mention of `target` (move, return, pass-by-value, store in tuple/struct)
        // means it escapes and a downstream consumer could inspect `.capacity()`.
        GExprKind::Var(v) => v != target,
        GExprKind::MethodCall {
            recv,
            method,
            args,
            builtin: Some(bm),
            ..
        } if matches!(&recv.kind, GExprKind::Var(v) if v == target) => {
            let safe_method = matches!(
                (bm, method.as_str()),
                (BuiltinMethod::LenAsU64, "len")
                    | (BuiltinMethod::VecGet, "get")
                    | (BuiltinMethod::BytesPushByte, "push_byte")
                    | (BuiltinMethod::BytesExtendStr, "extend_str")
                    | (BuiltinMethod::BytesGetByte, "get_byte")
                    | (BuiltinMethod::BytesFindByte, "find_byte")
                    | (BuiltinMethod::BytesFindByte2, "find_byte2")
                    | (BuiltinMethod::BytesRfindByte, "rfind_byte")
                    | (BuiltinMethod::BytesCountByte, "count_byte")
                    | (BuiltinMethod::BytesFindJsonEscape, "find_json_escape")
                    | (BuiltinMethod::Plain, "push" | "pop" | "is_empty" | "clear")
            );
            safe_method
                && args
                    .iter()
                    .all(|a| expr_uses_var_capacity_insensitively(a, target))
        }
        GExprKind::MethodCall { recv, args, .. } => {
            expr_uses_var_capacity_insensitively(recv, target)
                && args
                    .iter()
                    .all(|a| expr_uses_var_capacity_insensitively(a, target))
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
        | GExprKind::ErrVal(base)
        | GExprKind::RefineCheck { arg: base, .. }
        | GExprKind::RefineConstNew { arg: base, .. } => expr_uses_var_capacity_insensitively(base, target),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => {
            expr_uses_var_capacity_insensitively(left, target)
                && expr_uses_var_capacity_insensitively(right, target)
        }
        GExprKind::Tuple(es) | GExprKind::Call { args: es, .. } => es
            .iter()
            .all(|e| expr_uses_var_capacity_insensitively(e, target)),
        GExprKind::StructLit { fields, .. } => fields
            .iter()
            .all(|(_, e)| expr_uses_var_capacity_insensitively(e, target)),
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => true,
            GEnumLitPayload::Tuple(es) => es
                .iter()
                .all(|e| expr_uses_var_capacity_insensitively(e, target)),
            GEnumLitPayload::Struct(fs) => fs
                .iter()
                .all(|(_, e)| expr_uses_var_capacity_insensitively(e, target)),
        },
        GExprKind::Block(blk) => {
            var_is_local_capacity_insensitive(&blk.stmts, blk.tail.as_deref(), target)
        }
        GExprKind::Match { scrutinee, arms } => {
            expr_uses_var_capacity_insensitively(scrutinee, target)
                && arms.iter().all(|a| {
                    pattern_binds_var(&a.pattern, target)
                        || expr_uses_var_capacity_insensitively(&a.body, target)
                })
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses_var_capacity_insensitively(cond, target)
                && var_is_local_capacity_insensitive(
                    &then_branch.stmts,
                    then_branch.tail.as_deref(),
                    target,
                )
                && else_branch.as_ref().is_none_or(|eb| {
                    var_is_local_capacity_insensitive(&eb.stmts, eb.tail.as_deref(), target)
                })
        }
        _ => true,
    }
}

// ------------------------------------------------ Pass 4: Dead Pure-Binding Elimination

fn eliminate_dead_bindings(block: &mut GBlock, stats: &mut OptStats) {
    for s in &mut block.stmts {
        match &mut s.kind {
            GStmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                eliminate_dead_bindings(then_branch, stats);
                if let Some(eb) = else_branch {
                    eliminate_dead_bindings(eb, stats);
                }
            }
            GStmtKind::ForRange { body, .. } | GStmtKind::While { body, .. } => {
                eliminate_dead_bindings(body, stats);
            }
            _ => {}
        }
    }

    let mut i = block.stmts.len();
    while i > 0 {
        i -= 1;
        let (name, init_pure) = match &block.stmts[i].kind {
            GStmtKind::Let { name, init, .. } => (name.clone(), is_strictly_pure(init)),
            _ => continue,
        };
        if !init_pure {
            continue;
        }

        // Scan forward until shadowing `Let` or end of block.
        let mut dead_mutation_indices = Vec::new();
        let mut live = false;
        let mut shadowed = false;
        for (offset, stmt) in block.stmts[i + 1..].iter().enumerate() {
            let idx = i + 1 + offset;
            if let GStmtKind::Let {
                name: next_name,
                init,
                ..
            } = &stmt.kind
                && next_name == &name
            {
                if expr_mentions_var(init, &name) {
                    live = true;
                }
                shadowed = true;
                break;
            }
            if is_dead_local_collection_mutation(stmt, &name) {
                dead_mutation_indices.push(idx);
                continue;
            }
            if stmt_mentions_var(stmt, &name) {
                live = true;
                break;
            }
        }
        if !live
            && !shadowed
            && block
                .tail
                .as_deref()
                .is_some_and(|t| expr_mentions_var(t, &name))
        {
            live = true;
        }

        if !live {
            // Remove dead local mutations in reverse order, then remove the `Let`.
            for idx in dead_mutation_indices.into_iter().rev() {
                block.stmts.remove(idx);
            }
            block.stmts.remove(i);
            stats.dead_bindings_eliminated += 1;
        }
    }
}

fn is_dead_local_collection_mutation(stmt: &GStmt, target: &str) -> bool {
    let GStmtKind::Expr(GExpr {
        kind:
            GExprKind::MethodCall {
                recv,
                method,
                args,
                builtin: Some(bm),
                ..
            },
        ..
    }) = &stmt.kind
    else {
        return false;
    };
    let GExprKind::Var(v) = &recv.kind else {
        return false;
    };
    if v != target {
        return false;
    }
    let known_pure_mut = matches!(
        (bm, method.as_str()),
        (
            BuiltinMethod::Plain,
            "push" | "insert" | "clear" | "push_str"
        ) | (BuiltinMethod::StringPushStr, _)
            | (BuiltinMethod::BytesPushByte, _)
            | (BuiltinMethod::BytesExtendStr, _)
    );
    known_pure_mut
        && args
            .iter()
            .all(|a| is_strictly_pure(a) && !expr_mentions_var(a, target))
}

// ------------------------------------------------ Purity & Var-Analysis Helpers

/// Strictly pure and guaranteed non-panicking expression (safe to drop if unused).
fn is_strictly_pure(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::Int(_)
        | GExprKind::Bool(_)
        | GExprKind::Str(_)
        | GExprKind::Unit
        | GExprKind::Var(_)
        | GExprKind::SelfVal
        | GExprKind::StringNew
        | GExprKind::StringFrom(_)
        | GExprKind::VecNew(_)
        | GExprKind::MapNew(_)
        | GExprKind::BytesNew
        | GExprKind::NoneVal(_) => true,
        GExprKind::VecWithCapacity(_, cap) | GExprKind::BytesWithCapacity(cap) => {
            matches!(cap.kind, GExprKind::Int(n) if n <= 4096)
        }
        GExprKind::ChanNew(_, _) | GExprKind::WaitGroupNew | GExprKind::AtomicU64New(_) => false,
        GExprKind::FieldAccess { base, .. }
        | GExprKind::UnaryNot(base)
        | GExprKind::Cast { expr: base, .. }
        | GExprKind::SomeVal(base)
        | GExprKind::OkVal(base)
        | GExprKind::ErrVal(base)
        | GExprKind::RefineCheck { arg: base, .. }
        | GExprKind::RefineConstNew { arg: base, .. } => is_strictly_pure(base),
        GExprKind::TypedInt { .. } => true,
        GExprKind::Tuple(es) => es.iter().all(is_strictly_pure),
        GExprKind::StructLit { fields, .. } => fields.iter().all(|(_, e)| is_strictly_pure(e)),
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => true,
            GEnumLitPayload::Tuple(es) => es.iter().all(is_strictly_pure),
            GEnumLitPayload::Struct(fs) => fs.iter().all(|(_, e)| is_strictly_pure(e)),
        },
        // Comparisons & logical ops never overflow/panic; arithmetic BinOps might overflow in debug mode.
        GExprKind::BinOp {
            op:
                BinOp::Eq
                | BinOp::Ne
                | BinOp::Lt
                | BinOp::Le
                | BinOp::Gt
                | BinOp::Ge
                | BinOp::And
                | BinOp::Or,
            left,
            right,
        } => is_strictly_pure(left) && is_strictly_pure(right),
        _ => false,
    }
}

fn pattern_binds_var(pat: &GPattern, target: &str) -> bool {
    match pat {
        GPattern::Binding(name) => name == target,
        GPattern::Some(inner) | GPattern::Ok(inner) | GPattern::Err(inner) => {
            pattern_binds_var(inner, target)
        }
        GPattern::Enum { payload, .. } => match payload {
            GPatPayload::Unit => false,
            GPatPayload::Tuple(ps) => ps.iter().any(|p| pattern_binds_var(p, target)),
            GPatPayload::Struct(fs) => fs.iter().any(|(_, p)| pattern_binds_var(p, target)),
        },
        _ => false,
    }
}

fn is_pure_cap_bound(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::Int(_) | GExprKind::Var(_) => true,
        GExprKind::FieldAccess { base, .. } => is_pure_cap_bound(base),
        _ => false,
    }
}

fn collect_expr_vars(expr: &GExpr, out: &mut HashSet<String>) {
    match &expr.kind {
        GExprKind::Var(v) => {
            out.insert(v.clone());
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
        | GExprKind::ErrVal(base)
        | GExprKind::RefineCheck { arg: base, .. }
        | GExprKind::RefineConstNew { arg: base, .. } => collect_expr_vars(base, out),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => {
            collect_expr_vars(left, out);
            collect_expr_vars(right, out);
        }
        GExprKind::Tuple(es)
        | GExprKind::Call { args: es, .. }
        | GExprKind::StdCall { args: es, .. } => {
            for e in es {
                collect_expr_vars(e, out);
            }
        }
        GExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                collect_expr_vars(e, out);
            }
        }
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => {}
            GEnumLitPayload::Tuple(es) => {
                for e in es {
                    collect_expr_vars(e, out);
                }
            }
            GEnumLitPayload::Struct(fs) => {
                for (_, e) in fs {
                    collect_expr_vars(e, out);
                }
            }
        },
        GExprKind::Block(blk) => collect_block_vars(blk, out),
        GExprKind::Match { scrutinee, arms } => {
            collect_expr_vars(scrutinee, out);
            for arm in arms {
                let mut arm_vars = HashSet::new();
                collect_expr_vars(&arm.body, &mut arm_vars);
                for v in arm_vars {
                    if !pattern_binds_var(&arm.pattern, &v) {
                        out.insert(v);
                    }
                }
            }
        }
        GExprKind::MethodCall { recv, args, .. } => {
            collect_expr_vars(recv, out);
            for a in args {
                collect_expr_vars(a, out);
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_expr_vars(cond, out);
            collect_block_vars(then_branch, out);
            if let Some(eb) = else_branch {
                collect_block_vars(eb, out);
            }
        }
        _ => {}
    }
}

fn collect_block_vars(block: &GBlock, out: &mut HashSet<String>) {
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Let { init, .. } => collect_expr_vars(init, out),
            GStmtKind::Assign { target, value, .. } => {
                out.insert(target.clone());
                collect_expr_vars(value, out);
            }
            GStmtKind::Expr(e) => collect_expr_vars(e, out),
            GStmtKind::Return(opt) => {
                if let Some(e) = opt {
                    collect_expr_vars(e, out);
                }
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                collect_expr_vars(cond, out);
                collect_block_vars(then_branch, out);
                if let Some(eb) = else_branch {
                    collect_block_vars(eb, out);
                }
            }
            GStmtKind::ForRange {
                start, end, body, ..
            } => {
                collect_expr_vars(start, out);
                collect_expr_vars(end, out);
                collect_block_vars(body, out);
            }
            GStmtKind::While { cond, body } => {
                collect_expr_vars(cond, out);
                collect_block_vars(body, out);
            }
            GStmtKind::Break | GStmtKind::Continue => {}
            GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
                collect_block_vars(b, out)
            }
            GStmtKind::Select { arms } => {
                for arm in arms {
                    match arm {
                        GSelectArm::Recv { chan, body, .. } => {
                            collect_expr_vars(chan, out);
                            collect_block_vars(body, out);
                        }
                        GSelectArm::Timeout { ms, body, .. } => {
                            collect_expr_vars(ms, out);
                            collect_block_vars(body, out);
                        }
                        GSelectArm::Default { body, .. } => collect_block_vars(body, out),
                    }
                }
            }
            GStmtKind::Assert { cond } => collect_expr_vars(cond, out),
            GStmtKind::AssertEq { left, right } => {
                collect_expr_vars(left, out);
                collect_expr_vars(right, out);
            }
            GStmtKind::Println(e) => collect_expr_vars(e, out),
        }
    }
    if let Some(t) = &block.tail {
        collect_expr_vars(t, out);
    }
}

fn expr_mentions_var(expr: &GExpr, target: &str) -> bool {
    let mut vars = HashSet::new();
    collect_expr_vars(expr, &mut vars);
    vars.contains(target)
}

fn stmt_mentions_var(stmt: &GStmt, target: &str) -> bool {
    match &stmt.kind {
        GStmtKind::Let { init, .. } => expr_mentions_var(init, target),
        GStmtKind::Assign {
            target: lhs, value, ..
        } => lhs == target || expr_mentions_var(value, target),
        GStmtKind::Expr(e) => expr_mentions_var(e, target),
        GStmtKind::Return(opt) => opt.as_ref().is_some_and(|e| expr_mentions_var(e, target)),
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_mentions_var(cond, target)
                || block_mentions_var(then_branch, target)
                || else_branch
                    .as_ref()
                    .is_some_and(|eb| block_mentions_var(eb, target))
        }
        GStmtKind::ForRange {
            var,
            start,
            end,
            body,
        } => {
            expr_mentions_var(start, target)
                || expr_mentions_var(end, target)
                || (var != target && block_mentions_var(body, target))
        }
        GStmtKind::While { cond, body } => {
            expr_mentions_var(cond, target) || block_mentions_var(body, target)
        }
        GStmtKind::Break | GStmtKind::Continue => false,
        GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
            block_mentions_var(b, target)
        }
        GStmtKind::Select { arms } => arms.iter().any(|a| match a {
            GSelectArm::Recv { chan, body, .. } => {
                expr_mentions_var(chan, target) || block_mentions_var(body, target)
            }
            GSelectArm::Timeout { ms, body, .. } => {
                expr_mentions_var(ms, target) || block_mentions_var(body, target)
            }
            GSelectArm::Default { body, .. } => block_mentions_var(body, target),
        }),
        GStmtKind::Assert { cond } => expr_mentions_var(cond, target),
        GStmtKind::AssertEq { left, right } => {
            expr_mentions_var(left, target) || expr_mentions_var(right, target)
        }
        GStmtKind::Println(e) => expr_mentions_var(e, target),
    }
}

fn block_mentions_var(block: &GBlock, target: &str) -> bool {
    for s in &block.stmts {
        if stmt_mentions_var(s, target) {
            return true;
        }
        if let GStmtKind::Let { name, .. } = &s.kind
            && name == target
        {
            return false;
        }
    }
    block
        .tail
        .as_deref()
        .is_some_and(|t| expr_mentions_var(t, target))
}

fn block_contains_return(block: &GBlock) -> bool {
    block.stmts.iter().any(stmt_contains_return)
        || block.tail.as_deref().is_some_and(expr_contains_return)
}

fn stmt_contains_return(stmt: &GStmt) -> bool {
    match &stmt.kind {
        GStmtKind::Return(_) | GStmtKind::Break | GStmtKind::Continue => true,
        GStmtKind::Let { init, .. } => expr_contains_return(init),
        GStmtKind::Assign { value, .. } => expr_contains_return(value),
        GStmtKind::Expr(e) => expr_contains_return(e),
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_return(cond)
                || block_contains_return(then_branch)
                || else_branch.as_ref().is_some_and(block_contains_return)
        }
        GStmtKind::ForRange {
            start, end, body, ..
        } => {
            expr_contains_return(start) || expr_contains_return(end) || block_contains_return(body)
        }
        GStmtKind::While { cond, body } => {
            expr_contains_return(cond) || block_contains_return(body)
        }
        GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
            block_contains_return(b)
        }
        GStmtKind::Select { arms } => arms.iter().any(|a| match a {
            GSelectArm::Recv { chan, body, .. } => {
                expr_contains_return(chan) || block_contains_return(body)
            }
            GSelectArm::Timeout { ms, body, .. } => {
                expr_contains_return(ms) || block_contains_return(body)
            }
            GSelectArm::Default { body, .. } => block_contains_return(body),
        }),
        GStmtKind::Assert { cond } => expr_contains_return(cond),
        GStmtKind::AssertEq { left, right } => {
            expr_contains_return(left) || expr_contains_return(right)
        }
        GStmtKind::Println(e) => expr_contains_return(e),
    }
}

fn expr_contains_return(expr: &GExpr) -> bool {
    match &expr.kind {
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
        | GExprKind::ErrVal(base)
        | GExprKind::RefineCheck { arg: base, .. }
        | GExprKind::RefineConstNew { arg: base, .. } => expr_contains_return(base),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => expr_contains_return(left) || expr_contains_return(right),
        GExprKind::Tuple(es)
        | GExprKind::Call { args: es, .. }
        | GExprKind::StdCall { args: es, .. } => es.iter().any(expr_contains_return),
        GExprKind::StructLit { fields, .. } => fields.iter().any(|(_, e)| expr_contains_return(e)),
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => false,
            GEnumLitPayload::Tuple(es) => es.iter().any(expr_contains_return),
            GEnumLitPayload::Struct(fs) => fs.iter().any(|(_, e)| expr_contains_return(e)),
        },
        GExprKind::Block(blk) => block_contains_return(blk),
        GExprKind::Match { scrutinee, arms } => {
            expr_contains_return(scrutinee) || arms.iter().any(|a| expr_contains_return(&a.body))
        }
        GExprKind::MethodCall { recv, args, .. } => {
            expr_contains_return(recv) || args.iter().any(expr_contains_return)
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_return(cond)
                || block_contains_return(then_branch)
                || else_branch.as_ref().is_some_and(block_contains_return)
        }
        _ => false,
    }
}

fn stmt_contains_call(stmt: &GStmt) -> bool {
    match &stmt.kind {
        GStmtKind::Let { init, .. } => expr_contains_call(init),
        GStmtKind::Assign { value, .. } => expr_contains_call(value),
        GStmtKind::Expr(e) => expr_contains_call(e),
        GStmtKind::Return(opt) => opt.as_ref().is_some_and(expr_contains_call),
        GStmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_call(cond)
                || then_branch.stmts.iter().any(stmt_contains_call)
                || then_branch.tail.as_deref().is_some_and(expr_contains_call)
                || else_branch.as_ref().is_some_and(|eb| {
                    eb.stmts.iter().any(stmt_contains_call)
                        || eb.tail.as_deref().is_some_and(expr_contains_call)
                })
        }
        GStmtKind::ForRange {
            start, end, body, ..
        } => {
            expr_contains_call(start)
                || expr_contains_call(end)
                || body.stmts.iter().any(stmt_contains_call)
                || body.tail.as_deref().is_some_and(expr_contains_call)
        }
        GStmtKind::While { cond, body } => {
            expr_contains_call(cond)
                || body.stmts.iter().any(stmt_contains_call)
                || body.tail.as_deref().is_some_and(expr_contains_call)
        }
        GStmtKind::Break | GStmtKind::Continue => false,
        GStmtKind::Defer(_)
        | GStmtKind::Scope(_)
        | GStmtKind::Spawn { .. }
        | GStmtKind::Select { .. }
        | GStmtKind::Assert { .. }
        | GStmtKind::AssertEq { .. }
        | GStmtKind::Println(_) => true,
    }
}

fn expr_contains_call(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::Call { .. }
        | GExprKind::StdCall { .. }
        | GExprKind::RefineCheck { .. }
        | GExprKind::RefineConstNew { .. } => true,
        GExprKind::MethodCall {
            recv,
            args,
            builtin,
            ..
        } => {
            // Trait method calls may run arbitrary user code; built-in collection ops are inspected via args.
            builtin.is_none() || expr_contains_call(recv) || args.iter().any(expr_contains_call)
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
        | GExprKind::ErrVal(base) => expr_contains_call(base),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => expr_contains_call(left) || expr_contains_call(right),
        GExprKind::Tuple(es) => es.iter().any(expr_contains_call),
        GExprKind::StructLit { fields, .. } => fields.iter().any(|(_, e)| expr_contains_call(e)),
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => false,
            GEnumLitPayload::Tuple(es) => es.iter().any(expr_contains_call),
            GEnumLitPayload::Struct(fs) => fs.iter().any(|(_, e)| expr_contains_call(e)),
        },
        GExprKind::Block(blk) => {
            blk.stmts.iter().any(stmt_contains_call)
                || blk.tail.as_deref().is_some_and(expr_contains_call)
        }
        GExprKind::Match { scrutinee, arms } => {
            expr_contains_call(scrutinee) || arms.iter().any(|a| expr_contains_call(&a.body))
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_call(cond)
                || then_branch.stmts.iter().any(stmt_contains_call)
                || then_branch.tail.as_deref().is_some_and(expr_contains_call)
                || else_branch.as_ref().is_some_and(|eb| {
                    eb.stmts.iter().any(stmt_contains_call)
                        || eb.tail.as_deref().is_some_and(expr_contains_call)
                })
        }
        _ => false,
    }
}

fn stmt_mutates_any(stmt: &GStmt, vars: &HashSet<String>) -> bool {
    match &stmt.kind {
        GStmtKind::Assign { target, .. } => vars.contains(target),
        GStmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            then_branch.stmts.iter().any(|s| stmt_mutates_any(s, vars))
                || else_branch
                    .as_ref()
                    .is_some_and(|eb| eb.stmts.iter().any(|s| stmt_mutates_any(s, vars)))
        }
        GStmtKind::ForRange { body, .. } | GStmtKind::While { body, .. } => {
            body.stmts.iter().any(|s| stmt_mutates_any(s, vars))
        }
        _ => false,
    }
}
