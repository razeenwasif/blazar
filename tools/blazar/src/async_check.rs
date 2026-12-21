//! Path-sensitive async owners. Dropping an armed future is a fallback, not
//! permission to forget to settle an owner on an ordinary return path.
use super::*;
use std::collections::{HashMap, HashSet};

type Check<T = ()> = Result<T, Diagnostic>;
fn diag(code: &'static str, l: usize, m: &str) -> Diagnostic {
    Diagnostic::new(code, l, m)
}
fn bad(l: usize, m: &str) -> Diagnostic {
    diag("E-TYPE", l, m)
}
fn unarmed(l: usize) -> Diagnostic {
    diag(
        "E-CANCEL-001",
        l,
        "owner needs LinearCancel or an on cancel handler",
    )
}
fn handler(l: usize) -> Diagnostic {
    diag(
        "E-CANCEL-002",
        l,
        "fallback must synchronously consume its guard exactly once",
    )
}
fn future(l: usize) -> Diagnostic {
    diag(
        "E-CANCEL-003",
        l,
        "future must be awaited or explicitly cancelled",
    )
}
fn capture(l: usize) -> Diagnostic {
    diag(
        "E-CAPTURE-001",
        l,
        "fallback may capture only owned non-linear strings",
    )
}
fn moved(l: usize) -> Diagnostic {
    diag("E-LIN-004", l, "owner already used or invalid transfer")
}

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Owner(String, bool),
    Request,
    Flag,
    Number,
    Text,
    Borrow,
    Error,
    Future,
    Spent,
}
type State = HashMap<String, Value>;

fn check_name(n: &str, l: usize) -> Check {
    if n.starts_with("__blz")
        || ASYNC_NAMES.contains(&n)
        || LINEAR_NAMES.contains(&n)
        || matches!(n, "Some" | "None" | "Ok" | "Err" | "Theme" | "SessionId")
    {
        return Err(bad(l, "reserved binding"));
    }
    Ok(())
}
fn bind(st: &mut State, n: &str, v: Value, l: usize) -> Check {
    check_name(n, l)?;
    if st.insert(n.into(), v).is_some() {
        return Err(bad(l, "duplicate binding"));
    }
    Ok(())
}
fn spend(st: &mut State, n: &str, l: usize) -> Check<Value> {
    match st.insert(n.into(), Value::Spent) {
        Some(Value::Spent) => Err(moved(l)),
        Some(v) => Ok(v),
        None => Err(bad(l, "unknown binding")),
    }
}
fn suspend(st: &State, l: usize) -> Check {
    if st.values().any(|v| matches!(v, Value::Owner(_, false))) {
        return Err(unarmed(l));
    }
    Ok(())
}
fn settle(st: &State, l: usize, propagate: bool) -> Check {
    if st.values().any(|v| *v == Value::Future) {
        return Err(future(l));
    }
    if st.values().any(|v| matches!(v, Value::Owner(..))) {
        return Err(if propagate {
            diag("E-LIN-001", l, "? abandons a live owner")
        } else {
            diag("E-LIN-003", l, "unconsumed owner on normal exit")
        });
    }
    Ok(())
}

// Bindings are immutable, with no shadowing. Only pre-existing places
// survive a block; no two distinct local acquisitions can alias at a join.
struct LoopFrame {
    header: State,
    exit: Option<State>,
}

fn mismatch(l: usize) -> Diagnostic {
    diag(
        "E-LIN-002",
        l,
        "incompatible ownership across control-flow edges",
    )
}

fn project(mut st: State, entry: &State, l: usize, loop_edge: bool) -> Check<State> {
    // Match settle's diagnostic priority regardless of HashMap order.
    let mut lost_child = false;
    let mut lost_owner = false;
    st.retain(|name, value| {
        if entry.contains_key(name) {
            return true;
        }
        lost_child |= matches!(value, Value::Future);
        lost_owner |= matches!(value, Value::Owner(..));
        false
    });
    if lost_child {
        return Err(future(l));
    }
    if lost_owner {
        return Err(if loop_edge {
            mismatch(l)
        } else {
            diag("E-LIN-003", l, "unconsumed owner on branch exit")
        });
    }
    Ok(st)
}

// None means no fallthrough edge, not an empty live set.
fn join(left: Option<State>, right: Option<State>, l: usize) -> Check<Option<State>> {
    match (left, right) {
        (None, edge) | (edge, None) => Ok(edge),
        (Some(mut a), Some(b)) => {
            for (name, v) in &mut a {
                let other = &b[name];
                if v != other {
                    if matches!(v, Value::Owner(..) | Value::Future)
                        || matches!(other, Value::Owner(..) | Value::Future)
                    {
                        return Err(mismatch(l));
                    }
                    // An ordinary moved value is no longer usable after the join.
                    *v = Value::Spent;
                }
            }
            Ok(Some(a))
        }
    }
}

struct Context<'a> {
    types: &'a [LinearType],
    program: &'a AsyncProgram,
}
impl Context<'_> {
    fn owner(&self, n: &str, l: usize) -> Check<&LinearType> {
        self.types
            .iter()
            .find(|t| t.name == n)
            .ok_or_else(|| bad(l, "unknown owner type"))
    }
    fn cancellable(&self, ty: &str, l: usize) -> Check {
        if !self.program.implementations.iter().any(|(n, _, _)| n == ty) {
            return Err(unarmed(l));
        }
        Ok(())
    }
    fn parameter(&self, ty: &str, l: usize) -> Check<Value> {
        Ok(match ty {
            "StreamTurnRequest" => Value::Request,
            "u64" => Value::Number,
            "bool" => Value::Flag,
            "String" => Value::Text,
            "&str" => Value::Borrow,
            _ => {
                self.owner(ty, l)?;
                self.cancellable(ty, l)?;
                Value::Owner(ty.into(), true)
            }
        })
    }
    fn fallback(
        &self,
        st: &mut State,
        name: &str,
        ty: &str,
        body: &[AsyncStmt],
        l: usize,
    ) -> Check {
        let mut consumed = false;
        for s in body {
            match &s.kind {
                AsyncKind::Log(tag) => {
                    if tag == name || st.get(tag) != Some(&Value::Text) {
                        return Err(capture(s.line));
                    }
                    spend(st, tag, s.line)?;
                }
                AsyncKind::Consume(n, m, LValue::None)
                    if n == name && m == "cancel" && !consumed =>
                {
                    consumed = true
                }
                AsyncKind::Consume(n, ..) if n != name => return Err(capture(s.line)),
                _ => return Err(handler(s.line)),
            }
        }
        if !consumed {
            return Err(handler(l));
        }
        self.cancellable(ty, l)
    }
    fn start(&self, st: &mut State, name: &str, args: &[String], l: usize) -> Check {
        let f = self
            .program
            .functions
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| bad(l, "unknown async helper"))?;
        if st.contains_key(name) || f.result || args.len() != f.params.len() {
            return Err(bad(l, "expected a matching unit async helper"));
        }
        for (n, (_, ty)) in args.iter().zip(&f.params) {
            let expected = self.parameter(ty, l)?;
            if expected == Value::Borrow {
                return Err(capture(l));
            }
            let got = if matches!(expected, Value::Number | Value::Flag) {
                st.get(n)
                    .cloned()
                    .ok_or_else(|| bad(l, "unknown argument"))?
            } else {
                spend(st, n, l)?
            };
            if !matches!((&expected,&got),(Value::Owner(a,_),Value::Owner(b,_)) if a==b)
                && got != expected
            {
                return Err(bad(l, "async argument type mismatch"));
            }
        }
        Ok(())
    }

    fn block(
        &self,
        mut st: State,
        body: &[AsyncStmt],
        result: bool,
        mut frame: Option<&mut LoopFrame>,
    ) -> Check<Option<State>> {
        for (i, s) in body.iter().enumerate() {
            let l = s.line;
            let terminal = || {
                if i + 1 == body.len() {
                    Ok(None)
                } else {
                    Err(bad(body[i + 1].line, "unreachable async statement"))
                }
            };
            match &s.kind {
                AsyncKind::If(flag, yes, no) => {
                    if st.get(flag) != Some(&Value::Flag) {
                        return Err(bad(l, "expected a bool condition"));
                    }
                    let mut branch = |arm: &[AsyncStmt]| {
                        self.block(st.clone(), arm, result, frame.as_deref_mut())?
                            .map(|out| project(out, &st, l, false))
                            .transpose()
                    };
                    let Some(next) = join(branch(yes)?, branch(no)?, l)? else {
                        return terminal();
                    };
                    st = next;
                }
                AsyncKind::Loop(block) => {
                    let mut inner = LoopFrame {
                        header: st.clone(),
                        exit: None,
                    };
                    if let Some(back) = self.block(st.clone(), block, result, Some(&mut inner))?
                        && project(back, &st, l, true)? != st
                    {
                        return Err(mismatch(l));
                    }
                    let Some(exit) = inner.exit else {
                        return terminal();
                    };
                    st = exit;
                }
                AsyncKind::Break | AsyncKind::Continue => {
                    let inner = frame
                        .as_deref_mut()
                        .ok_or_else(|| bad(l, "not in a loop"))?;
                    let edge = project(st, &inner.header, l, true)?;
                    if matches!(s.kind, AsyncKind::Break) {
                        inner.exit = join(inner.exit.take(), Some(edge), l)?;
                    } else if edge != inner.header {
                        return Err(mismatch(l));
                    }
                    return terminal();
                }
                AsyncKind::Return => {
                    if result {
                        return Err(bad(l, "expected a Result exit"));
                    }
                    settle(&st, l, false)?;
                    return terminal();
                }
                AsyncKind::Acquire {
                    local,
                    ty,
                    id,
                    handler: cleanup,
                } => {
                    self.owner(ty, l)?;
                    if id.parse::<u64>().is_err() && st.get(id) != Some(&Value::Number) {
                        return Err(bad(l, "expected u64 acquisition id"));
                    }
                    if let Some(block) = cleanup {
                        self.fallback(&mut st, local, ty, block, l)?;
                    }
                    bind(
                        &mut st,
                        local,
                        Value::Owner(ty.clone(), cleanup.is_some()),
                        l,
                    )?;
                }
                AsyncKind::Read {
                    local,
                    request,
                    handler: failure,
                } => {
                    if !result || spend(&mut st, request, l)? != Value::Request {
                        return Err(bad(l, "expected request in Result function"));
                    }
                    suspend(&st, l)?;
                    if let Some((name, block)) = failure {
                        let mut error = st.clone();
                        bind(&mut error, name, Value::Error, l)?;
                        // Error handlers must diverge; they cannot jump into an outer loop.
                        if self.block(error, block, true, None)?.is_some() {
                            return Err(bad(l, "expected explicit Result exit"));
                        }
                    } else {
                        settle(&st, l, true)?;
                    }
                    bind(&mut st, local, Value::Text, l)?;
                }
                AsyncKind::Yield => suspend(&st, l)?,
                AsyncKind::Consume(name, method, arg) => {
                    let Value::Owner(ty, _) = spend(&mut st, name, l)? else {
                        return Err(moved(l));
                    };
                    let kind = match arg {
                        LValue::None => LArg::None,
                        LValue::Literal(_) => LArg::Text,
                        LValue::Ref(n) => match st.get(n) {
                            Some(Value::Error) => LArg::Error,
                            Some(Value::Text) => LArg::Text,
                            _ => return Err(bad(l, "expected owned text or error")),
                        },
                    };
                    if method == "cancel" && kind == LArg::None {
                        self.cancellable(&ty, l)?;
                    } else if !self
                        .owner(&ty, l)?
                        .methods
                        .iter()
                        .any(|(m, k)| m == method && *k == kind)
                    {
                        return Err(bad(l, "invalid consume method"));
                    }
                }
                AsyncKind::Start(n, target, args) => {
                    self.start(&mut st, target, args, l)?;
                    bind(&mut st, n, Value::Future, l)?;
                }
                AsyncKind::Await(n) | AsyncKind::Cancel(n) => {
                    if st.get(n) != Some(&Value::Future) {
                        return Err(future(l));
                    }
                    spend(&mut st, n, l)?;
                    if matches!(s.kind, AsyncKind::Await(_)) {
                        suspend(&st, l)?;
                    }
                }
                AsyncKind::Discard(n) => {
                    return Err(if st.get(n) == Some(&Value::Future) {
                        future(l)
                    } else {
                        moved(l)
                    });
                }
                AsyncKind::Ok(n) | AsyncKind::Err(n) => {
                    let expected = if matches!(s.kind, AsyncKind::Ok(_)) {
                        Value::Text
                    } else {
                        Value::Error
                    };
                    if !result || st.get(n) != Some(&expected) || i + 1 != body.len() {
                        return Err(bad(l, "invalid or nonfinal Result exit"));
                    }
                    settle(&st, l, false)?;
                    return terminal();
                }
                AsyncKind::Log(_) => {
                    return Err(bad(l, "unsupported async operation"));
                }
            }
        }
        Ok(Some(st))
    }
}

pub(super) fn verify(program: &AsyncProgram, types: &[LinearType]) -> Check {
    let ctx = Context { program, types };
    let mut implemented = HashSet::new();
    for (name, field, line) in &program.implementations {
        if !program.protocol || !implemented.insert(name) || ctx.owner(name, *line)?.field != *field
        {
            return Err(bad(
                *line,
                "missing protocol, duplicated impl or incorrect cancellation field",
            ));
        }
    }
    for f in &program.functions {
        check_name(&f.name, f.line)?;
        let mut st = State::new();
        for (name, ty) in &f.params {
            bind(&mut st, name, ctx.parameter(ty, f.line)?, f.line)?;
        }
        if let Some(end) = ctx.block(st, &f.body, f.result, None)? {
            settle(&end, f.line, false)?;
            if f.result {
                return Err(bad(f.line, "expected explicit Result exit"));
            }
        }
    }
    reject_cycles(&program.functions)?;
    if let Some(t) = types.iter().find(|t| t.opaque) {
        return Err(bad(t.line, "opaque owner requires a constructor"));
    }
    Ok(())
}

// A by-value child future contributes to its parent's layout. No boxing
// is implicit. Only unit helpers can be children; walk their nested blocks.
fn reject_cycles(functions: &[AsyncFn]) -> Check {
    let mut remaining = HashMap::new();
    let mut parents: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut ready = Vec::new();
    for f in functions.iter().filter(|f| !f.result) {
        let mut count = 0;
        let mut pending = vec![f.body.as_slice()];
        while let Some(block) = pending.pop() {
            for s in block {
                match &s.kind {
                    AsyncKind::Start(_, target, _) => {
                        parents.entry(target).or_default().push(&f.name);
                        count += 1;
                    }
                    AsyncKind::If(_, left, right) => {
                        pending.push(left);
                        pending.push(right);
                    }
                    AsyncKind::Loop(body) => pending.push(body),
                    _ => {}
                }
            }
        }
        remaining.insert(f.name.as_str(), count);
        if count == 0 {
            ready.push(f.name.as_str());
        }
    }
    while let Some(child) = ready.pop() {
        for &parent in parents.get(child).into_iter().flatten() {
            let count = remaining.get_mut(parent).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.push(parent);
            }
        }
    }
    if let Some(f) = functions
        .iter()
        .find(|f| remaining.get(f.name.as_str()).is_some_and(|n| *n != 0))
    {
        return Err(bad(f.line, "recursive async helpers require indirection"));
    }
    Ok(())
}
