//! Each immutable binding is a unique place. A phi expression joins its
//! result into one new place only if both residual ownership maps agree.
use super::*;
use std::collections::{BTreeMap, HashSet};
type Check<T = ()> = Result<T, Diagnostic>;
fn bad(l: usize, m: &str) -> Diagnostic {
    Diagnostic::new("E-TYPE", l, m)
}
fn illegal(l: usize) -> Diagnostic {
    Diagnostic::new(
        "E-LIN-004",
        l,
        "invalid transfer, duplicate use or unchecked escape",
    )
}
fn mismatch(l: usize) -> Diagnostic {
    Diagnostic::new(
        "E-LIN-002",
        l,
        "ownership differs across control-flow edges",
    )
}
fn leak(l: usize) -> Diagnostic {
    Diagnostic::new("E-LIN-003", l, "live owner left at exit")
}

#[derive(Clone, PartialEq, Eq)]
enum Value {
    Number,
    Flag,
    Text,
    Error,
    Owner(String),
    Spent,
}
type State = BTreeMap<String, Value>;
fn bind(st: &mut State, n: &str, v: Value, l: usize) -> Check {
    if n.starts_with("__blz")
        || matches!(n, "Some" | "None" | "Ok" | "Err" | "Theme" | "SessionId")
        || st.insert(n.into(), v).is_some()
    {
        return Err(bad(l, "reserved or duplicate binding"));
    }
    Ok(())
}
fn take(st: &mut State, n: &str, l: usize) -> Check<String> {
    match st.insert(n.into(), Value::Spent) {
        Some(Value::Owner(ty)) => Ok(ty),
        Some(Value::Spent) => Err(illegal(l)),
        _ => Err(bad(l, "expected owner")),
    }
}
fn live(st: &State) -> bool {
    st.values().any(|v| matches!(v, Value::Owner(_)))
}
fn project(mut st: State, entry: &State, l: usize, loop_edge: bool) -> Check<State> {
    if st
        .iter()
        .any(|(n, v)| !entry.contains_key(n) && matches!(v, Value::Owner(_)))
    {
        return Err(if loop_edge { mismatch(l) } else { leak(l) });
    }
    st.retain(|n, _| entry.contains_key(n));
    Ok(st)
}
fn join(a: Option<State>, b: Option<State>, l: usize) -> Check<Option<State>> {
    if a.is_some() && b.is_some() && a != b {
        return Err(mismatch(l));
    }
    Ok(a.or(b))
}
fn condition(st: &State, n: &str, l: usize) -> Check {
    if !matches!(n, "true" | "false") && st.get(n) != Some(&Value::Flag) {
        return Err(bad(l, "expected bool"));
    }
    Ok(())
}
struct Frame {
    header: State,
    exit: Option<State>,
}
struct Checker<'a> {
    types: &'a [LinearType],
    functions: &'a [LinearFn],
    ret: &'a LRet,
    loops: Vec<Frame>,
    calls: HashSet<String>,
}
impl Checker<'_> {
    fn owner(&self, n: &str, l: usize) -> Check<&LinearType> {
        self.types
            .iter()
            .find(|t| t.name == n)
            .ok_or_else(|| bad(l, "unknown linear type"))
    }
    fn param(&self, ty: &str, l: usize) -> Check<Value> {
        Ok(match ty {
            "u64" => Value::Number,
            "bool" => Value::Flag,
            _ => Value::Owner(self.owner(ty, l)?.name.clone()),
        })
    }
    fn call(
        &mut self,
        st: &mut State,
        n: &str,
        args: &[String],
        l: usize,
    ) -> Check<Option<String>> {
        let f = self
            .functions
            .iter()
            .find(|f| f.name == n)
            .ok_or_else(|| illegal(l))?;
        if st.contains_key(n) || args.len() != f.params.len() {
            return Err(bad(l, "shadowed function or wrong arity"));
        }
        for (arg, (_, ty)) in args.iter().zip(&f.params) {
            let expected = self.param(ty, l)?;
            if st.get(arg) == Some(&Value::Spent) {
                return Err(illegal(l));
            }
            if st.get(arg) != Some(&expected) {
                return Err(bad(l, "argument type mismatch"));
            }
            if matches!(expected, Value::Owner(_)) {
                take(st, arg, l)?;
            }
        }
        self.calls.insert(n.into());
        match &f.ret {
            LRet::Unit => Ok(None),
            LRet::Owner(ty) => Ok(Some(ty.clone())),
            LRet::Result => Err(bad(l, "fallible helper calls are not supported")),
        }
    }
    fn expr(&mut self, st: &mut State, e: &LExpr, l: usize) -> Check<String> {
        match e {
            LExpr::Begin(ty, arg) => {
                self.owner(ty, l)?;
                if st.get(arg) != Some(&Value::Number) && arg.parse::<u64>().is_err() {
                    return Err(bad(l, "begin requires u64"));
                }
                Ok(ty.clone())
            }
            LExpr::Move(n) => take(st, n, l),
            LExpr::Call(n, args) => self
                .call(st, n, args, l)?
                .ok_or_else(|| bad(l, "expected owner result")),
            LExpr::Phi(cond, a, b) => {
                condition(st, cond, l)?;
                let mut right = st.clone();
                let ty = self.expr(st, a, l)?;
                if self.expr(&mut right, b, l)? != ty || *st != right {
                    return Err(mismatch(l));
                }
                Ok(ty)
            }
        }
    }

    fn block(&mut self, body: &[LStmt], mut st: State) -> Check<Option<State>> {
        for (i, s) in body.iter().enumerate() {
            let l = s.line;
            let next = match &s.kind {
                LKind::Forbidden => return Err(illegal(l)),
                LKind::Bind(n, e) => {
                    let ty = self.expr(&mut st, e, l)?;
                    bind(&mut st, n, Value::Owner(ty), l)?;
                    Some(st)
                }
                LKind::Consume(n, method, arg) => {
                    let ty = take(&mut st, n, l)?;
                    let actual = match arg {
                        LValue::None => LArg::None,
                        LValue::Literal(_) => LArg::Text,
                        LValue::Ref(r) => match st.get(r) {
                            Some(Value::Text) => LArg::Text,
                            Some(Value::Error) => LArg::Error,
                            _ => return Err(bad(l, "expected text or error reference")),
                        },
                    };
                    if !self
                        .owner(&ty, l)?
                        .methods
                        .iter()
                        .any(|(m, a)| m == method && *a == actual)
                    {
                        return Err(illegal(l));
                    }
                    Some(st)
                }
                LKind::Call(n, args) => {
                    if self.call(&mut st, n, args, l)?.is_some() {
                        return Err(illegal(l));
                    }
                    Some(st)
                }
                LKind::Fetch(n, handler) => {
                    if *self.ret != LRet::Result {
                        return Err(bad(l, "fetch requires a Result function"));
                    }
                    if let Some((err, body)) = handler {
                        let mut failure = st.clone();
                        bind(&mut failure, err, Value::Error, l)?;
                        if self.block(body, failure)?.is_some() {
                            return Err(bad(l, "error handler must diverge"));
                        }
                    } else if live(&st) {
                        return Err(Diagnostic::new(
                            "E-LIN-001",
                            l,
                            "? would abandon a live owner",
                        ));
                    }
                    bind(&mut st, n, Value::Text, l)?;
                    Some(st)
                }
                LKind::If(cond, a, b) => {
                    condition(&st, cond, l)?;
                    let mut branch = |body: &[LStmt]| {
                        self.block(body, st.clone())?
                            .map(|s| project(s, &st, l, false))
                            .transpose()
                    };
                    join(branch(a)?, branch(b)?, l)?
                }
                LKind::Loop(body) => {
                    self.loops.push(Frame {
                        header: st.clone(),
                        exit: None,
                    });
                    let back = self.block(body, st.clone())?;
                    let frame = self.loops.pop().unwrap();
                    if let Some(back) = back
                        && project(back, &st, l, true)? != st
                    {
                        return Err(mismatch(l));
                    }
                    frame.exit
                }
                LKind::Break | LKind::Continue => {
                    let frame = self
                        .loops
                        .last_mut()
                        .ok_or_else(|| bad(l, "not inside a loop"))?;
                    let edge = project(st, &frame.header, l, true)?;
                    if matches!(s.kind, LKind::Break) {
                        frame.exit = join(frame.exit.take(), Some(edge), l)?;
                    } else if edge != frame.header {
                        return Err(mismatch(l));
                    }
                    None
                }
                LKind::Return(exit) => {
                    let valid = match (exit, self.ret) {
                        (LExit::Unit, LRet::Unit) => true,
                        (LExit::Owner(n), LRet::Owner(ty)) => take(&mut st, n, l)? == *ty,
                        (LExit::Ok(n), LRet::Result) => st.get(n) == Some(&Value::Text),
                        (LExit::Err(n), LRet::Result) => st.get(n) == Some(&Value::Error),
                        _ => false,
                    };
                    if !valid {
                        return Err(bad(l, "return type mismatch"));
                    }
                    if live(&st) {
                        return Err(leak(l));
                    }
                    None
                }
            };
            let Some(next) = next else {
                if i + 1 != body.len() {
                    return Err(bad(body[i + 1].line, "unreachable statement"));
                }
                return Ok(None);
            };
            st = next;
        }
        Ok(Some(st))
    }
}

pub(super) fn verify(types: &[LinearType], functions: &[LinearFn]) -> Check {
    for t in types {
        let mut seen = HashSet::from(["begin"]);
        for (name, _) in &t.methods {
            if !seen.insert(name.as_str()) {
                return Err(bad(t.line, "duplicate method"));
            }
        }
        bind(&mut State::new(), &t.field, Value::Number, t.line)?;
    }
    let mut graph = BTreeMap::new();
    for f in functions {
        let mut c = Checker {
            types,
            functions,
            ret: &f.ret,
            loops: Vec::new(),
            calls: HashSet::new(),
        };
        let mut st = State::new();
        for (n, ty) in &f.params {
            bind(&mut st, n, c.param(ty, f.line)?, f.line)?;
        }
        if let LRet::Owner(n) = &f.ret {
            c.owner(n, f.line)?;
        }
        if let Some(exit) = c.block(&f.body, st)? {
            if live(&exit) {
                return Err(leak(f.line));
            }
            if f.ret != LRet::Unit {
                return Err(bad(f.line, "missing return"));
            }
        }
        graph.insert(f.name.as_str(), (f.line, c.calls));
    }
    // Transfer targets must themselves be checked. No recursive call chains yet.
    while !graph.is_empty() {
        let before = graph.len();
        let leaves: HashSet<_> = graph
            .iter()
            .filter_map(|(&n, (_, deps))| deps.is_empty().then_some(n))
            .collect();
        graph.retain(|n, (_, deps)| {
            deps.retain(|d| !leaves.contains(d.as_str()));
            !leaves.contains(n)
        });
        if before == graph.len() {
            return Err(bad(
                graph.values().next().unwrap().0,
                "recursive linear helpers unsupported",
            ));
        }
    }
    Ok(())
}
