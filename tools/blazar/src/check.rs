//! A checked program has resolved signatures, leaf permissions and no repeated moves.
use super::*;
mod dispatch;
use std::collections::{BTreeMap, HashSet};

pub(super) struct Checked(Program);
impl Checked {
    pub(super) fn into_program(self) -> Program {
        self.0
    }
    pub(super) fn program(&self) -> &Program {
        &self.0
    }
    pub(super) fn optimize_mono(&mut self) -> crate::generics_opt::OptStats {
        crate::generics_opt::optimize(&mut self.0.generics.mono)
    }
}

type Result<T = ()> = std::result::Result<T, Diagnostic>;

fn invalid(line: usize, why: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-TYPE", line, why)
}

fn denied(line: usize, why: impl Into<String>) -> Diagnostic {
    Diagnostic::new("E-PERM-001", line, why)
}

pub(super) fn reserved(name: &str) -> bool {
    matches!(
        name,
        "SessionId"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "Option"
            | "String"
            | "BridgeSettings"
            | "CancellationToken"
            | "Theme"
            | "bool"
            | "f32"
            | "u64"
    )
}

fn declare<'a>(names: &mut HashSet<&'a str>, name: &'a str, line: usize) -> Result {
    if reserved(name) || !names.insert(name) {
        return Err(invalid(line, format!("duplicate or reserved name: {name}")));
    }
    Ok(())
}

pub(super) fn verify(program: Program) -> Result<Checked> {
    verify_all(program).map_err(|mut errs| errs.remove(0))
}

pub(super) fn verify_all(mut program: Program) -> std::result::Result<Checked, Vec<Diagnostic>> {
    verify_legacy(&mut program).map_err(|d| vec![d])?;
    generics_check::verify_all(&mut program)?;
    async_gen_check::verify(&mut program).map_err(|d| vec![d])?;
    Ok(Checked(program))
}

fn verify_legacy(program: &mut Program) -> Result {
    let mut names = HashSet::new();
    soa_check::verify(program)?;
    let columns: Vec<_> = program
        .rows
        .iter()
        .map(|r| format!("{}Columns", r.name))
        .collect();
    if !columns.is_empty() {
        names.extend([
            "AllocError",
            "Result",
            "Vec",
            "usize",
            "SoA",
            "Default",
            "std",
        ]);
    }
    if program.asynchronous.present() {
        names.extend(ASYNC_NAMES.iter().copied());
        names.extend(LINEAR_NAMES.iter().copied());
        if needs_cells(&program.domains) {
            names.insert("WindowNode");
        }
        if !program.arenas.is_empty() {
            names.extend(ARENA_NAMES.iter().copied());
        }
        for f in &program.asynchronous.functions {
            declare(&mut names, &f.name, f.line)?;
        }
    }
    if !program.arenas.is_empty() {
        names.extend(ARENA_NAMES.iter().copied());
        for f in &program.arenas {
            declare(&mut names, &f.name, f.line)?;
        }
        arena_check::verify(&program.arenas)?;
    }
    if !program.linear_types.is_empty() || !program.linear_fns.is_empty() {
        names.extend(LINEAR_NAMES.iter().copied());
        if needs_cells(&program.domains) {
            names.insert("WindowNode");
        }
        for t in &program.linear_types {
            declare(&mut names, &t.name, t.line)?;
        }
        for f in &program.linear_fns {
            declare(&mut names, &f.name, f.line)?;
        }
        linear_check::verify(&program.linear_types, &program.linear_fns)?;
    }
    async_check::verify(&program.asynchronous, &program.linear_types)?;
    if !program.domains.is_empty() {
        if needs_cells(&program.domains) {
            names.insert("WindowNode");
        }
        for f in &program.domains {
            declare(&mut names, &f.name, f.line)?;
        }
        domain_check::verify(&program.domains)?;
    }
    if !program.impl_traits.is_empty() {
        for t in &program.impl_traits.traits {
            declare(&mut names, &t.name, t.line)?;
        }
        for f in &program.impl_traits.functions {
            declare(&mut names, &f.name, f.line)?;
        }
    }
    if !program.generics.is_empty() {
        for t in &program.generics.traits {
            declare(&mut names, &t.name, t.line)?;
        }
        for s in &program.generics.structs {
            declare(&mut names, &s.name, s.line)?;
        }
        for f in &program.generics.functions {
            declare(&mut names, &f.name, f.line)?;
        }
    }
    if !program.async_gen.is_empty() {
        for e in &program.async_gen.externs {
            declare(&mut names, &e.name, e.line)?;
        }
        for s in &program.async_gen.linear_structs {
            declare(&mut names, &s.name, s.line)?;
        }
        for f in &program.async_gen.functions {
            declare(&mut names, &f.name, f.line)?;
        }
    }
    if !program.ct.traits.is_empty() {
        names.extend(["str", "__InlineSink"]);
    }
    for (record, col) in program.rows.iter().zip(&columns) {
        declare(&mut names, &record.name, record.line)?;
        declare(&mut names, col, record.line)?;
    }
    for function in &program.soa_functions {
        declare(&mut names, &function.name, function.line)?;
    }
    for (n, line) in &program.ct.traits {
        declare(&mut names, n, *line)?;
    }
    for f in &program.ct.functions {
        declare(&mut names, &f.name, f.line)?;
    }
    for f in &program.ct.sinks {
        declare(&mut names, &f.name, f.line)?;
    }
    for record in &program.structs {
        declare(&mut names, &record.name, record.line)?;
        let mut regions = HashSet::new();
        for region in &record.regions {
            declare(&mut regions, &region.name, region.line)?;
            let mut fields = HashSet::new();
            for (name, ty) in &region.fields {
                declare(&mut fields, name, region.line)?;
                if !matches!(
                    ty.as_str(),
                    "BridgeSettings"
                        | "SessionId"
                        | "CancellationToken"
                        | "Option<CancellationToken>"
                        | "Theme"
                        | "bool"
                        | "f32"
                        | "u64"
                ) {
                    return Err(invalid(
                        region.line,
                        format!("unsupported field type: {ty}"),
                    ));
                }
            }
        }
    }
    for pipeline in &program.lines {
        declare(&mut names, &pipeline.name, pipeline.line)?;
        if let Some(limit) = pipeline.limit {
            if !(1..=1_048_576).contains(&limit) {
                return Err(invalid(
                    pipeline.line,
                    "line limit must be 1..=1048576 bytes",
                ));
            }
            if pipeline.name == "std" {
                return Err(invalid(pipeline.line, "reserved module name"));
            }
        }
    }
    // Validate every signature before inspecting forward calls.
    for f in &program.functions {
        declare(&mut names, &f.name, f.line)?;
        let Some((receiver, values)) = f.params.split_first() else {
            return Err(invalid(f.line, "expected a receiver"));
        };
        let record = program
            .structs
            .iter()
            .find(|r| r.name == receiver.ty)
            .ok_or_else(|| invalid(receiver.line, "unknown receiver type"))?;
        if receiver.mode == Mode::Value || (receiver.mode != Mode::View && !f.effects.is_empty()) {
            return Err(invalid(receiver.line, "expected &T, &mut T, or view T"));
        }
        if receiver.mode != Mode::View && f.public {
            return Err(invalid(f.line, "public wrappers require an explicit view"));
        }
        for value in values {
            if value.mode != Mode::Value
                || !matches!(value.ty.as_str(), "u64" | "CancellationToken")
            {
                return Err(invalid(
                    value.line,
                    "expected a u64 or CancellationToken value",
                ));
            }
        }
        let mut used = HashSet::new();
        for e in &f.effects {
            if e.root != receiver.name {
                return Err(invalid(e.line, "unknown effect receiver"));
            }
            if !record.regions.iter().any(|r| r.name == e.region) {
                // Only leaves can be projected. Diagnose a conflicting subtree
                // loan before reporting an unsupported parent projection.
                let prefix = format!("{}.", e.region);
                if let Some(child) = f.effects.iter().find(|other| {
                    other.root == e.root
                        && (other.write || e.write)
                        && other.region.starts_with(&prefix)
                        && record.regions.iter().any(|r| r.name == other.region)
                }) {
                    return Err(denied(
                        e.line.max(child.line),
                        format!(
                            "overlapping region effects: {} and {}",
                            e.region, child.region
                        ),
                    ));
                }
                return Err(invalid(e.line, "expected a leaf region in effect"));
            }
            if !used.insert(&e.region) {
                return Err(denied(e.line, format!("repeated region: {}", e.region)));
            }
        }
    }
    // Nothing reachable through a shared read may have interior mutation,
    // identity, a user-defined clone or a linear destruction obligation.
    let wrappers: Vec<_> = program
        .snapshots
        .iter()
        .map(|(r, _)| format!("{}Snapshot", r.name))
        .collect();
    for ((r, _), wrapper) in program.snapshots.iter().zip(&wrappers) {
        declare(&mut names, &r.name, r.line)?;
        declare(&mut names, wrapper, r.line)?;
        if r.fields.is_empty()
            || matches!(
                r.name.as_str(),
                "u32" | "std" | "str" | "Into" | "Clone" | "Default"
            )
        {
            return Err(invalid(
                r.line,
                "expected a nonempty snapshot with a distinct name",
            ));
        }
        let mut fields = HashSet::new();
        for (field, ty) in &r.fields {
            if !fields.insert(field) || !matches!(ty.as_str(), "String" | "bool" | "u32" | "u64") {
                return Err(invalid(
                    r.line,
                    "snapshot needs distinct String, bool, u32 or u64 fields",
                ));
            }
        }
    }
    dispatch::names(&program.dispatch, &mut names)?;
    // Resolve all places, moves and call shapes before any invalid helper
    // can contribute permissions to an otherwise well-typed caller.
    for f in &program.functions {
        body(program, f, |_, _, _| Ok(()))?;
    }
    infer(program)?;
    for f in &program.functions {
        body(program, f, |region, write, line| {
            require(f, region, write, line)
        })?;
    }
    dispatch::verify(program)?;
    comptime::verify(program)?;
    impl_trait_check::verify(program)?;
    Ok(())
}

fn require(f: &Function, region: &str, write: bool, line: usize) -> Result {
    let allowed = match f.params[0].mode {
        Mode::Shared => !write,
        Mode::Exclusive => true,
        Mode::View => f
            .effects
            .iter()
            .any(|e| e.region == region && (!write || e.write)),
        Mode::Value => false,
    };
    if !allowed {
        let access = if write { "write" } else { "read" };
        return Err(denied(
            line,
            format!("{} cannot {access} region {region}", f.name),
        ));
    }
    Ok(())
}

fn body(program: &Program, f: &Function, access: impl Fn(&str, bool, usize) -> Result) -> Result {
    let receiver = &f.params[0];
    let record = program
        .structs
        .iter()
        .find(|r| r.name == receiver.ty)
        .unwrap();
    let mut locals = HashSet::new();
    for p in &f.params {
        declare(&mut locals, &p.name, p.line)?;
    }
    let mut moved = HashSet::new();
    let mut value = |arg: &str, ty: &str, line: usize| -> Result {
        if !f.params[1..].iter().any(|p| p.name == arg && p.ty == ty) {
            return Err(invalid(line, format!("expected {ty} parameter, got {arg}")));
        }
        if ty != "u64" && !moved.insert(arg.to_owned()) {
            return Err(invalid(line, format!("already moved: {arg}")));
        }
        Ok(())
    };
    let place = |path: &[String], write: bool, line: usize| -> Result<&str> {
        if path.first() != Some(&receiver.name) {
            return Err(invalid(line, "unknown receiver"));
        }
        let (region, rest) = leaf(record, path, line)?;
        let (field, rest) = rest
            .split_first()
            .ok_or_else(|| invalid(line, "missing field"))?;
        let (_, ty) = region
            .fields
            .iter()
            .find(|(name, _)| name == field)
            .ok_or_else(|| invalid(line, "unknown field"))?;
        access(&region.name, write, line)?;
        match rest {
            [] => Ok(ty.as_str()),
            [member] if ty == "BridgeSettings" && member == "default_model" => Ok("String"),
            _ => Err(invalid(line, "unknown member")),
        }
    };
    for stmt in &f.body {
        match stmt {
            Stmt::Borrow { local, path, line } => {
                // Locals cannot be used by any statement in this subset: the loan ends here.
                if local != "_" {
                    declare(&mut locals, local, *line)?;
                }
                place(path, false, *line)?;
            }
            Stmt::SetBool { path, line, .. } => {
                if place(path, true, *line)? != "bool" {
                    return Err(invalid(*line, "assignment requires bool"));
                }
            }
            Stmt::Increment { path, line, .. } => {
                if place(path, true, *line)? != "u64" {
                    return Err(invalid(*line, "increment requires u64"));
                }
            }
            Stmt::SetSome {
                path,
                value: arg,
                line,
            } => {
                if place(path, true, *line)? != "Option<CancellationToken>" {
                    return Err(invalid(*line, "expected Option<CancellationToken>"));
                }
                value(arg, "CancellationToken", *line)?;
            }
            Stmt::Call { name, args, line } => {
                let callee = program
                    .functions
                    .iter()
                    .find(|g| &g.name == name)
                    .ok_or_else(|| invalid(*line, "unknown function"))?;
                let target = &callee.params[0];
                if locals.contains(name.as_str())
                    || args.len() != callee.params.len()
                    || args[0] != receiver.name
                    || receiver.ty != target.ty
                {
                    return Err(invalid(
                        *line,
                        "shadowed function, wrong arity or invalid receiver",
                    ));
                }
                if target.mode != Mode::View {
                    return Err(invalid(*line, "only calls to views are supported"));
                }
                for e in &callee.effects {
                    access(&e.region, e.write, *line)?;
                }
                for (arg, p) in args[1..].iter().zip(&callee.params[1..]) {
                    value(arg, &p.ty, *line)?;
                }
            }
        }
    }
    let mismatch = || {
        Diagnostic::new(
            "E-PERM-003",
            f.result.as_ref().map_or(f.line, |r| r.line),
            "expected a shared field from the declared input leaf",
        )
    };
    match (&f.result, &f.tail) {
        (None, None) => (),
        (Some(r), Some(path))
            if receiver.mode == Mode::View
                && r.root == receiver.name
                && path.first() == Some(&r.root)
                && leaf(record, path, r.line).is_ok_and(|(l, _)| l.name == r.region) =>
        {
            if place(path, false, r.line)? != r.ty {
                return Err(mismatch());
            }
        }
        _ => return Err(mismatch()),
    }
    Ok(())
}

fn leaf<'a, 'b>(
    record: &'a Record,
    path: &'b [String],
    line: usize,
) -> Result<(&'a Region, &'b [String])> {
    for region in &record.regions {
        let mut parts = path.iter().skip(1);
        if region
            .name
            .split('.')
            .all(|s| parts.next().is_some_and(|p| p == s))
        {
            return Ok((region, &path[path.len() - parts.len()..]));
        }
    }
    Err(invalid(line, "unknown region"))
}

// Infer bottom-up. Search through declared contracts too, since an explicit
// function can participate in a cycle with an undeclared helper.
fn infer(program: &mut Program) -> Result {
    let ids: BTreeMap<_, _> = program
        .functions
        .iter()
        .enumerate()
        .map(|(i, f)| (f.name.as_str(), i))
        .collect();
    let mut edges = vec![Vec::new(); ids.len()];
    for (i, f) in program.functions.iter().enumerate() {
        for stmt in &f.body {
            if let Stmt::Call { name, line, .. } = stmt {
                edges[i].push(
                    *ids.get(name.as_str())
                        .ok_or_else(|| invalid(*line, "unknown function"))?,
                );
            }
        }
    }
    let mut done = HashSet::new();
    for (start, f) in program.functions.iter().enumerate() {
        if !f.effects.is_empty() {
            continue;
        }
        let mut seen = HashSet::new();
        let mut pending = edges[start].clone();
        while let Some(i) = pending.pop() {
            if i == start {
                return Err(denied(
                    f.line,
                    "recursive functions require explicit effects",
                ));
            }
            if seen.insert(i) {
                pending.extend(&edges[i]);
            }
        }
    }
    for start in 0..edges.len() {
        let mut work = vec![(start, false)];
        while let Some((i, exit)) = work.pop() {
            if exit {
                summarize(program, i)?;
                continue;
            }
            if !done.insert(i) {
                continue;
            }
            let f = &program.functions[i];
            if f.public || f.params[0].mode != Mode::View || !f.effects.is_empty() {
                continue;
            }
            work.push((i, true));
            work.extend(edges[i].iter().map(|&j| (j, false)));
        }
    }
    Ok(())
}

fn summarize(program: &mut Program, i: usize) -> Result {
    let f = &program.functions[i];
    let receiver = &f.params[0];
    let record = program
        .structs
        .iter()
        .find(|r| r.name == receiver.ty)
        .unwrap();
    let mut uses = BTreeMap::new();
    let mut add = |region: &str, write: bool, line: usize| {
        uses.entry(region.to_owned())
            .or_insert_with(|| Effect {
                root: receiver.name.clone(),
                region: region.to_owned(),
                write: false,
                line,
            })
            .write |= write;
    };
    for stmt in &f.body {
        match stmt {
            Stmt::Call { name, line, .. } => {
                let g = program.functions.iter().find(|g| g.name == *name).unwrap();
                for e in &g.effects {
                    add(&e.region, e.write, *line);
                }
            }
            Stmt::Borrow { path, line, .. } => {
                add(&leaf(record, path, *line)?.0.name, false, *line)
            }
            Stmt::SetBool { path, line, .. }
            | Stmt::Increment { path, line, .. }
            | Stmt::SetSome { path, line, .. } => {
                add(&leaf(record, path, *line)?.0.name, true, *line)
            }
        }
    }
    if let Some(path) = &f.tail {
        add(
            &leaf(record, path, f.line)
                .map_err(|_| Diagnostic::new("E-PERM-003", f.line, "unknown return region"))?
                .0
                .name,
            false,
            f.line,
        );
    }
    program.functions[i].effects = uses.into_values().collect();
    Ok(())
}
