//! Validation for the domain/cell language subset.
use super::*;
use std::collections::{HashMap, HashSet};

type Check<T = ()> = std::result::Result<T, Diagnostic>;

fn error(code: &'static str, line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new(code, line, message)
}
fn ty(line: usize, message: impl Into<String>) -> Diagnostic {
    error("E-TYPE", line, message)
}
fn perm(line: usize, message: impl Into<String>) -> Diagnostic {
    error("E-PERM-001", line, message)
}

#[derive(Copy, Clone, PartialEq)]
enum Binding {
    Root,
    Alias,
    Text,
    Loan,
}

fn escape(line: usize) -> Diagnostic {
    error(
        "E-DOM-002",
        line,
        "cell access cannot cross domain boundaries or suspension",
    )
}

type Functions<'a> = HashMap<&'a str, &'a DomainFn>;

pub(super) fn verify(functions: &[DomainFn]) -> Check {
    let sigs: Functions = functions.iter().map(|f| (f.name.as_str(), f)).collect();
    for f in functions {
        if f.name.starts_with("__blz") {
            return Err(ty(f.line, "reserved name"));
        }
        if f.params.is_empty() {
            if f.effect.is_some() {
                return Err(ty(f.line, "drivers cannot declare an effect"));
            }
            let mut expired = HashSet::new();
            for s in &f.body {
                match &s.kind {
                    DKind::Scope(domain, stmts) => {
                        let mut scope = Scope::new(&sigs, domain, true, &expired);
                        scope.check(stmts)?;
                        let names: Vec<_> = scope.vars.into_keys().collect();
                        expired.extend(names);
                    }
                    _ if expired_use(&s.kind, &expired) => return Err(escape(s.line)),
                    _ => return Err(ty(s.line, "expected with domain")),
                }
            }
        } else {
            let (domain, write) = f
                .effect
                .as_ref()
                .ok_or_else(|| perm(f.line, "expected a domain effect"))?;
            let expired = HashSet::new();
            let mut scope = Scope::new(&sigs, domain, *write, &expired);
            for (name, d) in &f.params {
                if d.as_ref().is_some_and(|d| d != domain) {
                    return Err(ty(f.line, "mismatched domain"));
                }
                scope.bind(
                    name,
                    if d.is_some() {
                        Binding::Alias
                    } else {
                        Binding::Text
                    },
                    f.line,
                )?;
            }
            scope.check(&f.body)?;
        }
    }
    // Without branches a helper cycle can never terminate. Remove sinks
    // until the graph is empty or only cycles and their callers remain.
    let mut pending: HashMap<_, _> = functions
        .iter()
        .map(|f| (f.name.as_str(), 0usize))
        .collect();
    let mut callers: HashMap<&str, Vec<&str>> = HashMap::new();
    for f in functions {
        for s in &f.body {
            if let DKind::Call(name, _) = &s.kind {
                *pending.get_mut(f.name.as_str()).unwrap() += 1;
                callers.entry(name).or_default().push(&f.name);
            }
        }
    }
    let mut ready: Vec<_> = pending
        .iter()
        .filter_map(|(&name, &count)| (count == 0).then_some(name))
        .collect();
    while let Some(callee) = ready.pop() {
        for &caller in callers.get(callee).into_iter().flatten() {
            let count = pending.get_mut(caller).unwrap();
            *count -= 1;
            if *count == 0 {
                ready.push(caller);
            }
        }
    }
    if let Some(f) = functions.iter().find(|f| pending[f.name.as_str()] != 0) {
        return Err(ty(f.line, "nonterminating domain call chain"));
    }
    Ok(())
}

fn expired_use(stmt: &DKind, names: &HashSet<String>) -> bool {
    let expired = |arg: &DArg| matches!(arg,DArg::Var(n) if names.contains(n));
    match stmt {
        DKind::Return(n)
        | DKind::Alias(_, n)
        | DKind::Borrow(_, n)
        | DKind::Assert(n, _)
        | DKind::Len(n) => names.contains(n),
        DKind::Set(n, a) => names.contains(n) || expired(a),
        DKind::Call(_, args) => args.iter().any(expired),
        _ => false,
    }
}

// Every cell in one environment belongs to the same fresh brand. Helper
// domain names are formal parameters, instantiated at each call site.
struct Scope<'a> {
    sigs: &'a Functions<'a>,
    domain: &'a str,
    write: bool,
    expired: &'a HashSet<String>,
    vars: HashMap<String, Binding>,
    moved: HashSet<String>,
}
impl<'a> Scope<'a> {
    fn new(
        sigs: &'a Functions<'a>,
        domain: &'a str,
        write: bool,
        expired: &'a HashSet<String>,
    ) -> Self {
        Self {
            sigs,
            domain,
            write,
            expired,
            vars: HashMap::new(),
            moved: HashSet::new(),
        }
    }
    fn bind(&mut self, name: &str, b: Binding, line: usize) -> Check {
        if name.starts_with("__blz")
            || matches!(name, "Some" | "None" | "Ok" | "Err")
            || self.vars.insert(name.to_owned(), b).is_some()
        {
            return Err(ty(line, format!("duplicate or reserved binding: {name}")));
        }
        Ok(())
    }
    fn lookup(&self, name: &str, line: usize) -> Check<Binding> {
        match self.vars.get(name) {
            Some(b) => Ok(*b),
            None if self.expired.contains(name) => Err(escape(line)),
            None => Err(ty(line, format!("unknown binding: {name}"))),
        }
    }
    fn cell(&self, name: &str, line: usize) -> Check {
        if matches!(self.lookup(name, line)?, Binding::Root | Binding::Alias) {
            Ok(())
        } else {
            Err(ty(line, "expected cell"))
        }
    }
    fn text(&mut self, arg: &DArg, line: usize) -> Check {
        if let DArg::Var(n) = arg
            && (self.lookup(n, line)? != Binding::Text || !self.moved.insert(n.clone()))
        {
            return Err(ty(line, "expected an unmoved String"));
        }
        Ok(())
    }
    fn check(&mut self, body: &[DStmt]) -> Check {
        // No branches or rebinding: the furthest last-use of a loan already
        // acquired is exactly the boundary before which writes are forbidden.
        let mut last = HashMap::new();
        for (i, s) in body.iter().enumerate() {
            if let DKind::Len(n) = &s.kind {
                last.insert(n, i);
            }
        }
        let mut until = 0;
        for (i, s) in body.iter().enumerate() {
            let line = s.line;
            let writes = match &s.kind {
                DKind::Scope(..) => return Err(ty(line, "nested domain not supported")),
                DKind::Await => return Err(escape(line)),
                DKind::Return(n) => {
                    if self.lookup(n, line)? == Binding::Text {
                        return Err(ty(line, "String returns not supported"));
                    }
                    return Err(escape(line));
                }
                DKind::New(n, d) => {
                    if d != self.domain {
                        return Err(escape(line));
                    }
                    self.bind(n, Binding::Root, line)?;
                    false
                }
                DKind::Alias(n, c) => {
                    self.cell(c, line)?;
                    self.bind(n, Binding::Alias, line)?;
                    false
                }
                DKind::Borrow(n, c) => {
                    self.cell(c, line)?;
                    self.bind(n, Binding::Loan, line)?;
                    until = until.max(last.get(n).copied().unwrap_or(i));
                    false
                }
                DKind::Len(n) => {
                    if self.lookup(n, line)? != Binding::Loan {
                        return Err(ty(line, "expected title reference"));
                    }
                    false
                }
                DKind::Assert(c, _) => {
                    self.cell(c, line)?;
                    false
                }
                DKind::Set(c, arg) => {
                    self.cell(c, line)?;
                    self.text(arg, line)?;
                    true
                }
                DKind::Call(name, args) => {
                    let g = self
                        .sigs
                        .get(name.as_str())
                        .ok_or_else(|| ty(line, "unknown helper"))?;
                    let (_, write) = g
                        .effect
                        .as_ref()
                        .ok_or_else(|| ty(line, "expected helper with domain effect"))?;
                    if self.vars.contains_key(name) || args.len() != g.params.len() {
                        return Err(ty(line, "shadowed helper or wrong arity"));
                    }
                    for (arg, (_, d)) in args.iter().zip(&g.params) {
                        if d.is_some() {
                            let DArg::Var(n) = arg else {
                                return Err(ty(line, "expected cell alias"));
                            };
                            if self.lookup(n, line)? != Binding::Alias {
                                return Err(ty(line, "expected cell alias"));
                            }
                        } else {
                            self.text(arg, line)?;
                        }
                    }
                    *write
                }
            };
            if writes && !self.write {
                return Err(perm(line, "cannot write through a read-only domain"));
            }
            if writes && i < until {
                return Err(error(
                    "E-DOM-001",
                    line,
                    "write conflicts with a live content reference",
                ));
            }
        }
        Ok(())
    }
}
