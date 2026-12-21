//! Trait contracts describe the projection, not just the operations performed
//! by a particular implementation. Erasure and static calls get the same loans.
use super::*;

fn contract(line: usize, message: &str) -> Diagnostic {
    Diagnostic::new("E-TRAIT-001", line, message)
}

pub(super) fn names<'a>(d: &'a Dispatch, names: &mut HashSet<&'a str>) -> Result {
    for t in &d.traits {
        declare(names, &t.name, t.line)?;
    }
    for g in &d.generics {
        declare(names, &g.name, g.line)?;
    }
    for e in &d.entries {
        declare(names, &e.name, e.line)?;
    }
    if !d.traits.is_empty() && names.iter().any(|n| n.starts_with("__Blz")) {
        return Err(invalid(d.traits[0].line, "reserved dispatch name"));
    }
    Ok(())
}

fn declaration(t: &RegionTrait) -> Result {
    let regions: HashSet<_> = t.regions.iter().collect();
    if regions.len() != t.regions.len() || t.effects.is_empty() {
        return Err(contract(
            t.line,
            "expected distinct abstract regions and a nonempty contract",
        ));
    }
    let mut used = HashSet::new();
    for e in &t.effects {
        if e.root != "self" || !regions.contains(&e.region) || !used.insert(&e.region) {
            return Err(contract(e.line, "invalid or duplicate abstract effect"));
        }
    }
    Ok(())
}

fn overlaps(a: &str, b: &str) -> bool {
    fn within(a: &str, b: &str) -> bool {
        a.strip_prefix(b)
            .is_some_and(|s| s.is_empty() || s.starts_with('.'))
    }
    within(a, b) || within(b, a)
}

fn includes(effects: &[Effect], region: &str, write: bool) -> bool {
    effects
        .iter()
        .any(|e| e.region == region && (!write || e.write))
}

fn project(program: &Program, t: &RegionTrait, i: &RegionImpl) -> Result<Vec<Effect>> {
    let f = &i.method;
    let fail = |msg| contract(f.line, msg);
    if f.name != t.method {
        return Err(fail("method does not match trait"));
    }
    let mut map = BTreeMap::new();
    for (index, (abstract_name, path)) in i.mappings.iter().enumerate() {
        if !t.regions.contains(abstract_name) || map.insert(abstract_name, path).is_some() {
            return Err(fail("unexpected or duplicate region mapping"));
        }
        if i.mappings[..index]
            .iter()
            .any(|(_, other)| overlaps(path, other))
        {
            return Err(fail("concrete regions overlap"));
        }
    }
    if map.len() != t.regions.len() {
        return Err(fail("incomplete region mapping"));
    }
    let ceiling: Vec<_> = t
        .effects
        .iter()
        .map(|e| Effect {
            root: "self".into(),
            region: map[&e.region].clone(),
            write: e.write,
            line: e.line,
        })
        .collect();
    // The declared ceiling can be checked even for an external record whose
    // layout has not been supplied (R02). Never accept without its definition.
    let mut seen = HashSet::new();
    for e in &f.effects {
        if e.root != "self" || !seen.insert(&e.region) || !includes(&ceiling, &e.region, e.write) {
            return Err(contract(
                e.line,
                "implementation exceeds or repeats the trait's effects",
            ));
        }
    }
    let record = program
        .structs
        .iter()
        .find(|r| r.name == f.params[0].ty)
        .ok_or_else(|| invalid(f.line, "unknown implementing record"))?;
    if map
        .values()
        .any(|path| !record.regions.iter().any(|r| r.name == **path))
    {
        return Err(fail("mapping must name a concrete leaf region"));
    }
    let allowed = if f.effects.is_empty() {
        &ceiling
    } else {
        &f.effects
    };
    body(program, f, |region, write, line| {
        if includes(allowed, region, write) {
            Ok(())
        } else {
            Err(contract(line, "method body exceeds authorized effects"))
        }
    })?;
    Ok(ceiling)
}

pub(super) fn verify(program: &mut Program) -> Result {
    let d = &program.dispatch;
    for t in &d.traits {
        declaration(t)?;
    }
    let lookup = |name: &str, line| {
        d.traits
            .iter()
            .find(|t| t.name == name)
            .ok_or_else(|| invalid(line, "unknown region trait"))
    };
    let mut pairs = HashSet::new();
    let mut projections = Vec::new();
    for i in &d.impls {
        if !pairs.insert((&i.trait_name, &i.method.params[0].ty)) {
            return Err(contract(i.method.line, "duplicate trait implementation"));
        }
        let t = lookup(&i.trait_name, i.method.line)?;
        projections.push(project(program, t, i)?);
    }
    for g in &d.generics {
        if lookup(&g.trait_name, g.line)?.method != g.method {
            return Err(invalid(g.line, "unknown generic trait method"));
        }
    }
    for e in &d.entries {
        let (name, method) = match &e.call {
            DispatchCall::Erased { trait_name, method } => (trait_name, method),
            DispatchCall::Static(n) => {
                let g = d
                    .generics
                    .iter()
                    .find(|g| g.name == *n)
                    .ok_or_else(|| invalid(e.line, "unknown generic helper"))?;
                (&g.trait_name, &g.method)
            }
        };
        let t = lookup(name, e.line)?;
        if t.method != *method || !pairs.contains(&(name, &e.record)) {
            return Err(invalid(
                e.line,
                "missing matching trait implementation or method",
            ));
        }
        if !e.mutable && t.effects.iter().any(|x| x.write) {
            return Err(denied(
                e.line,
                "shared receiver cannot supply mutable trait projections",
            ));
        }
    }
    for (i, effects) in program.dispatch.impls.iter_mut().zip(projections) {
        i.method.effects = effects;
    }
    Ok(())
}
