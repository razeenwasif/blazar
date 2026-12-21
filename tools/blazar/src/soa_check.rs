//! A row is a closed scalar product. A pair resolves to distinct fields in
//! the same product; no row references or general pointer expressions exist.
use super::*;
use std::collections::{HashMap, HashSet};

fn layout(line: usize, reason: &str) -> Diagnostic {
    Diagnostic::new("E-LAYOUT-002", line, reason)
}
fn selection(line: usize, reason: &str) -> Diagnostic {
    Diagnostic::new("E-LAYOUT-001", line, reason)
}

pub(super) fn verify(program: &Program) -> Result<(), Diagnostic> {
    if let Some(r) = program.rows.first()
        && !program.arenas.is_empty()
    {
        return Err(layout(
            r.line,
            "arena and column allocation errors require separate modules",
        ));
    }
    let mut records = HashMap::new();
    for r in &program.rows {
        // One generated method for each ordered pair. Bound code growth and
        // reject ambiguous Rust names (a_b,c vs a,b_c) before emission.
        if !(1..=32).contains(&r.fields.len()) || r.name == "StreamGuard" {
            return Err(layout(r.line, "expected a plain product with 1–32 fields"));
        }
        let mut fields = HashMap::new();
        for (field, ty) in &r.fields {
            if !matches!(ty.as_str(), "bool" | "u64" | "f32")
                || fields.insert(field.as_str(), ty.as_str()).is_some()
            {
                return Err(layout(
                    r.line,
                    "fields must be unique movable scalars (bool, u64, f32)",
                ));
            }
        }
        let mut methods = HashSet::new();
        for (a, _) in &r.fields {
            for (b, _) in &r.fields {
                if a != b && !methods.insert(format!("{a}_{b}")) {
                    return Err(layout(r.line, "ambiguous generated column pair method"));
                }
            }
        }
        if records.insert(r.name.as_str(), fields).is_some() {
            return Err(layout(r.line, "duplicate row declaration"));
        }
    }
    for f in &program.soa_functions {
        let fields = records.get(f.row.as_str()).ok_or_else(|| {
            layout(
                f.line,
                "SoA requires a declared nonempty plain scalar record",
            )
        })?;
        let SoaBody::Compact {
            values,
            first,
            second,
        } = &f.body
        else {
            continue;
        };
        if first == second
            || !fields.contains_key(first.as_str())
            || !fields.contains_key(second.as_str())
        {
            return Err(selection(
                f.line,
                "select two distinct fields of the same row",
            ));
        }
        let invalid = || {
            Diagnostic::new(
                "E-TYPE",
                f.line,
                "compaction needs two f32 columns and a complete, typed row literal",
            )
        };
        if fields[first.as_str()] != "f32"
            || fields[second.as_str()] != "f32"
            || values.len() != fields.len()
        {
            return Err(invalid());
        }
        let mut seen = HashSet::new();
        for (name, value) in values {
            let valid = match fields.get(name.as_str()).copied() {
                Some("bool") => matches!(value.as_str(), "true" | "false"),
                Some("u64") => value.parse::<u64>().is_ok(),
                Some("f32") => {
                    value.contains('.') && value.parse::<f32>().is_ok_and(f32::is_finite)
                }
                _ => false,
            };
            if !valid || !seen.insert(name) {
                return Err(invalid());
            }
        }
    }
    Ok(())
}
