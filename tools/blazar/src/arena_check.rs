//! Validation for the arena and tether subset (Phase 1d).
//!
//! Checks binding resolution, element and brand typing, return-shape flow,
//! helper arity with forward references, transitive structural effects with
//! cycle rejection, tether exclusion, and escape rules.
use super::*;
use std::collections::{HashMap, HashSet};

type Check<T = ()> = Result<T, Diagnostic>;
type Sigs<'a> = HashMap<&'a str, &'a ArenaFn>;
// Per helper: whether it structurally mutates each parameter (transitively).
type Effects = HashMap<String, Vec<bool>>;

const MAX_TETHER_ARITY: usize = 4;

// Keywords and identifier syntax are enforced by the shared lexer.
const RESERVED: &[&str] = &[
    "Theme",
    "SessionId",
    "Some",
    "None",
    "Ok",
    "Err",
    "String",
    "Option",
    "Handle",
];
fn ty(line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-TYPE", line, message)
}
fn perm(line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-PERM-001", line, message)
}
fn conflict(line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-TETHER-001", line, message)
}
fn brand_error(line: usize, message: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-ARENA-001", line, message)
}

fn check_ident(name: &str, line: usize) -> Check {
    if !name.starts_with("__blz") && !RESERVED.contains(&name) && !ARENA_NAMES.contains(&name) {
        Ok(())
    } else {
        Err(ty(
            line,
            format!("invalid or reserved identifier: {name:?}"),
        ))
    }
}

fn check_elem(elem: &str, line: usize) -> Check {
    if elem == "Node" || elem == "Session" {
        Ok(())
    } else {
        Err(ty(line, format!("unsupported arena element: {elem}")))
    }
}

#[derive(Clone)]
enum Bind {
    // `param` is true for function parameters; scope arenas are always Session.
    Arena {
        elem: String,
        param: bool,
    },
    // `arena` is set only for keys produced by `to_key` inside a scope.
    Key {
        elem: String,
        arena: Option<String>,
    },
    Deltas,
    Handle {
        brand: String,
    },
    Tether {
        arena: String,
        elem: String,
        mutable: bool,
    },
}

#[derive(PartialEq, Eq)]
enum Zone {
    Top,
    Scope,
    Tether(String),
}

struct Ctx<'a> {
    sigs: &'a Sigs<'a>,
    effects: &'a Effects,
    ret: &'a ARet,
    // Every name ever declared in this function; reuse is shadowing.
    seen: HashSet<String>,
    // Currently visible names, truncated at block exit.
    names: Vec<(String, Bind)>,
}

impl Ctx<'_> {
    fn reserve(&mut self, name: &str, line: usize) -> Check {
        check_ident(name, line)?;
        if self.sigs.contains_key(name) || !self.seen.insert(name.to_owned()) {
            return Err(ty(line, format!("shadowed or duplicate binding: {name}")));
        }
        Ok(())
    }

    fn declare(&mut self, name: &str, bind: Bind, line: usize) -> Check {
        self.reserve(name, line)?;
        self.names.push((name.to_owned(), bind));
        Ok(())
    }

    fn lookup(&self, name: &str, line: usize) -> Check<Bind> {
        self.names
            .iter()
            .rev()
            .find(|(n, _)| n.as_str() == name)
            .map(|(_, b)| b.clone())
            .ok_or_else(|| ty(line, format!("unknown binding: {name}")))
    }

    // Returns (element, is_param).
    fn arena(&self, name: &str, line: usize) -> Check<(String, bool)> {
        match self.lookup(name, line)? {
            Bind::Arena { elem, param } => Ok((elem, param)),
            _ => Err(ty(line, format!("expected arena: {name}"))),
        }
    }

    fn scope_arena(&self, name: &str, line: usize) -> Check {
        match self.arena(name, line)? {
            (_, false) => Ok(()),
            _ => Err(ty(line, format!("{name} is not a scope arena"))),
        }
    }

    fn handle(&self, name: &str, arena: &str, line: usize) -> Check {
        match self.lookup(name, line)? {
            Bind::Handle { brand } if brand == arena => Ok(()),
            Bind::Handle { brand } => Err(brand_error(
                line,
                format!("handle {name} is branded for {brand}, not {arena}"),
            )),
            _ => Err(ty(line, format!("expected handle: {name}"))),
        }
    }

    fn key(&self, name: &str, elem: &str, line: usize) -> Check {
        match self.lookup(name, line)? {
            Bind::Key { elem: e, .. } if e == elem => Ok(()),
            _ => Err(ty(line, format!("expected {elem} key: {name}"))),
        }
    }

    fn stale(&self, arena: &str, h: &str, k: &str, line: usize) -> Check {
        self.handle(h, arena, line)?;
        match self.lookup(k, line)? {
            Bind::Key { arena: Some(a), .. } if a == arena => Ok(()),
            Bind::Key { .. } => Err(brand_error(
                line,
                format!("key {k} is not from arena {arena}"),
            )),
            _ => Err(ty(line, format!("expected key: {k}"))),
        }
    }

    fn block(&mut self, stmts: &[AStmt], zone: &Zone) -> Check {
        let mark = self.names.len();
        self.stmts(stmts, zone)?;
        self.names.truncate(mark);
        Ok(())
    }

    fn stmts(&mut self, stmts: &[AStmt], zone: &Zone) -> Check {
        for s in stmts {
            self.stmt(s, zone)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &AStmt, zone: &Zone) -> Check {
        let line = s.line;
        match &s.kind {
            AKind::Scope(name, body) => {
                if *self.ret != ARet::Unit || matches!(zone, Zone::Tether(_)) {
                    return Err(ty(line, "arena scope is only allowed in unit functions"));
                }
                let mark = self.names.len();
                self.declare(
                    name,
                    Bind::Arena {
                        elem: "Session".to_owned(),
                        param: false,
                    },
                    line,
                )?;
                self.block(body, &Zone::Scope)?;
                self.names.truncate(mark);
            }
            AKind::Insert {
                local,
                brand,
                arena,
                label: _,
                fallible,
            } => {
                self.scope_arena(arena, line)?;
                if brand != arena {
                    return Err(brand_error(
                        line,
                        format!("insert into {arena} is branded {brand}"),
                    ));
                }
                if *fallible && *self.ret != ARet::Lifecycle {
                    return Err(ty(line, "fallible insert needs a Result return"));
                };
                self.declare(
                    local,
                    Bind::Handle {
                        brand: brand.clone(),
                    },
                    line,
                )?;
            }
            AKind::Key(local, arena, handle) => {
                self.scope_arena(arena, line)?;
                self.handle(handle, arena, line)?;
                self.declare(
                    local,
                    Bind::Key {
                        elem: "Session".to_owned(),
                        arena: Some(arena.clone()),
                    },
                    line,
                )?;
            }
            AKind::Op(arena, method, arg) => {
                let (elem, param) = self.arena(arena, line)?;
                if matches!(zone, Zone::Tether(t) if t == arena) {
                    return Err(conflict(
                        line,
                        format!("{arena} is structurally or borrow-accessed while tethered"),
                    ));
                }
                match method.as_str() {
                    "remove" | "get" => {
                        if param {
                            return Err(ty(line, "handle operations need a scope arena"));
                        }
                        self.handle(arg, arena, line)?;
                    }
                    "remove_by_key" | "get_by_key" => self.key(arg, &elem, line)?,
                    "clear" if arg.is_empty() => {}
                    "clear" => return Err(ty(line, "clear takes no argument")),
                    other => return Err(ty(line, format!("unknown arena method: {other}"))),
                }
            }
            AKind::Tether {
                mutable,
                locals,
                arena,
                keys,
                invalid_pair,
                body,
            } => {
                if !matches!(zone, Zone::Top) {
                    return Err(ty(line, "tether must be a top-level statement"));
                }
                if *invalid_pair != (*self.ret == ARet::Step) {
                    return Err(ty(
                        line,
                        "tether else branch does not match the return type",
                    ));
                }
                if locals.is_empty()
                    || locals.len() > MAX_TETHER_ARITY
                    || locals.len() != keys.len()
                {
                    return Err(ty(line, "tether arity must be 1 to 4 with matching keys"));
                }
                let (elem, _) = self.arena(arena, line)?;
                for key in keys {
                    self.key(key, &elem, line)?;
                }
                let mark = self.names.len();
                for local in locals {
                    self.declare(
                        local,
                        Bind::Tether {
                            arena: arena.clone(),
                            elem: elem.clone(),
                            mutable: *mutable,
                        },
                        line,
                    )?;
                }
                self.block(body, &Zone::Tether(arena.clone()))?;
                self.names.truncate(mark);
            }
            AKind::Loop {
                delta,
                slice,
                updates,
            } => {
                let Zone::Tether(t) = zone else {
                    return Err(ty(line, "loop must be directly inside a tether"));
                };
                if updates.is_empty() {
                    return Err(ty(line, "loop needs at least one update"));
                }
                if !matches!(self.lookup(slice, line)?, Bind::Deltas) {
                    return Err(ty(line, format!("loop slice must be deltas: {slice}")));
                }
                for (local, _) in updates {
                    match self.lookup(local, line)? {
                        Bind::Tether {
                            arena,
                            elem,
                            mutable,
                        } => {
                            if arena != *t {
                                return Err(ty(
                                    line,
                                    format!("{local} is not in the active tether"),
                                ));
                            }
                            if elem != "Node" {
                                return Err(ty(line, "loop requires a Node tether"));
                            }
                            if !mutable {
                                return Err(perm(line, "loop writes need a mutable tether"));
                            }
                        }
                        _ => {
                            return Err(ty(
                                line,
                                format!("loop update must name a tether: {local}"),
                            ));
                        }
                    }
                }
                self.reserve(delta, line)?;
            }
            AKind::Touch(local) => {
                let Zone::Tether(t) = zone else {
                    return Err(ty(line, "touch must be inside a tether"));
                };
                match self.lookup(local, line)? {
                    Bind::Tether {
                        arena,
                        elem,
                        mutable,
                    } => {
                        if arena != *t {
                            return Err(ty(line, format!("{local} is not in the active tether")));
                        }
                        if elem != "Session" {
                            return Err(ty(line, "touch requires a Session tether"));
                        }
                        if !mutable {
                            return Err(perm(line, "touch needs a mutable tether"));
                        }
                    }
                    _ => return Err(ty(line, format!("touch must name a tether: {local}"))),
                }
            }
            AKind::Call(name, args) => self.call(name, args, zone, line)?,
            AKind::Escape => {
                return Err(match zone {
                    Zone::Tether(_) => Diagnostic::new(
                        "E-TETHER-002",
                        line,
                        "tethered reference cannot escape or cross await",
                    ),
                    Zone::Scope => {
                        Diagnostic::new("E-ARENA-002", line, "arena scope cannot return or await")
                    }
                    Zone::Top => ty(
                        line,
                        "return or await outside a scope or tether is not in the subset",
                    ),
                });
            }
            AKind::Stale(..) => {
                return Err(ty(line, "stale lookup is only valid as a lifecycle tail"));
            }
            AKind::OkUnit => return Err(ty(line, "Ok(()) only ends a step function")),
        }
        Ok(())
    }

    fn call(&mut self, name: &str, args: &[String], zone: &Zone, line: usize) -> Check {
        let callee = self
            .sigs
            .get(name)
            .copied()
            .ok_or_else(|| ty(line, format!("unknown helper: {name}")))?;
        // This statement form cannot consume a Result.
        let allowed = callee.ret == ARet::Unit;
        if !allowed {
            return Err(ty(
                line,
                format!("{name} cannot be called from this function"),
            ));
        }
        if args.len() != callee.params.len() {
            return Err(ty(
                line,
                format!("{name} expects {} arguments", callee.params.len()),
            ));
        }
        let mut aliased: Vec<&str> = Vec::new();
        for (i, (arg, (_, want))) in args.iter().zip(&callee.params).enumerate() {
            let got = self.lookup(arg, line)?;
            let fits = match (want, &got) {
                (APType::Arena(e), Bind::Arena { elem, param: true }) => e == elem,
                (APType::Key(e), Bind::Key { elem, .. }) => e == elem,
                (APType::Deltas, Bind::Deltas) => true,
                _ => false,
            };
            if !fits {
                return Err(ty(
                    line,
                    format!("argument {arg} does not fit parameter {i} of {name}"),
                ));
            }
            if matches!(want, APType::Arena(_)) {
                if aliased.contains(&arg.as_str()) {
                    return Err(conflict(line, format!("aliased arena arguments to {name}")));
                }
                aliased.push(arg.as_str());
            }
            if matches!(zone, Zone::Tether(t) if t == arg) {
                let structural = self
                    .effects
                    .get(name)
                    .and_then(|e| e.get(i))
                    .copied()
                    .unwrap_or(false);
                let why = if structural {
                    "structural"
                } else {
                    "conflicting"
                };
                return Err(conflict(
                    line,
                    format!("{why} use of tethered arena {arg} via {name}"),
                ));
            }
        }
        Ok(())
    }

    fn lifecycle(&mut self, body: &[AStmt], line: usize) -> Check {
        let [only] = body else {
            return Err(ty(line, "lifecycle must be exactly one arena scope"));
        };
        let AKind::Scope(name, stmts) = &only.kind else {
            return Err(ty(only.line, "lifecycle must be exactly one arena scope"));
        };
        let Some((tail, rest)) = stmts.split_last() else {
            return Err(ty(
                only.line,
                "lifecycle scope must end with a stale lookup",
            ));
        };
        if matches!(tail.kind, AKind::Escape) {
            return Err(Diagnostic::new(
                "E-ARENA-002",
                tail.line,
                "cannot escape arena scope",
            ));
        }
        let AKind::Stale(arena, h, k) = &tail.kind else {
            return Err(ty(
                tail.line,
                "lifecycle scope must end with a stale lookup",
            ));
        };
        if arena != name {
            return Err(ty(tail.line, "stale lookup must use the scope arena"));
        }
        let mark = self.names.len();
        self.declare(
            name,
            Bind::Arena {
                elem: "Session".to_owned(),
                param: false,
            },
            only.line,
        )?;
        // Handles and keys from `rest` must stay visible to the tail.
        self.stmts(rest, &Zone::Scope)?;
        self.stale(arena, h, k, tail.line)?;
        self.names.truncate(mark);
        Ok(())
    }
}

fn check_fn(f: &ArenaFn, sigs: &Sigs, effects: &Effects) -> Check {
    let mut ctx = Ctx {
        sigs,
        effects,
        ret: &f.ret,
        seen: HashSet::new(),
        names: Vec::new(),
    };
    for (name, want) in &f.params {
        let bind = match want {
            APType::Arena(e) => {
                check_elem(e, f.line)?;
                Bind::Arena {
                    elem: e.clone(),
                    param: true,
                }
            }
            APType::Key(e) => {
                check_elem(e, f.line)?;
                Bind::Key {
                    elem: e.clone(),
                    arena: None,
                }
            }
            APType::Deltas => Bind::Deltas,
        };
        ctx.declare(name, bind, f.line)?;
    }
    match f.ret {
        ARet::Lifecycle => ctx.lifecycle(&f.body, f.line),
        ARet::Unit => ctx.block(&f.body, &Zone::Top),
        ARet::Step => match f.body.split_last() {
            Some((last, rest)) if matches!(last.kind, AKind::OkUnit) => ctx.block(rest, &Zone::Top),
            _ => Err(ty(f.line, "step function must end with Ok(())")),
        },
    }
}

// Collects every call site, including those nested in scopes and tethers.
fn collect_calls<'a>(stmts: &'a [AStmt], out: &mut Vec<(usize, &'a str)>) {
    for s in stmts {
        match &s.kind {
            AKind::Call(name, _) => out.push((s.line, name.as_str())),
            AKind::Scope(_, body) | AKind::Tether { body, .. } => collect_calls(body, out),
            _ => {}
        }
    }
}

// Use an explicit work stack so source call depth never consumes Rust stack.
fn postorder<'a>(functions: &'a [ArenaFn], sigs: &Sigs<'a>) -> Check<Vec<&'a ArenaFn>> {
    let mut seen = HashSet::new();
    let mut active = HashSet::new();
    let mut order = Vec::new();
    for root in functions {
        let mut work = vec![(root, false)];
        while let Some((f, exit)) = work.pop() {
            if exit {
                active.remove(&f.name);
                order.push(f);
                continue;
            }
            if active.contains(&f.name) {
                return Err(ty(f.line, "recursive arena helpers are unsupported"));
            }
            if !seen.insert(&f.name) {
                continue;
            }
            active.insert(&f.name);
            work.push((f, true));
            let mut calls = Vec::new();
            collect_calls(&f.body, &mut calls);
            for (line, name) in calls {
                let callee = sigs
                    .get(name)
                    .ok_or_else(|| ty(line, format!("unknown helper: {name}")))?;
                work.push((*callee, false));
            }
        }
    }
    Ok(order)
}

// Propagates structural mutation of arena parameters through helper calls.
// Callees come first in `order`, so their effects are already known.
fn infer(order: &[&ArenaFn]) -> Effects {
    let mut effects = Effects::new();
    for f in order {
        let index: HashMap<&str, usize> = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, (_, want))| matches!(want, APType::Arena(_)))
            .map(|(i, (name, _))| (name.as_str(), i))
            .collect();
        let mut marks = vec![false; f.params.len()];
        mark(&f.body, &index, &effects, &mut marks);
        effects.insert(f.name.clone(), marks);
    }
    effects
}

fn mark(stmts: &[AStmt], index: &HashMap<&str, usize>, effects: &Effects, marks: &mut [bool]) {
    for s in stmts {
        match &s.kind {
            AKind::Op(arena, method, _)
                if matches!(method.as_str(), "remove" | "remove_by_key" | "clear") =>
            {
                if let Some(&i) = index.get(arena.as_str()) {
                    marks[i] = true;
                }
            }
            AKind::Call(name, args) => {
                if let Some(eff) = effects.get(name.as_str()) {
                    for (j, arg) in args.iter().enumerate() {
                        if eff.get(j).copied().unwrap_or(false)
                            && let Some(&i) = index.get(arg.as_str())
                        {
                            marks[i] = true;
                        }
                    }
                }
            }
            AKind::Scope(_, body) | AKind::Tether { body, .. } => mark(body, index, effects, marks),
            _ => {}
        }
    }
}

pub(super) fn verify(functions: &[ArenaFn]) -> Result<(), Diagnostic> {
    let mut sigs: Sigs = HashMap::new();
    for f in functions {
        check_ident(&f.name, f.line)?;
        if sigs.insert(f.name.as_str(), f).is_some() {
            return Err(ty(f.line, format!("duplicate function: {}", f.name)));
        }
    }
    let order = postorder(functions, &sigs)?;
    let effects = infer(&order);
    for f in functions {
        check_fn(f, &sigs, &effects)?;
    }
    Ok(())
}
