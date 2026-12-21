//! The evaluator accepts only a closed AST. It cannot invoke runtime functions,
//! evaluate Rust text, load modules, or ask the host for data.
use super::*;
use crate::ct_budget::Budget;
use std::collections::HashMap;

type Check<T = ()> = Result<T, Diagnostic>;
fn invalid(line: usize, why: &str) -> Diagnostic {
    Diagnostic::new("E-TYPE", line, why)
}
fn forbidden(line: usize) -> Diagnostic {
    Diagnostic::new(
        "E-CT-001",
        line,
        "only comptime functions may be called during reflection",
    )
}

#[derive(Clone, Copy)]
struct Item<'a> {
    name: &'a str,
    ty: Option<&'a str>,
}
#[derive(Default)]
struct Schema<'a> {
    private: Vec<&'a str>,
    fields: Vec<Item<'a>>,
    regions: Vec<Item<'a>>,
}
impl<'a> Schema<'a> {
    fn visible(&self, name: &str, line: usize) -> Check {
        if self.private.contains(&name) {
            return Err(Diagnostic::new(
                "E-CT-003",
                line,
                "field is not visible in this module",
            ));
        }
        Ok(())
    }
    fn field(&self, name: &str, l: usize, budget: &mut Budget) -> Check<&'a str> {
        self.visible(name, l)?;
        let mut found = None;
        for f in &self.fields {
            budget.step(l)?;
            if f.name != name {
                continue;
            }
            if found.is_some() {
                return Err(invalid(l, "ambiguous field name across regions"));
            }
            found = f.ty;
        }
        found.ok_or_else(|| invalid(l, "unknown reflected field"))
    }
}

// The request fixture is the serializable IPC surface, not the live runtime
// request or its credentials. Local declarations take precedence.
fn schemas(p: &Program) -> HashMap<&str, Schema<'_>> {
    let mut map = HashMap::new();
    for (ty, fields, regions) in [
        (
            "StreamTurnRequest",
            &[
                ("backend", "String", true),
                ("model", "String", true),
                ("prompt", "String", true),
                ("routed_display_name", "String", true),
                ("allow_live_cli", "bool", true),
            ][..],
            &[("request", true)][..],
        ),
        (
            "OtherModStruct",
            &[("id", "u64", true), ("secret", "CancellationToken", false)][..],
            &[("public_data", true), ("private_data", false)][..],
        ),
    ] {
        map.insert(
            ty,
            Schema {
                private: fields.iter().filter(|f| !f.2).map(|f| f.0).collect(),
                fields: fields
                    .iter()
                    .filter(|f| f.2)
                    .map(|&(name, ty, _)| Item { name, ty: Some(ty) })
                    .collect(),
                regions: regions
                    .iter()
                    .filter(|r| r.1)
                    .map(|&(name, _)| Item { name, ty: None })
                    .collect(),
            },
        );
    }
    for row in &p.rows {
        let fields = row
            .fields
            .iter()
            .map(|(name, ty)| Item { name, ty: Some(ty) })
            .collect();
        map.insert(
            row.name.as_str(),
            Schema {
                fields,
                ..Schema::default()
            },
        );
    }
    for record in &p.structs {
        let mut schema = Schema::default();
        for region in &record.regions {
            schema.regions.push(Item {
                name: &region.name,
                ty: None,
            });
            for (name, ty) in &region.fields {
                schema.fields.push(Item { name, ty: Some(ty) });
            }
        }
        map.insert(record.name.as_str(), schema);
    }
    map
}

#[derive(Default, Clone, Copy)]
struct Env<'a> {
    parameter: Option<(&'a str, &'a str)>,
    base: usize,
    end: usize,
    frames: usize,
}
impl<'a> Env<'a> {
    fn resolve(self, n: &'a str) -> &'a str {
        self.parameter
            .filter(|(name, _)| *name == n)
            .map_or(n, |(_, ty)| ty)
    }
}

struct Eval<'a> {
    schemas: &'a HashMap<&'a str, Schema<'a>>,
    functions: HashMap<&'a str, &'a CtFn>,
    bindings: Vec<(&'a str, Item<'a>)>,
    budget: Budget,
}

impl<'a> Eval<'a> {
    fn item(&self, env: Env<'a>, name: &str, line: usize) -> Check<Item<'a>> {
        self.bindings[env.base..env.end]
            .iter()
            .rev()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| *v)
            .ok_or_else(|| invalid(line, "unknown reflection binding"))
    }
    fn named(&self, env: Env<'a>, n: &'a str, l: usize) -> Check<&'a str> {
        let name = env.resolve(n);
        if self.schemas.contains_key(name)
            || matches!(
                name,
                "bool"
                    | "u64"
                    | "f32"
                    | "String"
                    | "Theme"
                    | "SessionId"
                    | "BridgeSettings"
                    | "CancellationToken"
                    | "Option<CancellationToken>"
            )
        {
            Ok(name)
        } else {
            Err(invalid(l, "unknown reflected type"))
        }
    }
    fn ty(&mut self, env: Env<'a>, expr: &'a CtType, l: usize) -> Check<&'a str> {
        self.budget.step(l)?;
        match expr {
            CtType::Named(n) => self.named(env, n, l),
            CtType::Member(n) => self
                .item(env, n, l)?
                .ty
                .ok_or_else(|| invalid(l, "regions do not have field types")),
            CtType::Field(t, n) => self
                .schemas
                .get(env.resolve(t))
                .ok_or_else(|| invalid(l, "expected record"))?
                .field(n, l, &mut self.budget),
        }
    }

    fn message(&mut self, env: Env<'a>, parts: &'a [CtText], l: usize) -> Check {
        // Size before allocating: a short reflected expression can repeat
        // the same long identifier thousands of times.
        self.budget
            .heap(parts.len() * std::mem::size_of::<&str>(), l)?;
        let mut pieces = Vec::with_capacity(parts.len());
        for part in parts {
            self.budget.step(l)?;
            let value = match part {
                CtText::Literal(s) => s.as_str(),
                CtText::Name(n) => self.item(env, n, l)?.name,
                CtText::TypeName(t) => self.ty(env, t, l)?,
            };
            self.budget.heap(value.len(), l)?;
            pieces.push(value);
        }
        Err(Diagnostic::new("E-CT-ERROR", l, pieces.concat()))
    }

    // Continuations are explicit so combining nested source loops with 128
    // calls cannot exhaust the host stack. Iterate lazily, never unroll fields.
    fn run(&mut self, body: &'a [CtStmt]) -> Check {
        enum Task<'a> {
            Block(Env<'a>, &'a [CtStmt]),
            Each(Env<'a>, &'a str, &'a [Item<'a>], &'a [CtStmt], usize),
        }
        self.budget.begin();
        self.bindings.clear();
        if body.is_empty() {
            return Ok(());
        }
        let mut work = vec![Task::Block(Env::default(), body)];
        let mut charged = 0;
        while let Some(task) = work.pop() {
            let bytes = work.capacity() * std::mem::size_of::<Task>()
                + self.bindings.capacity() * std::mem::size_of::<(&str, Item)>();
            self.budget.heap(bytes - charged, body[0].line)?;
            charged = bytes;
            let (env, s, rest) = match task {
                Task::Block(env, [s, rest @ ..]) => (env, s, rest),
                Task::Each(env, name, [item, tail @ ..], body, l) => {
                    self.budget.step(l)?;
                    work.push(Task::Each(env, name, tail, body, l));
                    // Depth-first continuations keep the parent prefix live.
                    self.bindings.truncate(env.end);
                    self.bindings.push((name, *item));
                    work.push(Task::Block(
                        Env {
                            end: env.end + 1,
                            ..env
                        },
                        body,
                    ));
                    continue;
                }
                _ => continue,
            };
            let l = s.line;
            self.budget.step(l)?;
            if !rest.is_empty() {
                work.push(Task::Block(env, rest));
            }
            match &s.kind {
                CtKind::Call(n, arg) => {
                    let f = *self.functions.get(n.as_str()).ok_or_else(|| forbidden(l))?;
                    let parameter = match (&f.param, arg) {
                        (Some(p), Some(t)) => Some((p.as_str(), self.named(env, t, l)?)),
                        (None, None) => None,
                        _ => return Err(invalid(l, "incorrect comptime type argument count")),
                    };
                    let frames = env.frames + 1;
                    self.budget.depth(frames, l)?;
                    work.push(Task::Block(
                        Env {
                            parameter,
                            base: env.end,
                            end: env.end,
                            frames,
                        },
                        &f.body,
                    ));
                }
                CtKind::For(name, regions, t, body) => {
                    let schema = self
                        .schemas
                        .get(env.resolve(t))
                        .ok_or_else(|| invalid(l, "expected a record for reflection"))?;
                    let items = if *regions {
                        &schema.regions
                    } else {
                        &schema.fields
                    };
                    work.push(Task::Each(env, name, items, body, l));
                }
                CtKind::If(not, t, trait_name, body) => {
                    let ty = self.ty(env, t, l)?;
                    let has = match trait_name.as_str() {
                        "Serializable" => {
                            matches!(ty, "u64" | "f32" | "bool" | "String" | "SessionId")
                        }
                        "Copy" => matches!(ty, "u64" | "f32" | "bool"),
                        _ => return Err(invalid(l, "unknown reflected trait")),
                    };
                    if has != *not {
                        work.push(Task::Block(env, body));
                    }
                }
                CtKind::Error(parts) => self.message(env, parts, l)?,
                CtKind::Inspect(t) => {
                    self.ty(env, t, l)?;
                }
            }
        }
        Ok(())
    }
}

// Resolve call targets even in unused helpers and untaken branches. Never
// fall through to the runtime function namespace.
fn resolve(body: &[CtStmt], eval: &Eval, param: Option<&str>) -> Check {
    for s in body {
        let check = |t: &CtType| -> Check {
            if let CtType::Field(record, field) = t
                && Some(record.as_str()) != param
            {
                eval.schemas
                    .get(record.as_str())
                    .ok_or_else(|| invalid(s.line, "unknown record"))?
                    .visible(field, s.line)?;
            }
            Ok(())
        };
        match &s.kind {
            CtKind::Call(n, arg) => {
                let f = eval
                    .functions
                    .get(n.as_str())
                    .ok_or_else(|| forbidden(s.line))?;
                if f.param.is_some() != arg.is_some() {
                    return Err(invalid(s.line, "incorrect comptime type argument count"));
                }
            }
            CtKind::For(_, _, _, b) => resolve(b, eval, param)?,
            CtKind::If(_, t, _, b) => {
                check(t)?;
                resolve(b, eval, param)?;
            }
            CtKind::Inspect(t) => check(t)?,
            CtKind::Error(parts) => {
                for part in parts {
                    if let CtText::TypeName(t) = part {
                        check(t)?;
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn verify(program: &Program) -> Check {
    let ct = &program.ct;
    if ct.functions.is_empty()
        && ct.blocks.is_empty()
        && ct.sinks.is_empty()
        && ct.traits.is_empty()
    {
        return Ok(());
    }
    let metadata = schemas(program);
    let mut eval = Eval {
        schemas: &metadata,
        functions: ct.functions.iter().map(|f| (f.name.as_str(), f)).collect(),
        bindings: Vec::new(),
        budget: Budget::default(),
    };
    for f in &ct.functions {
        resolve(&f.body, &eval, f.param.as_deref())?;
    }
    for (name, l) in &ct.traits {
        if name.starts_with("__blz") {
            return Err(invalid(*l, "reserved trait name"));
        }
    }
    for sink in &ct.sinks {
        if !ct.traits.iter().any(|(n, _)| n == &sink.trait_name) {
            return Err(invalid(sink.line, "unknown inline trait"));
        }
        // No arbitrary generated syntax in this slice. Bound the complete
        // concrete lowering in bytes before accepting any expansion.
        eval.budget.expansion(sink.rust().len(), sink.line)?;
    }
    for block in ct
        .blocks
        .iter()
        .chain(ct.sinks.iter().flat_map(|s| &s.checks))
    {
        resolve(block, &eval, None)?;
        eval.run(block)?;
    }
    Ok(())
}
