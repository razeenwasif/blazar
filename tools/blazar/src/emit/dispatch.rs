//! Region-trait dispatch lowering (A03).
//!
//! Emits, for each `RegionTrait`, a private trait `__BlzTrait{i}`; for each
//! `RegionImpl`, a private bound adapter `__BlzBound{j}` holding only the
//! mapped effect borrows; the private generic helpers; and the entries that
//! build an adapter and either erase it (`&mut dyn`) or pass it statically.

use super::*;

/// Appends the dispatch items for `program.dispatch` to `out`.
pub(super) fn emit(out: &mut String, program: &Program, names: &Names) {
    let dispatch = &program.dispatch;

    for (i, region_trait) in dispatch.traits.iter().enumerate() {
        out.push_str(&format!(
            "trait __BlzTrait{i} {{ fn {}(&mut self); }}\n\n",
            region_trait.method
        ));
    }

    for (j, imp) in dispatch.impls.iter().enumerate() {
        let i = trait_index(program, &imp.trait_name);
        let method = &dispatch.traits[i].method;
        let record = &imp.method.params[0].ty;
        let params = lifetimes(imp.method.effects.len());

        out.push_str(&format!("struct __BlzBound{j}{params} {{\n"));
        for (k, effect) in imp.method.effects.iter().enumerate() {
            out.push_str(&format!(
                "    {}: &'r{k} {}{},\n",
                slot(&imp.method, &effect.region),
                mut_kw(effect.write),
                names
                    .region_ty(record, &effect.region)
                    .expect("checked region"),
            ));
        }
        out.push_str("}\n\n");

        out.push_str(&format!(
            "impl{params} __BlzTrait{i} for __BlzBound{j}{params} {{\n    fn {method}(&mut self) {{\n"
        ));
        for stmt in &imp.method.body {
            out.push_str("        ");
            out.push_str(&stmt_line(program, names, &imp.method, stmt));
            out.push('\n');
        }
        out.push_str("    }\n}\n\n");
    }

    for generic in &dispatch.generics {
        let i = trait_index(program, &generic.trait_name);
        let method = &dispatch.traits[i].method;
        let name = &generic.name;
        out.push_str(&format!(
            "fn {name}(__blz_input: &mut impl __BlzTrait{i}) {{\n    __BlzTrait{i}::{method}(__blz_input);\n}}\n\n"
        ));
    }

    for entry in &dispatch.entries {
        let trait_name = match &entry.call {
            DispatchCall::Erased { trait_name, .. } => trait_name,
            DispatchCall::Static(callee) => {
                &dispatch
                    .generics
                    .iter()
                    .find(|g| g.name == *callee)
                    .expect("checked generic")
                    .trait_name
            }
        };
        let i = trait_index(program, trait_name);
        let j = impl_index(program, trait_name, &entry.record);
        let imp = &dispatch.impls[j];
        let method = &dispatch.traits[i].method;

        let vis = if entry.public { "pub " } else { "" };
        let amp = if entry.mutable { "&mut " } else { "&" };
        let name = &entry.name;
        let record = &entry.record;
        let fields: Vec<String> = imp
            .method
            .effects
            .iter()
            .map(|effect| {
                format!(
                    "{}: &{}__blz_input.{}",
                    slot(&imp.method, &effect.region),
                    mut_kw(effect.write),
                    effect.region
                )
            })
            .collect();
        out.push_str(&format!(
            "{vis}fn {name}(__blz_input: {amp}{record}) {{\n    let mut __blz_bound = __BlzBound{j} {{ {} }};\n",
            fields.join(", ")
        ));
        match &entry.call {
            DispatchCall::Erased { .. } => out.push_str(&format!(
                "    let __blz_erased: &mut dyn __BlzTrait{i} = &mut __blz_bound;\n    __BlzTrait{i}::{method}(__blz_erased);\n}}\n\n"
            )),
            DispatchCall::Static(callee) => {
                out.push_str(&format!("    self::{callee}(&mut __blz_bound);\n}}\n\n"));
            }
        }
    }
}

/// Index of the `RegionTrait` named `name`.
fn trait_index(program: &Program, name: &str) -> usize {
    program
        .dispatch
        .traits
        .iter()
        .position(|t| t.name == name)
        .expect("checked trait")
}

/// Index of the `RegionImpl` for `trait_name` on `record`.
fn impl_index(program: &Program, trait_name: &str, record: &str) -> usize {
    program
        .dispatch
        .impls
        .iter()
        .position(|imp| imp.trait_name == trait_name && imp.method.params[0].ty == record)
        .expect("checked impl")
}

/// Independent lifetime parameters `<'r0, 'r1, ...>`, or nothing.
fn lifetimes(count: usize) -> String {
    if count == 0 {
        return String::new();
    }
    let list: Vec<String> = (0..count).map(|k| format!("'r{k}")).collect();
    format!("<{}>", list.join(", "))
}

fn mut_kw(write: bool) -> &'static str {
    if write { "mut " } else { "" }
}
