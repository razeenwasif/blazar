//! Phase 3b static bound checker, type-argument inference, coherence checker,
//! and explicit Blazar monomorphizer.
//!
//! Diagnostics:
//! - `E-GEN-001`: duplicate/unknown/unconstrained type parameter or reserved `__` name
//! - `E-GEN-002`: wrong type-argument arity or uninferable type parameter
//! - `E-BOUND-001`: unsatisfied trait bound or method not provided by declared bounds
//! - `E-COH-001`: duplicate or overlapping `impl Trait for Type`
//! - `E-MONO-001`: monomorphization depth limit or recursive struct layout cycle
//! - `E-TRAIT-003`: unknown trait or impl method signature mismatch
//! - `E-CAPTURE-001`: mutation through immutable binding or `&self` method
//! - `E-CAP-001`: operation requires a capability not permitted by the package's `caps = [...]` ceiling
//! - `E-TYPE`: type mismatch, invalid `Self`, `&str` in struct field, unknown variable/field/fn

use std::collections::{HashMap, HashSet};

use super::*;
use crate::generics::*;
use crate::impl_trait::{AssignOp, BinOp, SelfMode};
use crate::stdlib::{Capability, format_caps};

type GResult<T = ()> = std::result::Result<T, Diagnostic>;

const MAX_MONO_DEPTH: usize = 32;

pub(super) fn verify_all(program: &mut Program) -> std::result::Result<(), Vec<Diagnostic>> {
    if program.generics.is_empty() {
        return Ok(());
    }
    let mut errors: Vec<Diagnostic> = Vec::new();
    verify_inner(program, &mut errors);
    if errors.is_empty() {
        Ok(())
    } else {
        Err(crate::diag::dedup_and_cap(errors))
    }
}

fn verify_inner(program: &mut Program, decl_errors: &mut Vec<Diagnostic>) {
    let mut traits: HashMap<String, &GTraitDef> = HashMap::new();
    let mut refinements: HashMap<String, &GRefinementDef> = HashMap::new();
    let mut structs: HashMap<String, &GStructDef> = HashMap::new();
    let mut enums: HashMap<String, &GEnumDef> = HashMap::new();
    let mut fns: HashMap<String, &GFnDef> = HashMap::new();

    // 1. Validate traits
    for tr in &program.generics.traits {
        let item_res: GResult = (|| {
            if tr.name.contains("__") || is_reserved_builtin_name(&tr.name) {
                return Err(Diagnostic::new(
                    "E-GEN-001",
                    tr.line,
                    format!(
                        "trait name `{}` is reserved or contains `__` separator",
                        tr.name
                    ),
                ));
            }
            if tr.methods.is_empty() {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    tr.line,
                    format!("trait `{}` must declare at least one method", tr.name),
                ));
            }
            let mut seen = HashSet::new();
            for m in &tr.methods {
                if !seen.insert(m.name.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        m.line,
                        format!("duplicate method `{}` in trait `{}`", m.name, tr.name),
                    ));
                }
            }
            traits.insert(tr.name.clone(), tr);
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // 2. Validate structs
    for st in &program.generics.structs {
        let item_res: GResult = (|| {
            if st.name.contains("__") || is_reserved_builtin_name(&st.name) {
                return Err(Diagnostic::new(
                    "E-GEN-001",
                    st.line,
                    format!(
                        "struct name `{}` is reserved or contains `__` separator",
                        st.name
                    ),
                ));
            }
            let _ = validate_type_params(&st.type_params, &traits)?;
            let mut fseen = HashSet::new();
            for (fname, _, fline) in &st.fields {
                if !fseen.insert(fname.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        *fline,
                        format!("duplicate field `{fname}` in struct `{}`", st.name),
                    ));
                }
            }
            structs.insert(st.name.clone(), st);
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // 2b. Validate enums
    for en in &program.generics.enums {
        let item_res: GResult = (|| {
            if en.name.contains("__") || is_reserved_builtin_name(&en.name) {
                return Err(Diagnostic::new(
                    "E-GEN-001",
                    en.line,
                    format!(
                        "enum name `{}` is reserved or contains `__` separator",
                        en.name
                    ),
                ));
            }
            if structs.contains_key(&en.name) || enums.contains_key(&en.name) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    en.line,
                    format!("duplicate type definition `{}`", en.name),
                ));
            }
            if en.variants.is_empty() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    en.line,
                    format!("enum `{}` must declare at least one variant", en.name),
                ));
            }
            let _ = validate_type_params(&en.type_params, &traits)?;
            let mut vseen = HashSet::new();
            for v in &en.variants {
                if !vseen.insert(v.name.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        v.line,
                        format!("duplicate variant `{}` in enum `{}`", v.name, en.name),
                    ));
                }
                if let GVariantKind::Struct(fields) = &v.kind {
                    let mut fseen = HashSet::new();
                    for (fname, _, fline) in fields {
                        if !fseen.insert(fname.as_str()) {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                *fline,
                                format!(
                                    "duplicate field `{fname}` in variant `{}::{}`",
                                    en.name, v.name
                                ),
                            ));
                        }
                    }
                }
            }
            enums.insert(en.name.clone(), en);
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // 2c. Validate refinement type declarations
    for rf in &program.generics.refinements {
        let item_res: GResult = (|| {
            if rf.name.contains("__") || is_reserved_builtin_name(&rf.name) {
                return Err(Diagnostic::new(
                    "E-GEN-001",
                    rf.line,
                    format!(
                        "refinement type name `{}` is reserved or contains `__` separator",
                        rf.name
                    ),
                ));
            }
            if structs.contains_key(&rf.name)
                || enums.contains_key(&rf.name)
                || refinements.contains_key(&rf.name)
            {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    rf.line,
                    format!("duplicate type definition `{}`", rf.name),
                ));
            }
            if !is_supported_refinement_base(&rf.base) {
                return Err(Diagnostic::new(
                    "E-REFINE-002",
                    rf.line,
                    format!(
                        "unsupported base type `{:?}` for refinement `{}`; supported bases are `u64`, `i32`, `i64`, `bool`, `String`, `Bytes`, and concrete `Vec<T>`",
                        rf.base, rf.name
                    ),
                ));
            }
            refinements.insert(rf.name.clone(), rf);
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // Validate refinement base types (e.g., Vec<Elem> inner types)
    for rf in &program.generics.refinements {
        let empty = HashSet::new();
        if let Err(d) =
            validate_gtype(&rf.base, rf.line, &structs, &enums, &refinements, &empty, false)
        {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // Validate field types (reject `Self` and borrowed `&str` in struct & enum fields)
    for st in &program.generics.structs {
        let item_res: GResult = (|| {
            let tp_set: HashSet<&str> = st.type_params.iter().map(|p| p.name.as_str()).collect();
            for (_, fty, fline) in &st.fields {
                validate_gtype(fty, *fline, &structs, &enums, &refinements, &tp_set, false)?;
                if fty.contains_str() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        *fline,
                        format!(
                            "struct `{}` cannot store borrowed `&str` without a lifetime parameter",
                            st.name
                        ),
                    ));
                }
            }
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }
    for en in &program.generics.enums {
        let item_res: GResult = (|| {
            let tp_set: HashSet<&str> = en.type_params.iter().map(|p| p.name.as_str()).collect();
            for v in &en.variants {
                match &v.kind {
                    GVariantKind::Unit => {}
                    GVariantKind::Tuple(tys) => {
                        for fty in tys {
                            validate_gtype(fty, v.line, &structs, &enums, &refinements, &tp_set, false)?;
                            if fty.contains_str() {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    v.line,
                                    format!(
                                        "enum `{}` cannot store borrowed `&str` without a lifetime parameter",
                                        en.name
                                    ),
                                ));
                            }
                        }
                    }
                    GVariantKind::Struct(fields) => {
                        for (_, fty, fline) in fields {
                            validate_gtype(fty, *fline, &structs, &enums, &refinements, &tp_set, false)?;
                            if fty.contains_str() {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    *fline,
                                    format!(
                                        "enum `{}` cannot store borrowed `&str` without a lifetime parameter",
                                        en.name
                                    ),
                                ));
                            }
                        }
                    }
                }
            }
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // Validate trait method types (`Self` allowed)
    for tr in &program.generics.traits {
        let item_res: GResult = (|| {
            let empty = HashSet::new();
            for m in &tr.methods {
                for (_, pty) in &m.params {
                    validate_gtype(pty, m.line, &structs, &enums, &refinements, &empty, true)?;
                }
                validate_gtype(&m.ret, m.line, &structs, &enums, &refinements, &empty, true)?;
            }
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // 3. Validate impl blocks & structural coherence
    let mut prev_impls: Vec<&GImplDef> = Vec::new();
    for imp in &program.generics.impls {
        let item_res: GResult = (|| {
            let Some(tr) = traits.get(&imp.trait_name).copied() else {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    imp.line,
                    format!("unknown trait `{}`", imp.trait_name),
                ));
            };
            let tp_set = validate_type_params(&imp.type_params, &traits)?;
            validate_where_preds(&imp.where_preds, &tp_set, &traits)?;
            validate_gtype(
                &imp.target,
                imp.line,
                &structs,
                &enums,
                &refinements,
                &tp_set,
                false,
            )?;

            // Reject unconstrained type parameters on `impl<T> Trait for Target`
            let mut used_in_target = HashSet::new();
            imp.target.collect_type_params(&tp_set, &mut used_in_target);
            for tp in &imp.type_params {
                if !used_in_target.contains(tp.name.as_str()) {
                    return Err(Diagnostic::new(
                        "E-GEN-001",
                        tp.line,
                        format!(
                            "unconstrained type parameter `{}` in `impl {}`",
                            tp.name, imp.trait_name
                        ),
                    ));
                }
            }

            // Structural coherence check: reject duplicate or overlapping impls
            for prev in &prev_impls {
                if prev.trait_name == imp.trait_name && impl_targets_overlap(prev, imp) {
                    return Err(Diagnostic::new(
                        "E-COH-001",
                        imp.line,
                        format!(
                            "conflicting implementation of trait `{}` (previous impl at line {})",
                            imp.trait_name, prev.line
                        ),
                    ));
                }
            }
            prev_impls.push(imp);

            if imp.methods.len() != tr.methods.len() {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    imp.line,
                    format!(
                        "`impl {}` must implement all {} method(s), found {}",
                        imp.trait_name,
                        tr.methods.len(),
                        imp.methods.len()
                    ),
                ));
            }
            let mut mseen = HashSet::new();
            for m in &imp.methods {
                if !mseen.insert(m.name.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        m.line,
                        format!("duplicate method `{}` in `impl {}`", m.name, imp.trait_name),
                    ));
                }
                let Some(sig) = tr.methods.iter().find(|s| s.name == m.name) else {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        m.line,
                        format!(
                            "method `{}` is not part of trait `{}`",
                            m.name, imp.trait_name
                        ),
                    ));
                };
                let empty_map = HashMap::new();
                let expected_ret = sig.ret.substitute(&empty_map, Some(&imp.target));
                let actual_ret = m.ret.substitute(&empty_map, Some(&imp.target));
                let params_ok = m.params.len() == sig.params.len()
                    && m.params.iter().zip(&sig.params).all(|((_, a), (_, b))| {
                        a.substitute(&empty_map, Some(&imp.target))
                            == b.substitute(&empty_map, Some(&imp.target))
                    });
                if m.self_mode != sig.self_mode || !params_ok || actual_ret != expected_ret {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        m.line,
                        format!(
                            "method `{}` signature does not match trait `{}`",
                            m.name, imp.trait_name
                        ),
                    ));
                }
            }
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    // 4. Validate function signatures
    for f in &program.generics.functions {
        let item_res: GResult = (|| {
            if f.name.contains("__") || is_reserved_builtin_name(&f.name) {
                return Err(Diagnostic::new(
                    "E-GEN-001",
                    f.line,
                    format!(
                        "function name `{}` is reserved or contains `__` separator",
                        f.name
                    ),
                ));
            }
            let tp_set = validate_type_params(&f.type_params, &traits)?;
            validate_where_preds(&f.where_preds, &tp_set, &traits)?;
            let mut pseen = HashSet::new();
            for p in &f.params {
                check_not_compiler_temp(&p.name, p.line)?;
                if !pseen.insert(p.name.as_str()) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        p.line,
                        format!("duplicate parameter `{}` in `{}`", p.name, f.name),
                    ));
                }
                validate_gtype(&p.ty, p.line, &structs, &enums, &refinements, &tp_set, false)?;
            }
            validate_gtype(&f.ret, f.line, &structs, &enums, &refinements, &tp_set, false)?;
            if f.ret.contains_str() && f.ret != GType::Str {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    f.line,
                    format!(
                        "function `{}` cannot return borrowed `&str` inside a collection or compound type without a lifetime parameter",
                        f.name
                    ),
                ));
            }
            fns.insert(f.name.clone(), f);
            Ok(())
        })();
        if let Err(d) = item_res {
            decl_errors.push(d);
            if decl_errors.len() == crate::MAX_ERRORS {
                return;
            }
        }
    }

    if !decl_errors.is_empty() {
        return;
    }

    // 5. Type-check all refinements, impl bodies & function bodies against declared bounds (pre-monomorphization)
    let mut engine = Engine {
        traits,
        refinements,
        structs,
        enums,
        impls: &program.generics.impls,
        fns,
        struct_field_vis: &program.generics.struct_field_vis,
        fn_owner_mod: &program.generics.fn_owner_mod,
        cap_spans: &program.generics.cap_spans,
        source_text: &program.generics.source_text,
        stub_only_before_line: program.generics.stub_only_before_line,
        errors: std::cell::RefCell::new(Vec::new()),
        mono: MonoPlan::default(),
        seen_structs: HashSet::new(),
        visiting_structs: HashSet::new(),
        seen_enums: HashSet::new(),
        visiting_enums: HashSet::new(),
        seen_impls: HashSet::new(),
        seen_fns: HashSet::new(),
        current_ret_ty: GType::Unit,
    };

    for rf in &program.generics.refinements {
        if engine.at_error_limit() {
            break;
        }
        if let Err(d) = engine.check_refinement_pred(rf) {
            engine.record_err(d);
        }
    }

    for imp in &program.generics.impls {
        if engine.at_error_limit() {
            break;
        }
        if imp.line < engine.stub_only_before_line && imp.type_params.is_empty() {
            continue;
        }
        if let Err(d) = engine.check_impl_body(imp) {
            engine.record_err(d);
        }
    }
    for f in &program.generics.functions {
        if engine.at_error_limit() {
            break;
        }
        if f.line < engine.stub_only_before_line && f.type_params.is_empty() {
            continue;
        }
        if let Err(d) = engine.check_fn_body(f) {
            engine.record_err(d);
        }
    }
    for t in &program.generics.tests {
        if engine.at_error_limit() {
            break;
        }
        if let Err(d) = engine.check_test_body(t) {
            engine.record_err(d);
        }
    }
    for b in &program.generics.benches {
        if engine.at_error_limit() {
            break;
        }
        if let Err(d) = engine.check_bench_body(b) {
            engine.record_err(d);
        }
    }

    let mut body_errs = engine.errors.take();
    decl_errors.append(&mut body_errs);
    if !decl_errors.is_empty() {
        return;
    }

    // 6. Explicit monomorphization from concrete roots (including trait signatures!)
    let mut mono_errs: Vec<Diagnostic> = Vec::new();
    let mut push_mono = |r: GResult| {
        if let Err(d) = r
            && mono_errs.len() < crate::MAX_ERRORS
        {
            mono_errs.push(d);
        }
    };
    for tr in &program.generics.traits {
        for m in &tr.methods {
            for (_, pty) in &m.params {
                push_mono(engine.ensure_concrete_type(pty, m.line, 0));
            }
            push_mono(engine.ensure_concrete_type(&m.ret, m.line, 0));
        }
    }
    for rf in &program.generics.refinements {
        push_mono(engine.monomorphize_refinement(rf));
    }
    for en in &program.generics.enums {
        if en.type_params.is_empty() {
            push_mono(
                engine
                    .ensure_mono_enum(&en.name, &[], en.line, 0)
                    .map(|_| ()),
            );
        }
    }
    for st in &program.generics.structs {
        if st.type_params.is_empty() {
            push_mono(
                engine
                    .ensure_mono_struct(&st.name, &[], st.line, 0)
                    .map(|_| ()),
            );
        }
    }
    for imp in &program.generics.impls {
        if imp.type_params.is_empty() {
            push_mono(engine.ensure_mono_impl(imp, &HashMap::new(), imp.line, 0));
        }
    }
    for f in &program.generics.functions {
        if f.type_params.is_empty() {
            push_mono(engine.monomorphize_fn(f, &[], f.line, 0).map(|_| ()));
        }
    }
    for t in &program.generics.tests {
        push_mono(engine.monomorphize_test(t));
    }
    for b in &program.generics.benches {
        push_mono(engine.monomorphize_bench(b));
    }
    if !mono_errs.is_empty() {
        decl_errors.append(&mut mono_errs);
        return;
    }

    program.generics.mono = engine.mono;
}

/// Structural overlap check between two `impl` targets (renaming type parameters apart).
fn impl_targets_overlap(a: &GImplDef, b: &GImplDef) -> bool {
    let a_tps: HashSet<&str> = a.type_params.iter().map(|p| p.name.as_str()).collect();
    let b_tps: HashSet<&str> = b.type_params.iter().map(|p| p.name.as_str()).collect();
    targets_unifiable(&a.target, &a_tps, &b.target, &b_tps)
}

fn targets_unifiable(a: &GType, a_tps: &HashSet<&str>, b: &GType, b_tps: &HashSet<&str>) -> bool {
    let a_is_var = matches!(a, GType::Named { name, args } if args.is_empty() && a_tps.contains(name.as_str()));
    let b_is_var = matches!(b, GType::Named { name, args } if args.is_empty() && b_tps.contains(name.as_str()));
    if a_is_var || b_is_var {
        return true;
    }
    match (a, b) {
        (GType::Named { name: an, args: aa }, GType::Named { name: bn, args: ba }) => {
            an == bn
                && aa.len() == ba.len()
                && aa
                    .iter()
                    .zip(ba.iter())
                    .all(|(x, y)| targets_unifiable(x, a_tps, y, b_tps))
        }
        (GType::Tuple(ae), GType::Tuple(be)) => {
            ae.len() == be.len()
                && ae
                    .iter()
                    .zip(be.iter())
                    .all(|(x, y)| targets_unifiable(x, a_tps, y, b_tps))
        }
        (GType::Vec(ae), GType::Vec(be))
        | (GType::Option(ae), GType::Option(be))
        | (GType::Chan(ae), GType::Chan(be)) => targets_unifiable(ae, a_tps, be, b_tps),
        (GType::Map(ak, av), GType::Map(bk, bv))
        | (GType::Result(ak, av), GType::Result(bk, bv)) => {
            targets_unifiable(ak, a_tps, bk, b_tps) && targets_unifiable(av, a_tps, bv, b_tps)
        }
        _ => a == b,
    }
}

fn is_reserved_builtin_name(name: &str) -> bool {
    matches!(
        name,
        "Vec"
            | "Map"
            | "Option"
            | "Result"
            | "Bytes"
            | "Chan"
            | "WaitGroup"
            | "AtomicU64"
            | "Some"
            | "None"
            | "Ok"
            | "Err"
            | "String"
            | "u64"
            | "i32"
            | "i64"
            | "bool"
            | "str"
            | "TryFrom"
    )
}

fn check_not_compiler_temp(name: &str, line: usize) -> GResult {
    if name.starts_with("__blz_") {
        return Err(Diagnostic::new(
            "E-GEN-001",
            line,
            format!("identifier `{name}` uses reserved compiler prefix `__blz_`"),
        ));
    }
    Ok(())
}

fn is_supported_refinement_base(ty: &GType) -> bool {
    match ty {
        GType::U64 | GType::I32 | GType::I64 | GType::Bool | GType::String | GType::Bytes => true,
        GType::Vec(elem) => !elem.contains_str(),
        _ => false,
    }
}

fn is_refinement_base_copy(ty: &GType) -> bool {
    matches!(ty, GType::U64 | GType::I32 | GType::I64 | GType::Bool)
}

fn is_refinement_base_ord(ty: &GType) -> bool {
    matches!(
        ty,
        GType::U64 | GType::I32 | GType::I64 | GType::Bool | GType::String | GType::Bytes
    )
}

fn is_ord_key(
    ty: &GType,
    tp_set: &HashSet<&str>,
    refinements: &HashMap<String, &GRefinementDef>,
) -> bool {
    match ty {
        GType::Unit
        | GType::U64
        | GType::I32
        | GType::I64
        | GType::Bool
        | GType::Str
        | GType::String
        | GType::Bytes => true,
        GType::Tuple(elems) => elems.iter().all(|e| is_ord_key(e, tp_set, refinements)),
        GType::Named { name, args } if args.is_empty() && tp_set.contains(name.as_str()) => true,
        GType::Named { name, args }
            if args.is_empty()
                && refinements
                    .get(name)
                    .is_some_and(|rf| is_refinement_base_ord(&rf.base)) =>
        {
            true
        }
        _ => false,
    }
}

fn validate_type_params<'a>(
    params: &'a [TypeParam],
    traits: &HashMap<String, &GTraitDef>,
) -> GResult<HashSet<&'a str>> {
    let mut set = HashSet::new();
    for p in params {
        if !set.insert(p.name.as_str()) {
            return Err(Diagnostic::new(
                "E-GEN-001",
                p.line,
                format!("duplicate type parameter `{}`", p.name),
            ));
        }
        for b in &p.bounds {
            if !traits.contains_key(b) {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    p.line,
                    format!("unknown trait bound `{b}` on `{}`", p.name),
                ));
            }
        }
    }
    Ok(set)
}

fn validate_where_preds(
    preds: &[WherePred],
    tp_set: &HashSet<&str>,
    traits: &HashMap<String, &GTraitDef>,
) -> GResult {
    for wp in preds {
        if !tp_set.contains(wp.ty_param.as_str()) {
            return Err(Diagnostic::new(
                "E-GEN-001",
                wp.line,
                format!("unknown type parameter `{}` in `where` clause", wp.ty_param),
            ));
        }
        for b in &wp.bounds {
            if !traits.contains_key(b) {
                return Err(Diagnostic::new(
                    "E-TRAIT-003",
                    wp.line,
                    format!("unknown trait bound `{b}` in `where` clause"),
                ));
            }
        }
    }
    Ok(())
}

fn validate_gtype(
    ty: &GType,
    line: usize,
    structs: &HashMap<String, &GStructDef>,
    enums: &HashMap<String, &GEnumDef>,
    refinements: &HashMap<String, &GRefinementDef>,
    tp_set: &HashSet<&str>,
    allow_self: bool,
) -> GResult {
    match ty {
        GType::Unit
        | GType::U64
        | GType::I32
        | GType::I64
        | GType::Bool
        | GType::Str
        | GType::String
        | GType::Bytes
        | GType::WaitGroup
        | GType::AtomicU64 => Ok(()),
        GType::SelfTy => {
            if allow_self {
                Ok(())
            } else {
                Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    "`Self` is only valid inside `trait` and `impl` blocks",
                ))
            }
        }
        GType::Vec(elem) | GType::Option(elem) => {
            validate_gtype(elem, line, structs, enums, refinements, tp_set, allow_self)
        }
        GType::Chan(elem) => {
            if elem.contains_str() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    "`Chan<T>` cannot hold borrowed `&str`; use `String` instead",
                ));
            }
            validate_gtype(elem, line, structs, enums, refinements, tp_set, allow_self)
        }
        GType::Map(k, v) => {
            validate_gtype(k, line, structs, enums, refinements, tp_set, allow_self)?;
            validate_gtype(v, line, structs, enums, refinements, tp_set, allow_self)?;
            if !is_ord_key(k, tp_set, refinements) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("`Map` key type `{k:?}` does not satisfy `Ord`"),
                ));
            }
            Ok(())
        }
        GType::Result(ok, err) => {
            validate_gtype(ok, line, structs, enums, refinements, tp_set, allow_self)?;
            validate_gtype(err, line, structs, enums, refinements, tp_set, allow_self)
        }
        GType::Tuple(elems) => {
            for e in elems {
                validate_gtype(e, line, structs, enums, refinements, tp_set, allow_self)?;
            }
            Ok(())
        }
        GType::Named { name, args } => {
            if tp_set.contains(name.as_str()) {
                if !args.is_empty() {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        line,
                        format!("type parameter `{name}` cannot take type arguments"),
                    ));
                }
                return Ok(());
            }
            if refinements.contains_key(name) {
                if !args.is_empty() {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        line,
                        format!("refinement type `{name}` does not take type arguments"),
                    ));
                }
                return Ok(());
            }
            if let Some(st) = structs.get(name) {
                if args.len() != st.type_params.len() {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        line,
                        format!(
                            "struct `{name}` expects {} type argument(s), got {}",
                            st.type_params.len(),
                            args.len()
                        ),
                    ));
                }
                for a in args {
                    validate_gtype(a, line, structs, enums, refinements, tp_set, allow_self)?;
                }
                return Ok(());
            }
            if let Some(en) = enums.get(name) {
                if args.len() != en.type_params.len() {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        line,
                        format!(
                            "enum `{name}` expects {} type argument(s), got {}",
                            en.type_params.len(),
                            args.len()
                        ),
                    ));
                }
                for a in args {
                    validate_gtype(a, line, structs, enums, refinements, tp_set, allow_self)?;
                }
                return Ok(());
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("unknown type `{name}`"),
            ))
        }
    }
}

fn merge_bounds(
    type_params: &[TypeParam],
    where_preds: &[WherePred],
) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for tp in type_params {
        map.entry(tp.name.clone())
            .or_default()
            .extend(tp.bounds.iter().cloned());
    }
    for wp in where_preds {
        map.entry(wp.ty_param.clone())
            .or_default()
            .extend(wp.bounds.iter().cloned());
    }
    map
}

#[derive(Clone)]
struct LocalVar {
    ty: GType,
    mutable: bool,
    decl_line: usize,
}

struct ScopeEnv {
    scopes: Vec<HashMap<String, LocalVar>>,
}

impl ScopeEnv {
    fn new() -> Self {
        Self {
            scopes: vec![HashMap::new()],
        }
    }
    fn push(&mut self) {
        self.scopes.push(HashMap::new());
    }
    fn pop(&mut self) {
        self.scopes.pop();
    }
    fn insert(&mut self, name: String, var: LocalVar) {
        if let Some(top) = self.scopes.last_mut() {
            top.insert(name, var);
        }
    }
    fn get(&self, name: &str) -> Option<&LocalVar> {
        for s in self.scopes.iter().rev() {
            if let Some(v) = s.get(name) {
                return Some(v);
            }
        }
        None
    }
    fn all_names(&self) -> Vec<&str> {
        let mut names = Vec::new();
        for s in self.scopes.iter().rev() {
            for k in s.keys() {
                if !names.contains(&k.as_str()) {
                    names.push(k.as_str());
                }
            }
        }
        names
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PureExprKind {
    Refinement,
    Contract,
}

#[derive(Clone)]
struct CheckCtx {
    bounds: HashMap<String, Vec<String>>,
    tp_names: HashSet<String>,
    self_ty: Option<GType>,
    self_mode: Option<SelfMode>,
    ret_ty: GType,
    current_mod: Option<String>,
    loop_depth: usize,
    scope_depth: usize,
    in_spawn: bool,
    in_defer: bool,
    pure_expr: Option<PureExprKind>,
}

struct Engine<'a> {
    traits: HashMap<String, &'a GTraitDef>,
    refinements: HashMap<String, &'a GRefinementDef>,
    structs: HashMap<String, &'a GStructDef>,
    enums: HashMap<String, &'a GEnumDef>,
    impls: &'a [GImplDef],
    fns: HashMap<String, &'a GFnDef>,
    struct_field_vis: &'a HashMap<String, (String, HashMap<String, bool>)>,
    fn_owner_mod: &'a HashMap<String, String>,
    cap_spans: &'a [CapLineSpan],
    source_text: &'a str,
    stub_only_before_line: usize,
    errors: std::cell::RefCell<Vec<Diagnostic>>,
    mono: MonoPlan,
    /// Structural cache keys to guarantee zero mangling collisions!
    seen_structs: HashSet<(String, Vec<GType>)>,
    visiting_structs: HashSet<(String, Vec<GType>)>,
    seen_enums: HashSet<(String, Vec<GType>)>,
    visiting_enums: HashSet<(String, Vec<GType>)>,
    seen_impls: HashSet<(String, GType)>,
    seen_fns: HashSet<(String, Vec<GType>)>,
    current_ret_ty: GType,
}

impl<'a> Engine<'a> {
    fn span_for_line(&self, line: usize) -> Option<&'a CapLineSpan> {
        self.cap_spans
            .iter()
            .find(|s| line >= s.start_line && line <= s.end_line)
    }

    fn impl_visible_from(&self, imp: &GImplDef, call_line: usize) -> bool {
        let Some(caller_span) = self.span_for_line(call_line) else {
            return true;
        };
        let Some(allowed_pkgs) = &caller_span.visible_pkgs else {
            return true;
        };
        let Some(imp_span) = self.span_for_line(imp.line) else {
            return true;
        };
        allowed_pkgs.contains(&imp_span.pkg_name)
    }

    fn record_err(&self, d: Diagnostic) {
        let mut errs = self.errors.borrow_mut();
        if errs.len() < crate::MAX_ERRORS {
            errs.push(d);
        }
    }

    fn at_error_limit(&self) -> bool {
        self.errors.borrow().len() >= crate::MAX_ERRORS
    }

    fn attach_ident_span(&self, d: Diagnostic, ident: &str) -> Diagnostic {
        if let Some(((col, end_col), _)) =
            crate::diag::find_ident_on_line(self.source_text, d.line, ident)
        {
            d.with_col_span(col, end_col)
        } else {
            d
        }
    }

    fn diag_undefined_var(&self, line: usize, name: &str, env: &ScopeEnv) -> Diagnostic {
        let mut d = Diagnostic::new("E-TYPE", line, format!("undefined variable `{name}`"));
        let span_info = crate::diag::find_ident_on_line(self.source_text, line, name);
        if let Some(((col, end_col), _)) = span_info {
            d = d.with_col_span(col, end_col);
        }
        if let Some(cand) = crate::diag::suggest_similar_name(name, env.all_names()) {
            d = d.with_help(format!("did you mean `{cand}`?"));
            if let Some(((col, end_col), true)) = span_info {
                d = d.with_fix(crate::TextEdit {
                    line,
                    col,
                    end_line: line,
                    end_col,
                    replacement: cand.clone(),
                    description: format!("replace `{name}` with `{cand}`"),
                });
            }
        }
        d
    }

    fn diag_unknown_fn(&self, line: usize, callee: &str) -> Diagnostic {
        let mut d = Diagnostic::new("E-TYPE", line, format!("unknown function `{callee}`"));
        let span_info = crate::diag::find_ident_on_line(self.source_text, line, callee);
        if let Some(((col, end_col), _)) = span_info {
            d = d.with_col_span(col, end_col);
        }
        let visible = self
            .span_for_line(line)
            .and_then(|s| s.visible_fns.as_ref());
        let candidates = self
            .fns
            .keys()
            .map(String::as_str)
            .filter(|k| visible.is_none_or(|v| v.contains(*k)));
        if let Some(cand) = crate::diag::suggest_similar_name(callee, candidates) {
            d = d.with_help(format!("did you mean `{cand}`?"));
            if let Some(((col, end_col), true)) = span_info {
                d = d.with_fix(crate::TextEdit {
                    line,
                    col,
                    end_line: line,
                    end_col,
                    replacement: cand.clone(),
                    description: format!("replace `{callee}` with `{cand}`"),
                });
            }
        }
        d
    }

    fn diag_unknown_field(
        &self,
        line: usize,
        ty_name: &str,
        field: &str,
        known: &[&str],
    ) -> Diagnostic {
        let mut d = Diagnostic::new(
            "E-TYPE",
            line,
            format!("unknown field `{field}` on `{ty_name}`"),
        );
        let span_info = crate::diag::find_ident_on_line(self.source_text, line, field);
        if let Some(((col, end_col), _)) = span_info {
            d = d.with_col_span(col, end_col);
        }
        if let Some(cand) = crate::diag::suggest_similar_name(field, known.iter().copied()) {
            d = d.with_help(format!("did you mean `{cand}`?"));
            if let Some(((col, end_col), true)) = span_info {
                d = d.with_fix(crate::TextEdit {
                    line,
                    col,
                    end_line: line,
                    end_col,
                    replacement: cand.clone(),
                    description: format!("replace field `{field}` with `{cand}`"),
                });
            }
        }
        d
    }

    fn diag_immutable_var(
        &self,
        line: usize,
        name: &str,
        decl_line: usize,
        msg: String,
    ) -> Diagnostic {
        let mut d = self.attach_ident_span(Diagnostic::new("E-CAPTURE-001", line, msg), name);
        if decl_line > 0 {
            d = d.with_help(format!("declare `{name}` as mutable with `let mut {name}`"));
            if let Some(fix) = crate::diag::find_let_decl_fix(self.source_text, decl_line, name) {
                d = d.with_fix(fix);
            }
        }
        d
    }

    fn check_capability(&self, line: usize, cap: Capability, op: &str) -> GResult {
        if let Some(span) = self.span_for_line(line)
            && let Some(allowed) = &span.allowed_caps
            && !allowed.contains(&cap)
        {
            let mut d = Diagnostic::new(
                "E-CAP-001",
                line,
                format!(
                    "operation `{op}` requires capability `{cap}`, which is not permitted by package `{}` (caps = [{}])",
                    span.pkg_name,
                    format_caps(allowed),
                ),
            )
            .with_help(format!(
                "add \"{cap}\" to `caps = [...]` in blazar.toml, or refactor to a pure alternative"
            ));
            let token_hint = op.split_whitespace().last().unwrap_or(op);
            if let Some((col, end_col)) =
                crate::diag::find_token_on_line(self.source_text, line, token_hint)
            {
                d = d.with_col_span(col, end_col);
            }
            return Err(d);
        }
        Ok(())
    }

    fn check_refinement_pred(&self, rf: &GRefinementDef) -> GResult {
        let ctx = CheckCtx {
            bounds: HashMap::new(),
            tp_names: HashSet::new(),
            self_ty: Some(rf.base.clone()),
            self_mode: Some(SelfMode::Ref),
            ret_ty: GType::Bool,
            current_mod: None,
            loop_depth: 0,
            scope_depth: 0,
            in_spawn: false,
            in_defer: false,
            pure_expr: Some(PureExprKind::Refinement),
        };
        let mut env = ScopeEnv::new();
        let ty = self.check_expr_expected(&rf.predicate, Some(&GType::Bool), &mut env, &ctx)?;
        if ty != GType::Bool {
            return Err(Diagnostic::new(
                "E-REFINE-002",
                rf.line,
                format!(
                    "refinement `{}` predicate must evaluate to `bool`, found `{ty:?}`",
                    rf.name
                ),
            ));
        }
        self.check_expr_purity(
            &rf.predicate,
            PureExprKind::Refinement,
            rf.line,
            &mut HashSet::new(),
        )?;
        Ok(())
    }

    fn monomorphize_refinement(&mut self, rf: &GRefinementDef) -> GResult {
        let empty_subst = HashMap::new();
        let empty_bounds = HashMap::new();
        let mut env = ScopeEnv::new();
        let mut orig_env = ScopeEnv::new();
        self.ensure_concrete_type(&rf.base, rf.line, 0)?;
        let (mpred, _, _) = self.mono_expr_expected(
            &rf.predicate,
            Some(&GType::Bool),
            &empty_subst,
            Some(&rf.base),
            Some(&rf.base),
            &empty_bounds,
            &mut env,
            &mut orig_env,
            0,
        )?;
        self.check_expr_purity(
            &mpred,
            PureExprKind::Refinement,
            rf.line,
            &mut HashSet::new(),
        )?;
        self.mono.refinements.push(MonoRefinement {
            public: rf.public || !self.traits.is_empty(),
            mangled_name: rf.name.clone(),
            base: rf.base.clone(),
            predicate: mpred,
            pred_text: rf.pred_text.clone(),
        });
        Ok(())
    }

    fn check_contracts(
        &self,
        fn_name: &str,
        params: &[(String, GType)],
        ret_ty: &GType,
        requires: &[ContractClause],
        ensures: &[ContractClause],
        base_ctx: &CheckCtx,
    ) -> GResult {
        let mut req_ctx = base_ctx.clone();
        req_ctx.pure_expr = Some(PureExprKind::Contract);
        req_ctx.ret_ty = GType::Bool;
        if req_ctx.self_mode == Some(SelfMode::MutRef) {
            req_ctx.self_mode = Some(SelfMode::Ref);
        }

        let mut req_env = ScopeEnv::new();
        for (pn, pt) in params {
            req_env.insert(
                pn.clone(),
                LocalVar {
                    ty: pt.clone(),
                    mutable: false,
                    decl_line: 0,
                },
            );
        }
        for clause in requires {
            let ty =
                self.check_expr_expected(&clause.expr, Some(&GType::Bool), &mut req_env, &req_ctx)?;
            if ty != GType::Bool {
                return Err(Diagnostic::new(
                    "E-CONTRACT-002",
                    clause.line,
                    format!(
                        "`requires` clause in `{fn_name}` must evaluate to `bool`, found `{ty:?}`"
                    ),
                ));
            }
            self.check_expr_purity(
                &clause.expr,
                PureExprKind::Contract,
                clause.line,
                &mut HashSet::new(),
            )?;
        }

        if !ensures.is_empty() {
            if params.iter().any(|(pn, _)| pn == "result") {
                return Err(Diagnostic::new(
                    "E-CONTRACT-002",
                    ensures[0].line,
                    format!(
                        "function `{fn_name}` cannot have a parameter named `result` when using `ensures` (reserved for return value)"
                    ),
                ));
            }
            let mut ens_env = ScopeEnv::new();
            for (pn, pt) in params {
                ens_env.insert(
                    pn.clone(),
                    LocalVar {
                        ty: pt.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
            }
            ens_env.insert(
                "result".to_string(),
                LocalVar {
                    ty: ret_ty.clone(),
                    mutable: false,
                    decl_line: 0,
                },
            );
            for clause in ensures {
                let ty = self.check_expr_expected(
                    &clause.expr,
                    Some(&GType::Bool),
                    &mut ens_env,
                    &req_ctx,
                )?;
                if ty != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-CONTRACT-002",
                        clause.line,
                        format!(
                            "`ensures` clause in `{fn_name}` must evaluate to `bool`, found `{ty:?}`"
                        ),
                    ));
                }
                self.check_expr_purity(
                    &clause.expr,
                    PureExprKind::Contract,
                    clause.line,
                    &mut HashSet::new(),
                )?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_contracts(
        &mut self,
        clauses: &[ContractClause],
        ret_ty: Option<&GType>,
        orig_ret_ty: Option<&GType>,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<Vec<ContractClause>> {
        if clauses.is_empty() {
            return Ok(Vec::new());
        }
        env.push();
        orig_env.push();
        if let (Some(rt), Some(ort)) = (ret_ty, orig_ret_ty) {
            env.insert(
                "result".to_string(),
                LocalVar {
                    ty: rt.clone(),
                    mutable: false,
                    decl_line: 0,
                },
            );
            orig_env.insert(
                "result".to_string(),
                LocalVar {
                    ty: ort.clone(),
                    mutable: false,
                    decl_line: 0,
                },
            );
        }
        let mut out = Vec::with_capacity(clauses.len());
        for c in clauses {
            let res = self.mono_expr_expected(
                &c.expr,
                Some(&GType::Bool),
                subst,
                self_ty,
                orig_self_ty,
                orig_bounds,
                env,
                orig_env,
                depth,
            );
            match res {
                Ok((mexpr, _, _)) => {
                    if let Err(d) = self.check_expr_purity(
                        &mexpr,
                        PureExprKind::Contract,
                        c.line,
                        &mut HashSet::new(),
                    ) {
                        env.pop();
                        orig_env.pop();
                        return Err(d);
                    }
                    out.push(ContractClause {
                        expr: mexpr,
                        text: c.text.clone(),
                        line: c.line,
                    });
                }
                Err(d) => {
                    env.pop();
                    orig_env.pop();
                    return Err(d);
                }
            }
        }
        env.pop();
        orig_env.pop();
        Ok(out)
    }

    fn check_impl_body(&self, imp: &GImplDef) -> GResult {
        let bounds = merge_bounds(&imp.type_params, &imp.where_preds);
        let tp_names: HashSet<String> = imp.type_params.iter().map(|p| p.name.clone()).collect();
        let empty = HashMap::new();
        for m in &imp.methods {
            let ret_ty = m.ret.substitute(&empty, Some(&imp.target));
            let ctx = CheckCtx {
                bounds: bounds.clone(),
                tp_names: tp_names.clone(),
                self_ty: Some(imp.target.clone()),
                self_mode: Some(m.self_mode),
                ret_ty: ret_ty.clone(),
                current_mod: match &imp.target {
                    GType::Named { name, .. } => {
                        self.struct_field_vis.get(name).map(|(o, _)| o.clone())
                    }
                    _ => None,
                },
                loop_depth: 0,
                scope_depth: 0,
                in_spawn: false,
                in_defer: false,
                pure_expr: None,
            };
            let mut env = ScopeEnv::new();
            let mut contract_params = Vec::with_capacity(m.params.len());
            for (pn, pt) in &m.params {
                check_not_compiler_temp(pn, m.line)?;
                let sub_pt = pt.substitute(&empty, Some(&imp.target));
                contract_params.push((pn.clone(), sub_pt.clone()));
                env.insert(
                    pn.clone(),
                    LocalVar {
                        ty: sub_pt,
                        mutable: false,
                        decl_line: 0,
                    },
                );
            }
            self.check_contracts(
                &m.name,
                &contract_params,
                &ret_ty,
                &m.requires,
                &m.ensures,
                &ctx,
            )?;
            let tail_ty = self.check_block(&m.body, &mut env, &ctx, true, Some(&ret_ty))?;
            if let Some(tail) = &m.body.tail {
                if !gexpr_always_returns(tail) && tail_ty != ret_ty {
                    self.record_err(Diagnostic::new(
                        "E-TYPE",
                        m.line,
                        format!(
                            "method `{}` return mismatch: expected `{ret_ty:?}`, found `{tail_ty:?}`",
                            m.name
                        ),
                    ));
                }
            } else if ret_ty != GType::Unit && !gblock_always_returns(&m.body) {
                self.record_err(Diagnostic::new(
                    "E-TYPE",
                    m.line,
                    format!("method `{}` must return `{ret_ty:?}`", m.name),
                ));
            }
        }
        Ok(())
    }

    fn check_test_body(&self, t: &GTestDef) -> GResult {
        let ctx = CheckCtx {
            bounds: HashMap::new(),
            tp_names: HashSet::new(),
            self_ty: None,
            self_mode: None,
            ret_ty: GType::Unit,
            current_mod: None,
            loop_depth: 0,
            scope_depth: 0,
            in_spawn: false,
            in_defer: false,
            pure_expr: None,
        };
        let mut env = ScopeEnv::new();
        let bty = self.check_block(&t.body, &mut env, &ctx, false, Some(&GType::Unit))?;
        if t.body.tail.is_some() && bty != GType::Unit {
            return Err(Diagnostic::new(
                "E-TYPE",
                t.line,
                "`test` block must evaluate to `()`",
            ));
        }
        Ok(())
    }

    fn monomorphize_test(&mut self, t: &GTestDef) -> GResult {
        let empty_subst = HashMap::new();
        let empty_bounds = HashMap::new();
        let mut env = ScopeEnv::new();
        let mut orig_env = ScopeEnv::new();
        self.current_ret_ty = GType::Unit;
        let (body, _) = self.mono_block(
            &t.body,
            &empty_subst,
            None,
            None,
            &empty_bounds,
            &mut env,
            &mut orig_env,
            0,
        )?;
        self.mono.tests.push(MonoTest {
            name: t.name.clone(),
            body,
        });
        Ok(())
    }

    fn check_bench_body(&self, b: &GBenchDef) -> GResult {
        let ctx = CheckCtx {
            bounds: HashMap::new(),
            tp_names: HashSet::new(),
            self_ty: None,
            self_mode: None,
            ret_ty: GType::Unit,
            current_mod: None,
            loop_depth: 0,
            scope_depth: 0,
            in_spawn: false,
            in_defer: false,
            pure_expr: None,
        };
        let mut env = ScopeEnv::new();
        let _ = self.check_block(&b.body, &mut env, &ctx, false, None)?;
        Ok(())
    }

    fn monomorphize_bench(&mut self, b: &GBenchDef) -> GResult {
        let empty_subst = HashMap::new();
        let empty_bounds = HashMap::new();
        let mut env = ScopeEnv::new();
        let mut orig_env = ScopeEnv::new();
        self.current_ret_ty = GType::Unit;
        let (body, _) = self.mono_block(
            &b.body,
            &empty_subst,
            None,
            None,
            &empty_bounds,
            &mut env,
            &mut orig_env,
            0,
        )?;
        self.mono.benches.push(MonoBench {
            name: b.name.clone(),
            body,
        });
        Ok(())
    }

    fn check_asm_fn_contract(&self, f: &GFnDef) -> GResult {
        let Some(spec) = &f.asm_kernel else {
            return Ok(());
        };
        if !f.type_params.is_empty() || !f.where_preds.is_empty() {
            return Err(Diagnostic::new(
                "E-ASM-004",
                spec.line,
                format!(
                    "`asm fn {}` cannot have generic type parameters or `where` clauses",
                    f.name
                ),
            ));
        }
        crate::singularity::validate_kernel_spec_syntax(&spec.spec)
            .map_err(|msg| Diagnostic::new("E-ASM-001", spec.line, msg))?;
        let Some(contract) = crate::singularity::lookup_kernel(&spec.spec) else {
            let known = crate::singularity::audited_kernel_ids().join(", ");
            return Err(Diagnostic::new(
                "E-ASM-002",
                spec.line,
                format!(
                    "unknown or unaudited Singularity kernel `{}` in `asm fn {}` (audited kernels: {known})",
                    spec.spec, f.name
                ),
            ));
        };
        if f.params.iter().any(|p| p.mutable) {
            return Err(Diagnostic::new(
                "E-ASM-003",
                f.line,
                format!(
                    "`asm fn {}` parameters must be immutable to preserve pure kernel contract `{}`",
                    f.name, contract.id
                ),
            ));
        }
        let expected_params = contract.expected_params();
        let actual_params: Vec<GType> = f.params.iter().map(|p| p.ty.clone()).collect();
        let expected_ret = contract.expected_ret();
        if actual_params != expected_params || f.ret != expected_ret {
            return Err(Diagnostic::new(
                "E-ASM-003",
                f.line,
                format!(
                    "`asm fn {}` signature does not match Singularity kernel `{}`: expected `{}`",
                    f.name,
                    contract.id,
                    contract.signature_display()
                ),
            ));
        }
        if f.body.stmts.is_empty() && f.body.tail.is_none() {
            return Err(Diagnostic::new(
                "E-ASM-005",
                f.line,
                format!(
                    "`asm fn {}` must provide a non-empty safe Blazar fallback body for `--fast` and `BARYON_BLAZAR_ASM=0`",
                    f.name
                ),
            ));
        }
        Ok(())
    }

    fn check_fn_body(&self, f: &GFnDef) -> GResult {
        self.check_asm_fn_contract(f)?;
        let bounds = merge_bounds(&f.type_params, &f.where_preds);
        let tp_names: HashSet<String> = f.type_params.iter().map(|p| p.name.clone()).collect();
        let ctx = CheckCtx {
            bounds,
            tp_names,
            self_ty: None,
            self_mode: None,
            ret_ty: f.ret.clone(),
            current_mod: self.fn_owner_mod.get(&f.name).cloned(),
            loop_depth: 0,
            scope_depth: 0,
            in_spawn: false,
            in_defer: false,
            pure_expr: None,
        };
        let mut env = ScopeEnv::new();
        let mut contract_params = Vec::with_capacity(f.params.len());
        for p in &f.params {
            contract_params.push((p.name.clone(), p.ty.clone()));
            env.insert(
                p.name.clone(),
                LocalVar {
                    ty: p.ty.clone(),
                    mutable: p.mutable,
                    decl_line: 0,
                },
            );
        }
        self.check_contracts(
            &f.name,
            &contract_params,
            &f.ret,
            &f.requires,
            &f.ensures,
            &ctx,
        )?;
        let tail_ty = self.check_block(&f.body, &mut env, &ctx, true, Some(&f.ret))?;
        if let Some(tail) = &f.body.tail {
            if !gexpr_always_returns(tail) && tail_ty != f.ret {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    f.line,
                    format!(
                        "function `{}` return mismatch: expected `{:?}`, found `{tail_ty:?}`",
                        f.name, f.ret
                    ),
                ));
            }
        } else if f.ret != GType::Unit && !gblock_always_returns(&f.body) {
            return Err(Diagnostic::new(
                "E-TYPE",
                f.line,
                format!("function `{}` must return `{:?}`", f.name, f.ret),
            ));
        }
        Ok(())
    }

    fn check_struct_bounds(
        &self,
        name: &str,
        args: &[GType],
        in_scope_bounds: &HashMap<String, Vec<String>>,
        line: usize,
    ) -> GResult {
        let Some(st) = self.structs.get(name) else {
            return Ok(());
        };
        for (tp, arg) in st.type_params.iter().zip(args.iter()) {
            if arg.contains_str() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!(
                        "struct `{name}` cannot be instantiated with borrowed `&str` without a lifetime parameter"
                    ),
                ));
            }
            for req in &tp.bounds {
                self.check_bound_holds(arg, req, in_scope_bounds, line, 0)?;
            }
        }
        Ok(())
    }

    fn check_enum_bounds(
        &self,
        name: &str,
        args: &[GType],
        in_scope_bounds: &HashMap<String, Vec<String>>,
        line: usize,
    ) -> GResult {
        let Some(en) = self.enums.get(name) else {
            return Ok(());
        };
        for (tp, arg) in en.type_params.iter().zip(args.iter()) {
            if arg.contains_str() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!(
                        "enum `{name}` cannot be instantiated with borrowed `&str` without a lifetime parameter"
                    ),
                ));
            }
            for req in &tp.bounds {
                self.check_bound_holds(arg, req, in_scope_bounds, line, 0)?;
            }
        }
        Ok(())
    }

    fn check_block(
        &self,
        block: &GBlock,
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
        is_root: bool,
        expected: Option<&GType>,
    ) -> GResult<GType> {
        if !is_root {
            env.push();
        }
        for s in &block.stmts {
            if let Err(d) = self.check_stmt(s, env, ctx) {
                self.record_err(d);
                if self.at_error_limit() {
                    if !is_root {
                        env.pop();
                    }
                    return Ok(GType::Unit);
                }
            }
        }
        let ty = if let Some(t) = &block.tail {
            match self.check_expr_expected(t, expected, env, ctx) {
                Ok(t_ty) => t_ty,
                Err(d) => {
                    self.record_err(d);
                    expected.cloned().unwrap_or(GType::Unit)
                }
            }
        } else {
            GType::Unit
        };
        if !is_root {
            env.pop();
        }
        Ok(ty)
    }

    fn check_stmt(&self, stmt: &GStmt, env: &mut ScopeEnv, ctx: &CheckCtx) -> GResult {
        match &stmt.kind {
            GStmtKind::Let {
                mutable,
                name,
                ty,
                init,
            } => {
                check_not_compiler_temp(name, stmt.line)?;
                let final_ty = if let Some(ann) = ty {
                    let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                    validate_gtype(
                        ann,
                        stmt.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    let ann = ann.substitute(&HashMap::new(), ctx.self_ty.as_ref());
                    match self.check_expr_expected(init, Some(&ann), env, ctx) {
                        Ok(init_ty) => {
                            if ann != init_ty {
                                self.record_err(self.attach_ident_span(
                                    Diagnostic::new(
                                        "E-TYPE",
                                        stmt.line,
                                        format!(
                                            "type mismatch in `let {name}`: expected `{ann:?}`, found `{init_ty:?}`"
                                        ),
                                    ),
                                    name,
                                ));
                            }
                        }
                        Err(d) => {
                            self.record_err(d);
                        }
                    }
                    ann
                } else {
                    self.check_expr(init, env, ctx)?
                };
                env.insert(
                    name.clone(),
                    LocalVar {
                        ty: final_ty,
                        mutable: *mutable,
                        decl_line: stmt.line,
                    },
                );
                Ok(())
            }
            GStmtKind::Assign {
                target,
                field,
                op,
                value,
            } => {
                let target_ty = if target == "self" {
                    let Some(st) = &ctx.self_ty else {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            stmt.line,
                            "`self` outside method",
                        ));
                    };
                    if ctx.self_mode == Some(SelfMode::Ref) {
                        return Err(Diagnostic::new(
                            "E-CAPTURE-001",
                            stmt.line,
                            "cannot mutate `self` inside `&self` method",
                        ));
                    }
                    if let Some(fname) = field {
                        self.lookup_field_type(st, fname, stmt.line)?
                    } else {
                        st.clone()
                    }
                } else {
                    let Some(var) = env.get(target).cloned() else {
                        return Err(self.diag_undefined_var(stmt.line, target, env));
                    };
                    if !var.mutable {
                        return Err(self.diag_immutable_var(
                            stmt.line,
                            target,
                            var.decl_line,
                            format!("cannot mutate immutable variable `{target}`"),
                        ));
                    }
                    if let Some(fname) = field {
                        self.check_field_access_vis(&var.ty, fname, ctx, stmt.line)?;
                        self.lookup_field_type(&var.ty, fname, stmt.line)?
                    } else {
                        var.ty
                    }
                };
                let val_ty = self.check_expr_expected(value, Some(&target_ty), env, ctx)?;
                match op {
                    AssignOp::Set => {
                        if val_ty != target_ty {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                stmt.line,
                                format!(
                                    "assignment type mismatch: expected `{target_ty:?}`, found `{val_ty:?}`"
                                ),
                            ));
                        }
                    }
                    AssignOp::AddAssign | AssignOp::SubAssign => {
                        if !target_ty.is_int() || val_ty != target_ty {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                stmt.line,
                                "compound assignment requires matching integer operands",
                            ));
                        }
                    }
                }
                Ok(())
            }
            GStmtKind::Expr(e) => {
                self.check_expr(e, env, ctx)?;
                Ok(())
            }
            GStmtKind::Return(opt) => {
                if ctx.in_spawn {
                    return Err(Diagnostic::new(
                        "E-CONC-007",
                        stmt.line,
                        "`return` cannot escape a `spawn` block",
                    ));
                }
                if ctx.in_defer {
                    return Err(Diagnostic::new(
                        "E-CONC-009",
                        stmt.line,
                        "`return` cannot be used inside a `defer` block",
                    ));
                }
                let got = if let Some(e) = opt {
                    self.check_expr_expected(e, Some(&ctx.ret_ty), env, ctx)?
                } else {
                    GType::Unit
                };
                if got != ctx.ret_ty {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        format!(
                            "return type mismatch: expected `{:?}`, found `{got:?}`",
                            ctx.ret_ty
                        ),
                    ));
                }
                Ok(())
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.check_expr(cond, env, ctx)?;
                if c != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`if` condition must be `bool`",
                    ));
                }
                self.check_block(then_branch, env, ctx, false, None)?;
                if let Some(eb) = else_branch {
                    self.check_block(eb, env, ctx, false, None)?;
                }
                Ok(())
            }
            GStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                check_not_compiler_temp(var, stmt.line)?;
                let (s, e) = if is_untyped_int_expr(start) && !is_untyped_int_expr(end) {
                    let e = self.check_expr(end, env, ctx)?;
                    let s = self.check_expr_expected(start, Some(&e), env, ctx)?;
                    (s, e)
                } else {
                    let s = self.check_expr(start, env, ctx)?;
                    let e = self.check_expr_expected(end, Some(&s), env, ctx)?;
                    (s, e)
                };
                if !s.is_int() || s != e {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`for` range bounds must have matching integer types",
                    ));
                }
                let mut loop_ctx = ctx.clone();
                loop_ctx.loop_depth += 1;
                env.push();
                env.insert(
                    var.clone(),
                    LocalVar {
                        ty: s,
                        mutable: false,
                        decl_line: 0,
                    },
                );
                for st in &body.stmts {
                    self.check_stmt(st, env, &loop_ctx)?;
                }
                if let Some(t) = &body.tail {
                    self.check_expr(t, env, &loop_ctx)?;
                }
                env.pop();
                Ok(())
            }
            GStmtKind::While { cond, body } => {
                // Rust does not allow a jump to an outer loop from a loop condition.
                let mut cond_ctx = ctx.clone();
                cond_ctx.loop_depth = 0;
                let c = self.check_expr(cond, env, &cond_ctx)?;
                if c != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`while` condition must be `bool`",
                    ));
                }
                let mut loop_ctx = ctx.clone();
                loop_ctx.loop_depth += 1;
                let bty = self.check_block(body, env, &loop_ctx, false, Some(&GType::Unit))?;
                if body.tail.is_some() && bty != GType::Unit {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`while` loop body must evaluate to `()`",
                    ));
                }
                Ok(())
            }
            GStmtKind::Break => {
                if ctx.loop_depth == 0 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`break` cannot be used outside of a loop",
                    ));
                }
                Ok(())
            }
            GStmtKind::Continue => {
                if ctx.loop_depth == 0 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`continue` cannot be used outside of a loop",
                    ));
                }
                Ok(())
            }
            GStmtKind::Defer(_)
            | GStmtKind::Scope(_)
            | GStmtKind::Spawn { .. }
            | GStmtKind::Select { .. }
            | GStmtKind::Assert { .. }
            | GStmtKind::AssertEq { .. }
            | GStmtKind::Println(_) => self.check_conc_stmt(stmt, env, ctx),
        }
    }

    #[inline(never)]
    fn check_conc_stmt(&self, stmt: &GStmt, env: &mut ScopeEnv, ctx: &CheckCtx) -> GResult {
        match &stmt.kind {
            GStmtKind::Defer(body) => {
                let mut dctx = ctx.clone();
                dctx.loop_depth = 0;
                dctx.in_defer = true;
                let _ = self.check_block(body, env, &dctx, false, Some(&GType::Unit))?;
                Ok(())
            }
            GStmtKind::Scope(body) => {
                self.check_capability(stmt.line, Capability::Threads, "scope")?;
                let mut sctx = ctx.clone();
                sctx.scope_depth += 1;
                let bty = self.check_block(body, env, &sctx, false, Some(&GType::Unit))?;
                if body.tail.is_some() && bty != GType::Unit {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`scope` block must evaluate to `()`",
                    ));
                }
                Ok(())
            }
            GStmtKind::Spawn { body, .. } => {
                self.check_capability(stmt.line, Capability::Threads, "spawn")?;
                if ctx.scope_depth == 0 {
                    return Err(Diagnostic::new(
                        "E-CONC-001",
                        stmt.line,
                        "`spawn` is only allowed inside a `scope { ... }` block",
                    ));
                }
                let mut wctx = ctx.clone();
                wctx.loop_depth = 0;
                wctx.in_spawn = true;
                let mut outer_names = HashSet::new();
                for sc in &env.scopes {
                    for k in sc.keys() {
                        outer_names.insert(k.clone());
                    }
                }
                if let Some(mutated) = find_mutated_outer_var(body, &outer_names) {
                    return Err(Diagnostic::new(
                        "E-CONC-010",
                        stmt.line,
                        format!(
                            "`spawn` cannot mutate outer variable `{mutated}`; communicate via `Chan<T>` instead"
                        ),
                    ));
                }
                let _ = self.check_block(body, env, &wctx, false, Some(&GType::Unit))?;
                Ok(())
            }
            GStmtKind::Select { arms } => {
                self.check_capability(stmt.line, Capability::Threads, "select")?;
                if arms.is_empty() {
                    return Err(Diagnostic::new(
                        "E-CONC-004",
                        stmt.line,
                        "`select` must have at least one arm",
                    ));
                }
                let mut default_count = 0usize;
                let mut timeout_count = 0usize;
                for arm in arms {
                    match arm {
                        GSelectArm::Recv {
                            chan,
                            binding,
                            body,
                            line,
                        } => {
                            let cty = self.check_expr(chan, env, ctx)?;
                            let GType::Chan(elem) = cty else {
                                return Err(Diagnostic::new(
                                    "E-CONC-005",
                                    *line,
                                    format!("`select` recv expects `Chan<T>`, found `{cty:?}`"),
                                ));
                            };
                            env.push();
                            if let Some(b) = binding {
                                check_not_compiler_temp(b, *line)?;
                                env.insert(
                                    b.clone(),
                                    LocalVar {
                                        ty: GType::Option(elem),
                                        mutable: false,
                                        decl_line: 0,
                                    },
                                );
                            }
                            let _ = self.check_block(body, env, ctx, false, Some(&GType::Unit))?;
                            env.pop();
                        }
                        GSelectArm::Timeout { ms, body, line } => {
                            self.check_capability(*line, Capability::Clock, "select timeout")?;
                            timeout_count += 1;
                            if timeout_count > 1 {
                                return Err(Diagnostic::new(
                                    "E-CONC-008",
                                    *line,
                                    "`select` may have at most one `timeout` arm",
                                ));
                            }
                            let mty = self.check_expr_expected(ms, Some(&GType::U64), env, ctx)?;
                            if mty != GType::U64 {
                                return Err(Diagnostic::new(
                                    "E-CONC-006",
                                    *line,
                                    "`timeout(...)` duration must be `u64` milliseconds",
                                ));
                            }
                            let _ = self.check_block(body, env, ctx, false, Some(&GType::Unit))?;
                        }
                        GSelectArm::Default { body, line } => {
                            default_count += 1;
                            if default_count > 1 {
                                return Err(Diagnostic::new(
                                    "E-CONC-002",
                                    *line,
                                    "`select` may have at most one `default` arm",
                                ));
                            }
                            let _ = self.check_block(body, env, ctx, false, Some(&GType::Unit))?;
                        }
                    }
                }
                if default_count > 0 && timeout_count > 0 {
                    return Err(Diagnostic::new(
                        "E-CONC-003",
                        stmt.line,
                        "`select` cannot combine `default` and `timeout` arms",
                    ));
                }
                Ok(())
            }
            GStmtKind::Assert { cond } => {
                let cty = self.check_expr(cond, env, ctx)?;
                if cty != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        "`assert(...)` condition must be `bool`",
                    ));
                }
                Ok(())
            }
            GStmtKind::AssertEq { left, right } => {
                let (lt, rt) = if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                    let r = self.check_expr(right, env, ctx)?;
                    let l = self.check_expr_expected(left, Some(&r), env, ctx)?;
                    (l, r)
                } else {
                    let l = self.check_expr(left, env, ctx)?;
                    let r = self.check_expr_expected(right, Some(&l), env, ctx)?;
                    (l, r)
                };
                if lt != rt {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        stmt.line,
                        format!("`assert_eq` type mismatch: `{lt:?}` vs `{rt:?}`"),
                    ));
                }
                Ok(())
            }
            GStmtKind::Println(e) => {
                self.check_capability(stmt.line, Capability::Stdout, "println")?;
                let _ = self.check_expr(e, env, ctx)?;
                Ok(())
            }
            _ => unreachable!(),
        }
    }

    fn check_place_mutable(
        &self,
        expr: &GExpr,
        env: &ScopeEnv,
        ctx: &CheckCtx,
        line: usize,
    ) -> GResult {
        match &expr.kind {
            GExprKind::Var(vname) => {
                if let Some(v) = env.get(vname)
                    && !v.mutable
                {
                    return Err(self.diag_immutable_var(
                        line,
                        vname,
                        v.decl_line,
                        format!("cannot mutably borrow immutable variable `{vname}`"),
                    ));
                }
                Ok(())
            }
            GExprKind::SelfVal => {
                if ctx.self_mode == Some(SelfMode::Ref) {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        line,
                        "cannot mutably borrow `self` inside `&self` method",
                    ));
                }
                Ok(())
            }
            GExprKind::FieldAccess { base, .. } => self.check_place_mutable(base, env, ctx, line),
            _ => Ok(()),
        }
    }

    fn check_field_access_vis(
        &self,
        ty: &GType,
        field: &str,
        ctx: &CheckCtx,
        line: usize,
    ) -> GResult {
        if let GType::Named { name, .. } = ty
            && let Some((owner_mod, fvis)) = self.struct_field_vis.get(name)
            && ctx.current_mod.as_deref() != Some(owner_mod.as_str())
            && fvis.get(field) == Some(&false)
        {
            return Err(Diagnostic::new(
                "E-VIS-001",
                line,
                format!("field `{field}` of struct `{name}` is private"),
            ));
        }
        Ok(())
    }

    fn lookup_field_type(&self, ty: &GType, field: &str, line: usize) -> GResult<GType> {
        if let GType::Tuple(elems) = ty {
            let idx = field.parse::<usize>().map_err(|_| {
                Diagnostic::new("E-TYPE", line, format!("tuple has no field `{field}`"))
            })?;
            return elems.get(idx).cloned().ok_or_else(|| {
                Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("tuple index `{idx}` out of bounds (len {})", elems.len()),
                )
            });
        }
        let GType::Named { name, args } = ty else {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type `{ty:?}` has no field `{field}`"),
            ));
        };
        let Some(st) = self.structs.get(name) else {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type `{name}` has no field `{field}`"),
            ));
        };
        let subst: HashMap<String, GType> = st
            .type_params
            .iter()
            .zip(args.iter())
            .map(|(tp, a)| (tp.name.clone(), a.clone()))
            .collect();
        let Some((_, fty, _)) = st.fields.iter().find(|(n, _, _)| n == field) else {
            let known: Vec<&str> = st.fields.iter().map(|(n, _, _)| n.as_str()).collect();
            return Err(self.diag_unknown_field(line, name, field, &known));
        };
        Ok(fty.substitute(&subst, None))
    }

    fn check_expr(&self, expr: &GExpr, env: &mut ScopeEnv, ctx: &CheckCtx) -> GResult<GType> {
        self.check_expr_expected(expr, None, env, ctx)
    }

    fn check_expr_expected(
        &self,
        expr: &GExpr,
        expected: Option<&GType>,
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
    ) -> GResult<GType> {
        match &expr.kind {
            GExprKind::Int(v) => check_pos_int_lit(*v, expected, expr.line),
            GExprKind::TypedInt { ty, .. } => Ok(ty.clone()),
            GExprKind::Bool(_) => Ok(GType::Bool),
            GExprKind::Str(_) => Ok(GType::Str),
            GExprKind::Unit => Ok(GType::Unit),
            GExprKind::StringNew | GExprKind::StringFrom(_) => Ok(GType::String),
            GExprKind::BytesNew => Ok(GType::Bytes),
            GExprKind::SaturatingRangeCap { start, end, .. } => {
                let s = self.check_expr(start, env, ctx)?;
                let e = self.check_expr(end, env, ctx)?;
                if s != GType::U64 || e != GType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "range capacity bounds must be `u64`",
                    ));
                }
                Ok(GType::U64)
            }
            GExprKind::StdCall { module, func, args } => {
                self.check_std_call(expr.line, module, func, args, env, ctx)
            }
            GExprKind::WaitGroupNew => {
                self.check_capability(expr.line, Capability::Threads, "WaitGroup::new")?;
                Ok(GType::WaitGroup)
            }
            GExprKind::AtomicU64New(init) => {
                self.check_capability(expr.line, Capability::Threads, "AtomicU64::new")?;
                let ity = self.check_expr_expected(init, Some(&GType::U64), env, ctx)?;
                if ity != GType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`AtomicU64::new(init)` expects `u64`",
                    ));
                }
                Ok(GType::AtomicU64)
            }
            GExprKind::ChanNew(opt_t, cap) => {
                self.check_capability(expr.line, Capability::Threads, "Chan::new")?;
                let cty = self.check_expr_expected(cap, Some(&GType::U64), env, ctx)?;
                if cty != GType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`Chan::new(cap)` capacity must be `u64`",
                    ));
                }
                let elem = if let Some(t) = opt_t {
                    let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                    validate_gtype(
                        t,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    let sub = t.substitute(&HashMap::new(), ctx.self_ty.as_ref());
                    if sub.contains_str() {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "`Chan<T>` cannot hold borrowed `&str`; use `String`",
                        ));
                    }
                    sub
                } else if let Some(GType::Chan(e)) = expected {
                    (**e).clone()
                } else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer element type for `Chan::new`; add a type annotation or `Chan::<T>::new(...)`",
                    ));
                };
                Ok(GType::Chan(Box::new(elem)))
            }
            GExprKind::BytesWithCapacity(cap) => {
                let cty = self.check_expr_expected(cap, Some(&GType::U64), env, ctx)?;
                if cty != GType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`Bytes::with_capacity` expects `u64`",
                    ));
                }
                Ok(GType::Bytes)
            }
            GExprKind::VecNew(opt_t) => {
                let elem = if let Some(t) = opt_t {
                    let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                    validate_gtype(
                        t,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    t.substitute(&HashMap::new(), ctx.self_ty.as_ref())
                } else if let Some(GType::Vec(e)) = expected {
                    (**e).clone()
                } else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer element type for `Vec::new()`; add a type annotation or `Vec::<T>::new()`",
                    ));
                };
                Ok(GType::Vec(Box::new(elem)))
            }
            GExprKind::VecWithCapacity(opt_t, cap) => {
                let cty = self.check_expr_expected(cap, Some(&GType::U64), env, ctx)?;
                if cty != GType::U64 {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`Vec::with_capacity` expects `u64`",
                    ));
                }
                let elem = if let Some(t) = opt_t {
                    let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                    validate_gtype(
                        t,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    t.substitute(&HashMap::new(), ctx.self_ty.as_ref())
                } else if let Some(GType::Vec(e)) = expected {
                    (**e).clone()
                } else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer element type for `Vec::with_capacity`; add a type annotation or `Vec::<T>::with_capacity(...)`",
                    ));
                };
                Ok(GType::Vec(Box::new(elem)))
            }
            GExprKind::MapNew(opt_kv) => {
                let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                let (k, v) = if let Some((kt, vt)) = opt_kv {
                    validate_gtype(
                        kt,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    validate_gtype(
                        vt,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    if !is_ord_key(kt, &tp_refs, &self.refinements) {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!("`Map` key type `{kt:?}` does not satisfy `Ord`"),
                        ));
                    }
                    (
                        kt.substitute(&HashMap::new(), ctx.self_ty.as_ref()),
                        vt.substitute(&HashMap::new(), ctx.self_ty.as_ref()),
                    )
                } else if let Some(GType::Map(k, v)) = expected {
                    if !is_ord_key(k, &tp_refs, &self.refinements) {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!("`Map` key type `{k:?}` does not satisfy `Ord`"),
                        ));
                    }
                    ((**k).clone(), (**v).clone())
                } else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer key/value types for `Map::new()`; add a type annotation or `Map::<K, V>::new()`",
                    ));
                };
                Ok(GType::Map(Box::new(k), Box::new(v)))
            }
            GExprKind::SomeVal(inner) => {
                let exp_elem = match expected {
                    Some(GType::Option(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let inner_ty = self.check_expr_expected(inner, exp_elem, env, ctx)?;
                Ok(GType::Option(Box::new(inner_ty)))
            }
            GExprKind::NoneVal(opt_t) => {
                let elem = if let Some(t) = opt_t {
                    let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                    validate_gtype(
                        t,
                        expr.line,
                        &self.structs,
                        &self.enums, &self.refinements,
                        &tp_refs,
                        ctx.self_ty.is_some(),
                    )?;
                    t.substitute(&HashMap::new(), ctx.self_ty.as_ref())
                } else if let Some(GType::Option(e)) = expected {
                    (**e).clone()
                } else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer element type for `None`; add a type annotation or `None::<T>`",
                    ));
                };
                Ok(GType::Option(Box::new(elem)))
            }
            GExprKind::OkVal(inner) => {
                let Some(GType::Result(exp_ok, exp_err)) = expected else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer error type for `Ok(...)`; add a `Result<T, E>` type annotation or return type",
                    ));
                };
                let ok_ty = self.check_expr_expected(inner, Some(exp_ok.as_ref()), env, ctx)?;
                Ok(GType::Result(Box::new(ok_ty), exp_err.clone()))
            }
            GExprKind::ErrVal(inner) => {
                let Some(GType::Result(exp_ok, exp_err)) = expected else {
                    return Err(Diagnostic::new(
                        "E-GEN-002",
                        expr.line,
                        "cannot infer ok type for `Err(...)`; add a `Result<T, E>` type annotation or return type",
                    ));
                };
                let err_ty = self.check_expr_expected(inner, Some(exp_err.as_ref()), env, ctx)?;
                Ok(GType::Result(exp_ok.clone(), Box::new(err_ty)))
            }
            GExprKind::SelfVal => ctx.self_ty.clone().ok_or_else(|| {
                Diagnostic::new("E-TYPE", expr.line, "`self` used outside impl method")
            }),
            GExprKind::Var(name) => env
                .get(name)
                .map(|v| v.ty.clone())
                .ok_or_else(|| self.diag_undefined_var(expr.line, name, env)),
            GExprKind::FieldAccess { base, field } => {
                let bty = self.check_expr(base, env, ctx)?;
                self.check_field_access_vis(&bty, field, ctx, expr.line)?;
                self.lookup_field_type(&bty, field, expr.line)
            }
            GExprKind::UnaryNot(inner) => {
                let t = self.check_expr_expected(inner, Some(&GType::Bool), env, ctx)?;
                if t != GType::Bool {
                    return Err(Diagnostic::new("E-TYPE", expr.line, "`!` requires `bool`"));
                }
                Ok(GType::Bool)
            }
            GExprKind::UnaryNeg(inner) => {
                if let GExprKind::Int(v) = inner.kind {
                    return check_neg_int_lit(v, expected, expr.line);
                }
                let t = self.check_expr_expected(inner, expected, env, ctx)?;
                if !t.is_signed_int() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!(
                            "unary `-` requires signed integer (`i32` or `i64`), found `{t:?}`"
                        ),
                    ));
                }
                Ok(t)
            }
            GExprKind::Cast {
                expr: inner,
                target,
            } => {
                let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                validate_gtype(
                    target,
                    expr.line,
                    &self.structs,
                    &self.enums, &self.refinements,
                    &tp_refs,
                    ctx.self_ty.is_some(),
                )?;
                let target_ty = target.substitute(&HashMap::new(), ctx.self_ty.as_ref());
                let src_ty = self.check_expr(inner, env, ctx)?;
                if !src_ty.is_int() || !target_ty.is_int() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!(
                            "`as` cast only supports numeric integer types, found `{src_ty:?} as {target_ty:?}`"
                        ),
                    ));
                }
                Ok(target_ty)
            }
            GExprKind::BinOp { op, left, right } => match op {
                BinOp::And | BinOp::Or => {
                    let l = self.check_expr_expected(left, Some(&GType::Bool), env, ctx)?;
                    let r = self.check_expr_expected(right, Some(&GType::Bool), env, ctx)?;
                    if l != GType::Bool || r != GType::Bool {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "logical operators `&&` and `||` require `bool` operands",
                        ));
                    }
                    Ok(GType::Bool)
                }
                BinOp::Add
                | BinOp::Sub
                | BinOp::Mul
                | BinOp::Div
                | BinOp::Rem
                | BinOp::BitXor
                | BinOp::Shl
                | BinOp::Shr => {
                    if matches!(op, BinOp::Div | BinOp::Rem) && is_zero_literal(right) {
                        return Err(Diagnostic::new(
                            "E-ARITH-001",
                            right.line,
                            "division by a literal zero always fails; use `checked_div` or `checked_rem` if the divisor can be zero",
                        ));
                    }
                    let exp_int = expected.filter(|t| t.is_int());
                    let (l, r) = if exp_int.is_some() {
                        let l = self.check_expr_expected(left, exp_int, env, ctx)?;
                        let r = self.check_expr_expected(right, Some(&l), env, ctx)?;
                        (l, r)
                    } else if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                        let r = self.check_expr(right, env, ctx)?;
                        let l = self.check_expr_expected(left, Some(&r), env, ctx)?;
                        (l, r)
                    } else {
                        let l = self.check_expr(left, env, ctx)?;
                        let r = self.check_expr_expected(right, Some(&l), env, ctx)?;
                        (l, r)
                    };
                    if l != r {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "binary operator operands must have matching types",
                        ));
                    }
                    if !l.is_int() {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "arithmetic operators require integer operands",
                        ));
                    }
                    let width = if l == GType::I32 { 32 } else { 64 };
                    if matches!(op, BinOp::Shl | BinOp::Shr) && is_bad_shift(right, width) {
                        return Err(Diagnostic::new(
                            "E-ARITH-002",
                            right.line,
                            format!("shift amount must be from 0 to {}", width - 1),
                        ));
                    }
                    Ok(l)
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    let (l, r) = if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                        let r = self.check_expr(right, env, ctx)?;
                        let l = self.check_expr_expected(left, Some(&r), env, ctx)?;
                        (l, r)
                    } else {
                        let l = self.check_expr(left, env, ctx)?;
                        let r = self.check_expr_expected(right, Some(&l), env, ctx)?;
                        (l, r)
                    };
                    if l != r {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "binary operator operands must have matching types",
                        ));
                    }
                    let is_ord_refinement = matches!(
                        &l,
                        GType::Named { name, args }
                            if args.is_empty()
                                && self
                                    .refinements
                                    .get(name)
                                    .is_some_and(|rf| is_refinement_base_ord(&rf.base))
                    );
                    if !l.is_int() && !is_ord_refinement {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "ordering comparison requires integer or ordered refinement operands",
                        ));
                    }
                    Ok(GType::Bool)
                }
                BinOp::Eq | BinOp::Ne => {
                    let (l, r) = if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                        let r = self.check_expr(right, env, ctx)?;
                        let l = self.check_expr_expected(left, Some(&r), env, ctx)?;
                        (l, r)
                    } else {
                        let l = self.check_expr(left, env, ctx)?;
                        let r = self.check_expr_expected(right, Some(&l), env, ctx)?;
                        (l, r)
                    };
                    if l != r {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            "binary operator operands must have matching types",
                        ));
                    }
                    Ok(GType::Bool)
                }
            },
            GExprKind::Block(blk) => self.check_block(blk, env, ctx, false, expected),
            GExprKind::RefineCheck { ty_name, arg } => {
                let Some(rf) = self.refinements.get(ty_name).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown refinement type `{ty_name}`"),
                    ));
                };
                let aty = self.check_expr_expected(arg, Some(&rf.base), env, ctx)?;
                if aty != rf.base {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        arg.line,
                        format!(
                            "`{ty_name}::check` expects `{:?}`, found `{aty:?}`",
                            rf.base
                        ),
                    ));
                }
                Ok(GType::Option(Box::new(GType::Named {
                    name: ty_name.clone(),
                    args: Vec::new(),
                })))
            }
            GExprKind::RefineConstNew { ty_name, arg } => {
                let Some(rf) = self.refinements.get(ty_name).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown refinement type `{ty_name}`"),
                    ));
                };
                let aty = self.check_expr_expected(arg, Some(&rf.base), env, ctx)?;
                if aty != rf.base {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        arg.line,
                        format!(
                            "`{ty_name}::const_new` expects `{:?}`, found `{aty:?}`",
                            rf.base
                        ),
                    ));
                }
                check_refine_const_new(rf, arg, expr.line)?;
                Ok(GType::Named {
                    name: ty_name.clone(),
                    args: Vec::new(),
                })
            }
            GExprKind::EnumLit {
                enum_name,
                type_args,
                variant,
                payload,
            } => {
                if let Some(rf) = self.refinements.get(enum_name).copied() {
                    if !type_args.is_empty() {
                        return Err(Diagnostic::new(
                            "E-GEN-002",
                            expr.line,
                            format!("refinement type `{enum_name}` does not take type arguments"),
                        ));
                    }
                    let GEnumLitPayload::Tuple(arg_exprs) = payload else {
                        return Err(Diagnostic::new(
                            "E-REFINE-002",
                            expr.line,
                            format!(
                                "refinement constructor `{enum_name}::{variant}` must be called with `(...)`"
                            ),
                        ));
                    };
                    if arg_exprs.len() != 1 {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!(
                                "`{enum_name}::{variant}` expects 1 argument, got {}",
                                arg_exprs.len()
                            ),
                        ));
                    }
                    let aexpr = &arg_exprs[0];
                    let aty = self.check_expr_expected(aexpr, Some(&rf.base), env, ctx)?;
                    if aty != rf.base {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            aexpr.line,
                            format!(
                                "`{enum_name}::{variant}` expects `{:?}`, found `{aty:?}`",
                                rf.base
                            ),
                        ));
                    }
                    match variant.as_str() {
                        "check" => {
                            return Ok(GType::Option(Box::new(GType::Named {
                                name: enum_name.clone(),
                                args: Vec::new(),
                            })));
                        }
                        "const_new" => {
                            check_refine_const_new(rf, aexpr, expr.line)?;
                            return Ok(GType::Named {
                                name: enum_name.clone(),
                                args: Vec::new(),
                            });
                        }
                        other => {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                format!(
                                    "unknown refinement constructor `{enum_name}::{other}`; expected `check` or `const_new`"
                                ),
                            ));
                        }
                    }
                }
                let Some(en) = self.enums.get(enum_name).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown enum `{enum_name}`"),
                    ));
                };
                let Some(vdef) = en.variants.iter().find(|v| v.name == *variant) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown variant `{enum_name}::{variant}`"),
                    ));
                };
                let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                let mut bindings: HashMap<String, GType> = HashMap::new();
                if !type_args.is_empty() {
                    if type_args.len() != en.type_params.len() {
                        return Err(Diagnostic::new(
                            "E-GEN-002",
                            expr.line,
                            format!(
                                "enum `{enum_name}` expects {} type argument(s), got {}",
                                en.type_params.len(),
                                type_args.len()
                            ),
                        ));
                    }
                    for (tp, ta) in en.type_params.iter().zip(type_args.iter()) {
                        validate_gtype(
                            ta,
                            expr.line,
                            &self.structs,
                            &self.enums, &self.refinements,
                            &tp_refs,
                            ctx.self_ty.is_some(),
                        )?;
                        bindings.insert(
                            tp.name.clone(),
                            ta.substitute(&HashMap::new(), ctx.self_ty.as_ref()),
                        );
                    }
                } else if let Some(GType::Named {
                    name: exp_name,
                    args: exp_args,
                }) = expected
                    && exp_name == enum_name
                    && exp_args.len() == en.type_params.len()
                {
                    for (tp, ea) in en.type_params.iter().zip(exp_args.iter()) {
                        bindings.insert(tp.name.clone(), ea.clone());
                    }
                }
                let en_tp_set: HashSet<&str> =
                    en.type_params.iter().map(|p| p.name.as_str()).collect();
                match (&vdef.kind, payload) {
                    (GVariantKind::Unit, GEnumLitPayload::Unit) => {}
                    (GVariantKind::Tuple(expected_tys), GEnumLitPayload::Tuple(arg_exprs)) => {
                        if arg_exprs.len() != expected_tys.len() {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                format!(
                                    "variant `{enum_name}::{variant}` expects {} field(s), got {}",
                                    expected_tys.len(),
                                    arg_exprs.len()
                                ),
                            ));
                        }
                        for (aexpr, ety) in arg_exprs.iter().zip(expected_tys.iter()) {
                            let cand = ety.substitute(&bindings, None);
                            let mut unresolved = HashSet::new();
                            cand.collect_type_params(&en_tp_set, &mut unresolved);
                            let exp_arg = if unresolved.is_empty() {
                                Some(cand)
                            } else {
                                None
                            };
                            let aty =
                                self.check_expr_expected(aexpr, exp_arg.as_ref(), env, ctx)?;
                            unify_type(ety, &aty, &en.type_params, &mut bindings, aexpr.line)?;
                        }
                    }
                    (GVariantKind::Struct(vfields), GEnumLitPayload::Struct(lfields)) => {
                        if lfields.len() != vfields.len() {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                expr.line,
                                format!(
                                    "variant `{enum_name}::{variant}` expects {} field(s), got {}",
                                    vfields.len(),
                                    lfields.len()
                                ),
                            ));
                        }
                        let mut seen_fields = HashSet::new();
                        for (fname, fexpr) in lfields {
                            if !seen_fields.insert(fname.as_str()) {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    fexpr.line,
                                    format!(
                                        "duplicate field `{fname}` in `{enum_name}::{variant}`"
                                    ),
                                ));
                            }
                            let Some((_, ety, _)) = vfields.iter().find(|(n, _, _)| n == fname)
                            else {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    fexpr.line,
                                    format!(
                                        "unknown field `{fname}` on variant `{enum_name}::{variant}`"
                                    ),
                                ));
                            };
                            let cand = ety.substitute(&bindings, None);
                            let mut unresolved = HashSet::new();
                            cand.collect_type_params(&en_tp_set, &mut unresolved);
                            let exp_arg = if unresolved.is_empty() {
                                Some(cand)
                            } else {
                                None
                            };
                            let aty =
                                self.check_expr_expected(fexpr, exp_arg.as_ref(), env, ctx)?;
                            unify_type(ety, &aty, &en.type_params, &mut bindings, fexpr.line)?;
                        }
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            expr.line,
                            format!(
                                "variant `{enum_name}::{variant}` constructor form does not match its declaration"
                            ),
                        ));
                    }
                }
                let mut resolved_args = Vec::with_capacity(en.type_params.len());
                for tp in &en.type_params {
                    let Some(val) = bindings.get(&tp.name) else {
                        return Err(Diagnostic::new(
                            "E-GEN-002",
                            expr.line,
                            format!(
                                "cannot infer type argument `{}` for enum `{enum_name}`; add a type annotation or `{enum_name}::<...>::{variant}`",
                                tp.name
                            ),
                        ));
                    };
                    resolved_args.push(val.clone());
                }
                self.check_enum_bounds(enum_name, &resolved_args, &ctx.bounds, expr.line)?;
                Ok(GType::Named {
                    name: enum_name.clone(),
                    args: resolved_args,
                })
            }
            GExprKind::Match { scrutinee, arms } => {
                self.check_match_expr(scrutinee, arms, expected, env, ctx, expr.line)
            }
            GExprKind::Tuple(elems) => {
                let mut out = Vec::with_capacity(elems.len());
                for e in elems {
                    out.push(self.check_expr(e, env, ctx)?);
                }
                Ok(GType::Tuple(out))
            }
            GExprKind::StructLit {
                name,
                type_args,
                fields,
            } => {
                if self.refinements.contains_key(name) {
                    return Err(Diagnostic::new(
                        "E-REFINE-002",
                        expr.line,
                        format!(
                            "refinement type `{name}` cannot be constructed directly; use `{name}::check(...)` or `{name}::const_new(...)`"
                        ),
                    ));
                }
                let Some(st) = self.structs.get(name).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!("unknown struct `{name}`"),
                    ));
                };
                if fields.len() != st.fields.len() {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        format!(
                            "struct `{name}` expects {} field(s), got {}",
                            st.fields.len(),
                            fields.len()
                        ),
                    ));
                }
                let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
                let mut bindings: HashMap<String, GType> = HashMap::new();
                if !type_args.is_empty() {
                    if type_args.len() != st.type_params.len() {
                        return Err(Diagnostic::new(
                            "E-GEN-002",
                            expr.line,
                            format!(
                                "struct `{name}` expects {} type argument(s), got {}",
                                st.type_params.len(),
                                type_args.len()
                            ),
                        ));
                    }
                    for (tp, ta) in st.type_params.iter().zip(type_args.iter()) {
                        validate_gtype(
                            ta,
                            expr.line,
                            &self.structs,
                            &self.enums, &self.refinements,
                            &tp_refs,
                            ctx.self_ty.is_some(),
                        )?;
                        bindings.insert(
                            tp.name.clone(),
                            ta.substitute(&HashMap::new(), ctx.self_ty.as_ref()),
                        );
                    }
                }
                let st_tp_set: HashSet<&str> =
                    st.type_params.iter().map(|p| p.name.as_str()).collect();
                let mut seen_fields = HashSet::new();
                for (fname, fexpr) in fields {
                    if !seen_fields.insert(fname.as_str()) {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            fexpr.line,
                            format!("duplicate field `{fname}` in `{name}` literal"),
                        ));
                    }
                    if let Some((owner_mod, fvis)) = self.struct_field_vis.get(name)
                        && ctx.current_mod.as_deref() != Some(owner_mod.as_str())
                        && fvis.get(fname) == Some(&false)
                    {
                        return Err(Diagnostic::new(
                            "E-VIS-001",
                            fexpr.line,
                            format!("field `{fname}` of struct `{name}` is private"),
                        ));
                    }
                    let Some((_, expected_fty, _)) = st.fields.iter().find(|(n, _, _)| n == fname)
                    else {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            fexpr.line,
                            format!("unknown field `{fname}` on struct `{name}`"),
                        ));
                    };
                    let cand_fty = expected_fty.substitute(&bindings, None);
                    let mut unresolved = HashSet::new();
                    cand_fty.collect_type_params(&st_tp_set, &mut unresolved);
                    let exp_field = if unresolved.is_empty() {
                        Some(cand_fty)
                    } else {
                        None
                    };
                    let actual_fty =
                        self.check_expr_expected(fexpr, exp_field.as_ref(), env, ctx)?;
                    unify_type(
                        expected_fty,
                        &actual_fty,
                        &st.type_params,
                        &mut bindings,
                        fexpr.line,
                    )?;
                }
                let mut resolved_args = Vec::with_capacity(st.type_params.len());
                for tp in &st.type_params {
                    let Some(val) = bindings.get(&tp.name) else {
                        return Err(Diagnostic::new(
                            "E-GEN-002",
                            expr.line,
                            format!(
                                "cannot infer type argument `{}` for struct `{name}`",
                                tp.name
                            ),
                        ));
                    };
                    resolved_args.push(val.clone());
                }
                // Enforce struct type-parameter bounds and no-&str rule!
                self.check_struct_bounds(name, &resolved_args, &ctx.bounds, expr.line)?;
                Ok(GType::Named {
                    name: name.clone(),
                    args: resolved_args,
                })
            }
            GExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                let Some(func) = self.fns.get(callee).copied() else {
                    return Err(self.diag_unknown_fn(expr.line, callee));
                };
                if let Some(span) = self.span_for_line(expr.line)
                    && let Some(vis) = &span.visible_fns
                    && !vis.contains(callee)
                {
                    return Err(Diagnostic::new(
                        "E-VIS-001",
                        expr.line,
                        format!(
                            "function `{callee}` is not declared or imported in module `{}`",
                            span.mod_id
                        ),
                    ));
                }
                let (resolved_args, subst) =
                    self.resolve_call_type_args(func, type_args, args, env, ctx, expr.line)?;
                let func_bounds = merge_bounds(&func.type_params, &func.where_preds);
                for (tp, concrete_or_param) in func.type_params.iter().zip(resolved_args.iter()) {
                    if let Some(req_traits) = func_bounds.get(&tp.name) {
                        for tr_name in req_traits {
                            self.check_bound_holds(
                                concrete_or_param,
                                tr_name,
                                &ctx.bounds,
                                expr.line,
                                0,
                            )?;
                        }
                    }
                }
                Ok(func.ret.substitute(&subst, None))
            }
            GExprKind::MethodCall {
                recv, method, args, ..
            } => {
                let recv_ty = self.check_expr(recv, env, ctx)?;
                if let Some((ret_ty, _)) =
                    self.check_builtin_method(recv, &recv_ty, method, args, env, ctx, expr.line)?
                {
                    return Ok(ret_ty);
                }
                let (_, sig) = self.resolve_method_sig(&recv_ty, method, &ctx.bounds, expr.line)?;
                if args.len() != sig.params.len() {
                    return Err(Diagnostic::new(
                        "E-TRAIT-003",
                        expr.line,
                        format!(
                            "method `{method}` expects {} argument(s), got {}",
                            sig.params.len(),
                            args.len()
                        ),
                    ));
                }
                let empty = HashMap::new();
                for (arg, (_, pty)) in args.iter().zip(&sig.params) {
                    let expected_arg = pty.substitute(&empty, Some(&recv_ty));
                    let actual = self.check_expr_expected(arg, Some(&expected_arg), env, ctx)?;
                    if actual != expected_arg {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            arg.line,
                            format!(
                                "method `{method}` argument mismatch: expected `{expected_arg:?}`, found `{actual:?}`"
                            ),
                        ));
                    }
                }
                if sig.self_mode == SelfMode::MutRef {
                    if let Some(kind) = ctx.pure_expr {
                        let code = match kind {
                            PureExprKind::Refinement => "E-REFINE-002",
                            PureExprKind::Contract => "E-CONTRACT-002",
                        };
                        return Err(Diagnostic::new(
                            code,
                            expr.line,
                            format!(
                                "mutating method `{method}` is not allowed inside a pure predicate/contract"
                            ),
                        ));
                    }
                    self.check_place_mutable(recv, env, ctx, expr.line)?;
                }
                Ok(sig.ret.substitute(&empty, Some(&recv_ty)))
            }
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.check_expr(cond, env, ctx)?;
                if c != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`if` condition must be `bool`",
                    ));
                }
                let t = self.check_block(then_branch, env, ctx, false, expected)?;
                let Some(eb) = else_branch else {
                    return Ok(GType::Unit);
                };
                let e = self.check_block(eb, env, ctx, false, expected)?;
                let then_ret = gblock_always_returns(then_branch);
                let else_ret = gblock_always_returns(eb);
                if !then_ret && !else_ret && t != e {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        expr.line,
                        "`if` and `else` branches must have the same type",
                    ));
                }
                if then_ret && !else_ret { Ok(e) } else { Ok(t) }
            }
        }
    }

    fn refinement_method_sig(
        &self,
        recv_ty: &GType,
        method: &str,
    ) -> Option<(bool, Vec<GType>, GType, BuiltinMethod)> {
        let GType::Named { name, args } = recv_ty else {
            return None;
        };
        if !args.is_empty() {
            return None;
        }
        let rf = self.refinements.get(name)?;
        match method {
            "get" => {
                let bm = if is_refinement_base_copy(&rf.base) {
                    BuiltinMethod::RefineGet
                } else {
                    BuiltinMethod::RefineGetClone
                };
                Some((false, vec![], rf.base.clone(), bm))
            }
            "into_inner" => Some((false, vec![], rf.base.clone(), BuiltinMethod::RefineIntoInner)),
            "as_str" if rf.base == GType::String => {
                Some((false, vec![], GType::Str, BuiltinMethod::RefineAsStr))
            }
            "len" if matches!(rf.base, GType::String | GType::Bytes | GType::Vec(_)) => {
                Some((false, vec![], GType::U64, BuiltinMethod::RefineLen))
            }
            "is_empty" if matches!(rf.base, GType::String | GType::Bytes | GType::Vec(_)) => {
                Some((false, vec![], GType::Bool, BuiltinMethod::RefineIsEmpty))
            }
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_builtin_method(
        &self,
        recv: &GExpr,
        recv_ty: &GType,
        method: &str,
        args: &[GExpr],
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
        line: usize,
    ) -> GResult<Option<(GType, BuiltinMethod)>> {
        let Some((needs_mut, expected_args, ret_ty, bm)) = self
            .refinement_method_sig(recv_ty, method)
            .or_else(|| builtin_method_sig(recv_ty, method))
        else {
            return Ok(None);
        };
        match recv_ty {
            GType::Chan(_) => {
                self.check_capability(line, Capability::Threads, &format!("Chan::{method}"))?;
            }
            GType::WaitGroup => {
                self.check_capability(line, Capability::Threads, &format!("WaitGroup::{method}"))?;
            }
            GType::AtomicU64 => {
                self.check_capability(line, Capability::Threads, &format!("AtomicU64::{method}"))?;
            }
            _ => {}
        }
        if args.len() != expected_args.len() {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!(
                    "method `{method}` expects {} argument(s), got {}",
                    expected_args.len(),
                    args.len()
                ),
            ));
        }
        if needs_mut {
            self.check_place_mutable(recv, env, ctx, line)?;
        }
        let accepts_str_or_string = matches!(
            bm,
            BuiltinMethod::StrContains
                | BuiltinMethod::StrStartsWith
                | BuiltinMethod::StrEndsWith
                | BuiltinMethod::StrEqIgnoreAsciiCase
                | BuiltinMethod::StringPushStr
                | BuiltinMethod::BytesExtendStr
        );
        for (arg, exp) in args.iter().zip(expected_args.iter()) {
            let actual = self.check_expr_expected(arg, Some(exp), env, ctx)?;
            let str_compat = accepts_str_or_string && *exp == GType::Str && actual == GType::String;
            if actual != *exp && !str_compat {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    arg.line,
                    format!(
                        "method `{method}` argument mismatch: expected `{exp:?}`, found `{actual:?}`"
                    ),
                ));
            }
        }
        Ok(Some((ret_ty, bm)))
    }

    #[allow(clippy::too_many_arguments)]
    fn check_match_expr(
        &self,
        scrutinee: &GExpr,
        arms: &[GMatchArm],
        expected: Option<&GType>,
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
        line: usize,
    ) -> GResult<GType> {
        if arms.is_empty() {
            return Err(Diagnostic::new(
                "E-MATCH-001",
                line,
                "`match` expression must have at least one arm",
            ));
        }
        let scrut_ty = self.check_expr(scrutinee, env, ctx)?;
        let matching_borrowed_self =
            matches!(scrutinee.kind, GExprKind::SelfVal) && ctx.self_mode == Some(SelfMode::Ref);

        let mut covered_all = false;
        let mut covered_variants: HashSet<String> = HashSet::new();
        let mut covered_variant_bools: HashMap<String, [bool; 2]> = HashMap::new();
        let mut covered_variant_ints: HashMap<String, HashSet<i128>> = HashMap::new();
        let mut covered_bools = [false; 2];
        let mut covered_ints: HashSet<i128> = HashSet::new();
        let mut covered_some = false;
        let mut covered_some_bools = [false; 2];
        let mut covered_some_ints: HashSet<i128> = HashSet::new();
        let mut covered_some_variants: HashSet<String> = HashSet::new();
        let mut covered_none = false;
        let mut covered_ok = false;
        let mut covered_ok_bools = [false; 2];
        let mut covered_err = false;
        let mut covered_err_bools = [false; 2];

        let mut arm_ty: Option<GType> = expected.cloned();
        let mut first_non_div_ty: Option<GType> = None;

        for arm in arms {
            if covered_all {
                return Err(Diagnostic::new(
                    "E-MATCH-002",
                    arm.line,
                    "unreachable match arm",
                ));
            }
            env.push();
            let mut bound_in_pat = HashSet::new();
            let irrefutable = self.check_pattern(
                &arm.pattern,
                &scrut_ty,
                env,
                &mut bound_in_pat,
                matching_borrowed_self,
                arm.line,
            )?;
            match &arm.pattern {
                GPattern::Wildcard | GPattern::Binding(_) => {
                    covered_all = true;
                }
                GPattern::Bool(b) => {
                    let idx = usize::from(*b);
                    if covered_bools[idx] {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            format!("duplicate match arm for `{b}`"),
                        ));
                    }
                    covered_bools[idx] = true;
                    if covered_bools[0] && covered_bools[1] {
                        covered_all = true;
                    }
                }
                GPattern::Int {
                    negative, value, ..
                } => {
                    let v = signed_lit_i128(*negative, *value);
                    if !covered_ints.insert(v) {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            format!("duplicate match arm for integer literal `{v}`"),
                        ));
                    }
                }
                GPattern::None => {
                    if covered_none {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            "duplicate match arm for `None`",
                        ));
                    }
                    covered_none = true;
                    if covered_some && covered_none {
                        covered_all = true;
                    }
                }
                GPattern::Some(inner) => {
                    if covered_some {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            "unreachable match arm for `Some(...)`",
                        ));
                    }
                    if self.pattern_is_irrefutable(inner) {
                        covered_some = true;
                    } else if let GPattern::Bool(b) = inner.as_ref() {
                        let idx = usize::from(*b);
                        if covered_some_bools[idx] {
                            env.pop();
                            return Err(Diagnostic::new(
                                "E-MATCH-002",
                                arm.line,
                                format!("duplicate match arm for `Some({b})`"),
                            ));
                        }
                        covered_some_bools[idx] = true;
                        if covered_some_bools[0] && covered_some_bools[1] {
                            covered_some = true;
                        }
                    } else if let GPattern::Int {
                        negative, value, ..
                    } = inner.as_ref()
                    {
                        let v = signed_lit_i128(*negative, *value);
                        if !covered_some_ints.insert(v) {
                            env.pop();
                            return Err(Diagnostic::new(
                                "E-MATCH-002",
                                arm.line,
                                format!("duplicate match arm for `Some({v})`"),
                            ));
                        }
                    } else if let GPattern::Enum {
                        enum_name,
                        variant,
                        payload,
                    } = inner.as_ref()
                        && self.payload_is_irrefutable(payload)
                    {
                        if !covered_some_variants.insert(variant.clone()) {
                            env.pop();
                            return Err(Diagnostic::new(
                                "E-MATCH-002",
                                arm.line,
                                format!("duplicate match arm for `Some({enum_name}::{variant})`"),
                            ));
                        }
                        if let Some(en) = self.enums.get(enum_name)
                            && en
                                .variants
                                .iter()
                                .all(|v| covered_some_variants.contains(&v.name))
                        {
                            covered_some = true;
                        }
                    }
                    if covered_some && covered_none {
                        covered_all = true;
                    }
                }
                GPattern::Ok(inner) => {
                    if covered_ok {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            "unreachable match arm for `Ok(...)`",
                        ));
                    }
                    if self.pattern_is_irrefutable(inner) {
                        covered_ok = true;
                    } else if let GPattern::Bool(b) = inner.as_ref() {
                        let idx = usize::from(*b);
                        if covered_ok_bools[idx] {
                            env.pop();
                            return Err(Diagnostic::new(
                                "E-MATCH-002",
                                arm.line,
                                format!("duplicate match arm for `Ok({b})`"),
                            ));
                        }
                        covered_ok_bools[idx] = true;
                        if covered_ok_bools[0] && covered_ok_bools[1] {
                            covered_ok = true;
                        }
                    }
                    if covered_ok && covered_err {
                        covered_all = true;
                    }
                }
                GPattern::Err(inner) => {
                    if covered_err {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            "unreachable match arm for `Err(...)`",
                        ));
                    }
                    if self.pattern_is_irrefutable(inner) {
                        covered_err = true;
                    } else if let GPattern::Bool(b) = inner.as_ref() {
                        let idx = usize::from(*b);
                        if covered_err_bools[idx] {
                            env.pop();
                            return Err(Diagnostic::new(
                                "E-MATCH-002",
                                arm.line,
                                format!("duplicate match arm for `Err({b})`"),
                            ));
                        }
                        covered_err_bools[idx] = true;
                        if covered_err_bools[0] && covered_err_bools[1] {
                            covered_err = true;
                        }
                    }
                    if covered_ok && covered_err {
                        covered_all = true;
                    }
                }
                GPattern::Enum {
                    enum_name,
                    variant,
                    payload,
                } => {
                    if covered_variants.contains(variant) {
                        env.pop();
                        return Err(Diagnostic::new(
                            "E-MATCH-002",
                            arm.line,
                            format!("unreachable match arm for `{enum_name}::{variant}`"),
                        ));
                    }
                    let mut variant_now_covered = self.payload_is_irrefutable(payload);
                    if !variant_now_covered
                        && let GPatPayload::Tuple(ps) = payload
                        && ps.len() == 1
                    {
                        match &ps[0] {
                            GPattern::Bool(b) => {
                                let entry = covered_variant_bools
                                    .entry(variant.clone())
                                    .or_insert([false; 2]);
                                let idx = usize::from(*b);
                                if entry[idx] {
                                    env.pop();
                                    return Err(Diagnostic::new(
                                        "E-MATCH-002",
                                        arm.line,
                                        format!(
                                            "duplicate match arm for `{enum_name}::{variant}({b})`"
                                        ),
                                    ));
                                }
                                entry[idx] = true;
                                if entry[0] && entry[1] {
                                    variant_now_covered = true;
                                }
                            }
                            GPattern::Int {
                                negative, value, ..
                            } => {
                                let v = signed_lit_i128(*negative, *value);
                                let set = covered_variant_ints.entry(variant.clone()).or_default();
                                if !set.insert(v) {
                                    env.pop();
                                    return Err(Diagnostic::new(
                                        "E-MATCH-002",
                                        arm.line,
                                        format!(
                                            "duplicate match arm for `{enum_name}::{variant}({v})`"
                                        ),
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                    if variant_now_covered {
                        covered_variants.insert(variant.clone());
                        if let Some(en) = self.enums.get(enum_name)
                            && en
                                .variants
                                .iter()
                                .all(|v| covered_variants.contains(&v.name))
                        {
                            covered_all = true;
                        }
                    }
                }
            }
            if irrefutable {
                covered_all = true;
            }
            let body_ty = self.check_expr_expected(&arm.body, arm_ty.as_ref(), env, ctx)?;
            let diverges = gexpr_diverges(&arm.body);
            env.pop();
            if !diverges {
                if let Some(prev) = &first_non_div_ty {
                    if *prev != body_ty {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            arm.line,
                            format!(
                                "match arm type mismatch: expected `{prev:?}`, found `{body_ty:?}`"
                            ),
                        ));
                    }
                } else {
                    first_non_div_ty = Some(body_ty.clone());
                    if arm_ty.is_none() {
                        arm_ty = Some(body_ty);
                    }
                }
            }
        }

        if !covered_all {
            match &scrut_ty {
                GType::Bool => {
                    return Err(Diagnostic::new(
                        "E-MATCH-001",
                        line,
                        "non-exhaustive `match` on `bool`: missing `true` or `false` arm",
                    ));
                }
                GType::Option(_) => {
                    return Err(Diagnostic::new(
                        "E-MATCH-001",
                        line,
                        "non-exhaustive `match` on `Option`: missing `Some(_)` or `None` arm",
                    ));
                }
                GType::Result(_, _) => {
                    return Err(Diagnostic::new(
                        "E-MATCH-001",
                        line,
                        "non-exhaustive `match` on `Result`: missing `Ok(_)` or `Err(_)` arm",
                    ));
                }
                GType::Named { name, .. } if self.enums.contains_key(name) => {
                    let en = self.enums[name];
                    let missing: Vec<&str> = en
                        .variants
                        .iter()
                        .filter(|v| !covered_variants.contains(&v.name))
                        .map(|v| v.name.as_str())
                        .collect();
                    return Err(Diagnostic::new(
                        "E-MATCH-001",
                        line,
                        format!(
                            "non-exhaustive `match` on enum `{name}`: missing variant(s) {}",
                            missing.join(", ")
                        ),
                    ));
                }
                _ => {
                    return Err(Diagnostic::new(
                        "E-MATCH-001",
                        line,
                        format!("non-exhaustive `match` on `{scrut_ty:?}`: add a wildcard `_` arm"),
                    ));
                }
            }
        }

        Ok(first_non_div_ty
            .or_else(|| expected.cloned())
            .unwrap_or(GType::Unit))
    }

    fn payload_is_irrefutable(&self, payload: &GPatPayload) -> bool {
        match payload {
            GPatPayload::Unit => true,
            GPatPayload::Tuple(ps) => ps.iter().all(|p| self.pattern_is_irrefutable(p)),
            GPatPayload::Struct(fs) => fs.iter().all(|(_, p)| self.pattern_is_irrefutable(p)),
        }
    }

    fn pattern_is_irrefutable(&self, pat: &GPattern) -> bool {
        match pat {
            GPattern::Wildcard | GPattern::Binding(_) => true,
            GPattern::Enum {
                enum_name, payload, ..
            } => {
                self.enums
                    .get(enum_name)
                    .is_some_and(|en| en.variants.len() == 1)
                    && match payload {
                        GPatPayload::Unit => true,
                        GPatPayload::Tuple(ps) => ps.iter().all(|p| self.pattern_is_irrefutable(p)),
                        GPatPayload::Struct(fs) => {
                            fs.iter().all(|(_, p)| self.pattern_is_irrefutable(p))
                        }
                    }
            }
            _ => false,
        }
    }

    fn is_copy_type(&self, ty: &GType) -> bool {
        match ty {
            GType::Unit | GType::U64 | GType::I32 | GType::I64 | GType::Bool | GType::Str => true,
            GType::Tuple(elems) => elems.iter().all(|e| self.is_copy_type(e)),
            GType::Option(inner) => self.is_copy_type(inner),
            GType::Result(o, e) => self.is_copy_type(o) && self.is_copy_type(e),
            GType::Named { name, args } => {
                (args.is_empty()
                    && self
                        .refinements
                        .get(name)
                        .is_some_and(|rf| is_refinement_base_copy(&rf.base)))
                    || self.enums.get(name).is_some_and(|en| {
                        en.variants
                            .iter()
                            .all(|v| matches!(v.kind, GVariantKind::Unit))
                    })
            }
            _ => false,
        }
    }

    fn check_pattern(
        &self,
        pat: &GPattern,
        ty: &GType,
        env: &mut ScopeEnv,
        bound_in_pat: &mut HashSet<String>,
        from_borrowed_self: bool,
        line: usize,
    ) -> GResult<bool> {
        match pat {
            GPattern::Wildcard => Ok(true),
            GPattern::Binding(name) => {
                check_not_compiler_temp(name, line)?;
                if !bound_in_pat.insert(name.clone()) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("duplicate identifier `{name}` bound in the same match pattern"),
                    ));
                }
                if from_borrowed_self && !self.is_copy_type(ty) {
                    return Err(Diagnostic::new(
                        "E-CAPTURE-001",
                        line,
                        format!(
                            "cannot move non-Copy binding `{name}` of type `{ty:?}` out of `&self`"
                        ),
                    ));
                }
                env.insert(
                    name.clone(),
                    LocalVar {
                        ty: ty.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
                Ok(true)
            }
            GPattern::Bool(_) => {
                if *ty != GType::Bool {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("boolean pattern cannot match `{ty:?}`"),
                    ));
                }
                Ok(false)
            }
            GPattern::Int {
                negative, value, ..
            } => {
                if *negative {
                    let _ = check_neg_int_lit(*value, Some(ty), line)?;
                } else {
                    if !ty.is_int() {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            line,
                            format!("integer pattern cannot match `{ty:?}`"),
                        ));
                    }
                    let _ = check_pos_int_lit(*value, Some(ty), line)?;
                }
                Ok(false)
            }
            GPattern::None => {
                if !matches!(ty, GType::Option(_)) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("`None` pattern cannot match `{ty:?}`"),
                    ));
                }
                Ok(false)
            }
            GPattern::Some(inner) => {
                let GType::Option(elem) = ty else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("`Some(...)` pattern cannot match `{ty:?}`"),
                    ));
                };
                self.check_pattern(inner, elem, env, bound_in_pat, from_borrowed_self, line)?;
                Ok(false)
            }
            GPattern::Ok(inner) => {
                let GType::Result(ok_ty, _) = ty else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("`Ok(...)` pattern cannot match `{ty:?}`"),
                    ));
                };
                self.check_pattern(inner, ok_ty, env, bound_in_pat, from_borrowed_self, line)?;
                Ok(false)
            }
            GPattern::Err(inner) => {
                let GType::Result(_, err_ty) = ty else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("`Err(...)` pattern cannot match `{ty:?}`"),
                    ));
                };
                self.check_pattern(inner, err_ty, env, bound_in_pat, from_borrowed_self, line)?;
                Ok(false)
            }
            GPattern::Enum {
                enum_name,
                variant,
                payload,
            } => {
                let GType::Named {
                    name: ty_name,
                    args: ty_args,
                } = ty
                else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("enum pattern `{enum_name}::{variant}` cannot match `{ty:?}`"),
                    ));
                };
                if ty_name != enum_name {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("enum pattern `{enum_name}::{variant}` does not match `{ty_name}`"),
                    ));
                }
                let Some(en) = self.enums.get(enum_name).copied() else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("unknown enum `{enum_name}`"),
                    ));
                };
                let Some(vdef) = en.variants.iter().find(|v| v.name == *variant) else {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("unknown variant `{enum_name}::{variant}`"),
                    ));
                };
                let subst: HashMap<String, GType> = en
                    .type_params
                    .iter()
                    .zip(ty_args.iter())
                    .map(|(tp, a)| (tp.name.clone(), a.clone()))
                    .collect();
                let mut payload_irref = true;
                match (&vdef.kind, payload) {
                    (GVariantKind::Unit, GPatPayload::Unit) => {}
                    (GVariantKind::Tuple(vtys), GPatPayload::Tuple(pats)) => {
                        if vtys.len() != pats.len() {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                line,
                                format!(
                                    "variant `{enum_name}::{variant}` has {} field(s), pattern has {}",
                                    vtys.len(),
                                    pats.len()
                                ),
                            ));
                        }
                        for (p, vt) in pats.iter().zip(vtys.iter()) {
                            let ft = vt.substitute(&subst, None);
                            payload_irref &= self.check_pattern(
                                p,
                                &ft,
                                env,
                                bound_in_pat,
                                from_borrowed_self,
                                line,
                            )?;
                        }
                    }
                    (GVariantKind::Struct(vfields), GPatPayload::Struct(pfields)) => {
                        if vfields.len() != pfields.len() {
                            return Err(Diagnostic::new(
                                "E-TYPE",
                                line,
                                format!(
                                    "variant `{enum_name}::{variant}` has {} field(s), pattern has {}",
                                    vfields.len(),
                                    pfields.len()
                                ),
                            ));
                        }
                        let mut seen = HashSet::new();
                        for (fname, fpat) in pfields {
                            if !seen.insert(fname.as_str()) {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    line,
                                    format!(
                                        "duplicate field `{fname}` in `{enum_name}::{variant}` pattern"
                                    ),
                                ));
                            }
                            let Some((_, vt, _)) = vfields.iter().find(|(n, _, _)| n == fname)
                            else {
                                return Err(Diagnostic::new(
                                    "E-TYPE",
                                    line,
                                    format!(
                                        "unknown field `{fname}` in `{enum_name}::{variant}` pattern"
                                    ),
                                ));
                            };
                            let ft = vt.substitute(&subst, None);
                            payload_irref &= self.check_pattern(
                                fpat,
                                &ft,
                                env,
                                bound_in_pat,
                                from_borrowed_self,
                                line,
                            )?;
                        }
                    }
                    _ => {
                        return Err(Diagnostic::new(
                            "E-TYPE",
                            line,
                            format!(
                                "pattern form for `{enum_name}::{variant}` does not match its declaration"
                            ),
                        ));
                    }
                }
                Ok(en.variants.len() == 1 && payload_irref)
            }
        }
    }

    fn resolve_call_type_args(
        &self,
        func: &GFnDef,
        explicit_type_args: &[GType],
        args: &[GExpr],
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
        line: usize,
    ) -> GResult<(Vec<GType>, HashMap<String, GType>)> {
        if args.len() != func.params.len() {
            return Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!(
                    "function `{}` expects {} argument(s), got {}",
                    func.name,
                    func.params.len(),
                    args.len()
                ),
            ));
        }
        let tp_refs: HashSet<&str> = ctx.tp_names.iter().map(String::as_str).collect();
        let mut bindings: HashMap<String, GType> = HashMap::new();
        if !explicit_type_args.is_empty() {
            if explicit_type_args.len() != func.type_params.len() {
                return Err(Diagnostic::new(
                    "E-GEN-002",
                    line,
                    format!(
                        "function `{}` expects {} type argument(s), got {}",
                        func.name,
                        func.type_params.len(),
                        explicit_type_args.len()
                    ),
                ));
            }
            for (tp, ta) in func.type_params.iter().zip(explicit_type_args.iter()) {
                // Validate every explicit turbofish argument!
                validate_gtype(
                    ta,
                    line,
                    &self.structs,
                    &self.enums, &self.refinements,
                    &tp_refs,
                    ctx.self_ty.is_some(),
                )?;
                bindings.insert(
                    tp.name.clone(),
                    ta.substitute(&HashMap::new(), ctx.self_ty.as_ref()),
                );
            }
        }
        let func_tp_set: HashSet<&str> = func.type_params.iter().map(|p| p.name.as_str()).collect();
        for (arg, param) in args.iter().zip(&func.params) {
            let expected_param = if func.type_params.is_empty() {
                Some(param.ty.clone())
            } else {
                let candidate = param.ty.substitute(&bindings, None);
                let mut unresolved = HashSet::new();
                candidate.collect_type_params(&func_tp_set, &mut unresolved);
                if unresolved.is_empty() {
                    Some(candidate)
                } else {
                    None
                }
            };
            let arg_ty = self.check_expr_expected(arg, expected_param.as_ref(), env, ctx)?;
            unify_type(
                &param.ty,
                &arg_ty,
                &func.type_params,
                &mut bindings,
                arg.line,
            )?;
        }
        let mut resolved = Vec::with_capacity(func.type_params.len());
        for tp in &func.type_params {
            let Some(val) = bindings.get(&tp.name) else {
                return Err(Diagnostic::new(
                    "E-GEN-002",
                    line,
                    format!(
                        "cannot infer type argument `{}` for `{}`; specify with `::<...>`",
                        tp.name, func.name
                    ),
                ));
            };
            resolved.push(val.clone());
        }
        Ok((resolved, bindings))
    }

    fn resolve_method_sig(
        &self,
        recv_ty: &GType,
        method: &str,
        in_scope_bounds: &HashMap<String, Vec<String>>,
        line: usize,
    ) -> GResult<(String, &'a GMethodSig)> {
        if let GType::Named { name, args } = recv_ty
            && args.is_empty()
            && in_scope_bounds.contains_key(name)
        {
            let mut found: Vec<(String, &GMethodSig)> = Vec::new();
            for tr_name in &in_scope_bounds[name] {
                if let Some(tr) = self.traits.get(tr_name)
                    && let Some(msig) = tr.methods.iter().find(|m| m.name == method)
                {
                    found.push((tr_name.clone(), msig));
                }
            }
            return match found.as_slice() {
                [(tn, only)] => Ok((tn.clone(), *only)),
                [] => Err(Diagnostic::new(
                    "E-BOUND-001",
                    line,
                    format!(
                        "type parameter `{name}` has no trait bound providing method `{method}`"
                    ),
                )),
                _ => Err(Diagnostic::new(
                    "E-BOUND-001",
                    line,
                    format!("ambiguous method `{method}` across trait bounds on `{name}`"),
                )),
            };
        }

        let mut found: Vec<(String, &GMethodSig)> = Vec::new();
        for imp in self.impls {
            if !self.impl_visible_from(imp, line) {
                continue;
            }
            let tp_set: HashSet<&str> = imp.type_params.iter().map(|p| p.name.as_str()).collect();
            let mut m = HashMap::new();
            if match_pattern(&imp.target, recv_ty, &tp_set, &mut m) {
                let imp_bounds = merge_bounds(&imp.type_params, &imp.where_preds);
                let mut bounds_ok = true;
                for (tp_name, reqs) in &imp_bounds {
                    if let Some(bound_ty) = m.get(tp_name) {
                        for r in reqs {
                            if self
                                .check_bound_holds(bound_ty, r, in_scope_bounds, line, 0)
                                .is_err()
                            {
                                bounds_ok = false;
                                break;
                            }
                        }
                    }
                }
                if bounds_ok
                    && let Some(tr) = self.traits.get(&imp.trait_name)
                    && let Some(msig) = tr.methods.iter().find(|ms| ms.name == method)
                {
                    found.push((imp.trait_name.clone(), msig));
                }
            }
        }
        match found.as_slice() {
            [(tn, only)] => Ok((tn.clone(), *only)),
            [] => Err(Diagnostic::new(
                "E-BOUND-001",
                line,
                format!(
                    "type `{}` does not implement any trait providing method `{method}`",
                    recv_ty.mangle()
                ),
            )),
            _ => Err(Diagnostic::new(
                "E-BOUND-001",
                line,
                format!("ambiguous method `{method}` on `{}`", recv_ty.mangle()),
            )),
        }
    }

    fn check_bound_holds(
        &self,
        ty: &GType,
        trait_name: &str,
        in_scope_bounds: &HashMap<String, Vec<String>>,
        line: usize,
        depth: usize,
    ) -> GResult {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                "trait bound resolution depth limit exceeded",
            ));
        }
        if let GType::Named { name, args } = ty
            && args.is_empty()
            && in_scope_bounds.contains_key(name)
        {
            if in_scope_bounds[name].iter().any(|b| b == trait_name) {
                return Ok(());
            }
            return Err(Diagnostic::new(
                "E-BOUND-001",
                line,
                format!("type parameter `{name}` does not satisfy trait bound `{trait_name}`"),
            ));
        }
        for imp in self.impls.iter().filter(|i| i.trait_name == trait_name) {
            if !self.impl_visible_from(imp, line) {
                continue;
            }
            let tp_set: HashSet<&str> = imp.type_params.iter().map(|p| p.name.as_str()).collect();
            let mut subst = HashMap::new();
            if match_pattern(&imp.target, ty, &tp_set, &mut subst) {
                let imp_bounds = merge_bounds(&imp.type_params, &imp.where_preds);
                for tp in &imp.type_params {
                    if let Some(reqs) = imp_bounds.get(&tp.name)
                        && let Some(bound_ty) = subst.get(&tp.name)
                    {
                        for req in reqs {
                            self.check_bound_holds(
                                bound_ty,
                                req,
                                in_scope_bounds,
                                line,
                                depth + 1,
                            )?;
                        }
                    }
                }
                return Ok(());
            }
        }
        Err(Diagnostic::new(
            "E-BOUND-001",
            line,
            format!(
                "type `{}` does not satisfy trait bound `{trait_name}`",
                ty.mangle()
            ),
        ))
    }

    // --------------------------------------------------------- Explicit Monomorphization

    fn ensure_concrete_type(&mut self, ty: &GType, line: usize, depth: usize) -> GResult {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                "monomorphization depth limit exceeded while expanding type",
            ));
        }
        match ty {
            GType::Tuple(elems) => {
                for e in elems {
                    self.ensure_concrete_type(e, line, depth + 1)?;
                }
            }
            GType::Option(elem) => {
                self.ensure_concrete_type(elem, line, depth + 1)?;
            }
            GType::Chan(elem) | GType::Vec(elem) => {
                // `Vec` provides heap indirection, so recursion through `Vec<Self>` is finite size.
                let saved_s = std::mem::take(&mut self.visiting_structs);
                let saved_e = std::mem::take(&mut self.visiting_enums);
                let res = self.ensure_concrete_type(elem, line, depth + 1);
                self.visiting_structs = saved_s;
                self.visiting_enums = saved_e;
                res?;
            }
            GType::Map(k, v) => {
                if !is_ord_key(k, &HashSet::new(), &self.refinements) {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!("`Map` key type `{k:?}` does not satisfy `Ord`"),
                    ));
                }
                // `BTreeMap` provides heap indirection for recursive values.
                let saved_s = std::mem::take(&mut self.visiting_structs);
                let saved_e = std::mem::take(&mut self.visiting_enums);
                let res = self
                    .ensure_concrete_type(k, line, depth + 1)
                    .and_then(|()| self.ensure_concrete_type(v, line, depth + 1));
                self.visiting_structs = saved_s;
                self.visiting_enums = saved_e;
                res?;
            }
            GType::Result(ok, err) => {
                self.ensure_concrete_type(ok, line, depth + 1)?;
                self.ensure_concrete_type(err, line, depth + 1)?;
            }
            GType::Named { name, args } if self.structs.contains_key(name) => {
                for a in args {
                    self.ensure_concrete_type(a, line, depth + 1)?;
                }
                self.ensure_mono_struct(name, args, line, depth + 1)?;
            }
            GType::Named { name, args } if self.enums.contains_key(name) => {
                for a in args {
                    self.ensure_concrete_type(a, line, depth + 1)?;
                }
                self.ensure_mono_enum(name, args, line, depth + 1)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn ensure_mono_enum(
        &mut self,
        name: &str,
        type_args: &[GType],
        line: usize,
        depth: usize,
    ) -> GResult {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                format!("monomorphization depth limit exceeded while expanding enum `{name}`"),
            ));
        }
        let Some(en) = self.enums.get(name).copied() else {
            return Ok(());
        };
        let key = (name.to_string(), type_args.to_vec());
        if self.visiting_enums.contains(&key) {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                format!("recursive enum `{name}` has infinite size"),
            ));
        }
        if !self.seen_enums.insert(key.clone()) {
            return Ok(());
        }

        for (tp, arg) in en.type_params.iter().zip(type_args.iter()) {
            if arg.contains_str() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("enum `{name}` cannot store borrowed `&str`"),
                ));
            }
            for req in &tp.bounds {
                self.ensure_concrete_bound(arg, req, line, depth + 1)?;
            }
        }

        self.visiting_enums.insert(key.clone());
        let subst: HashMap<String, GType> = en
            .type_params
            .iter()
            .zip(type_args.iter())
            .map(|(tp, a)| (tp.name.clone(), a.clone()))
            .collect();
        let mut variants = Vec::with_capacity(en.variants.len());
        for v in &en.variants {
            let kind = match &v.kind {
                GVariantKind::Unit => MonoVariantKind::Unit,
                GVariantKind::Tuple(tys) => {
                    let mut ctys = Vec::with_capacity(tys.len());
                    for t in tys {
                        let cty = t.substitute(&subst, None);
                        self.ensure_concrete_type(&cty, line, depth + 1)?;
                        ctys.push(cty);
                    }
                    MonoVariantKind::Tuple(ctys)
                }
                GVariantKind::Struct(fields) => {
                    let mut cfields = Vec::with_capacity(fields.len());
                    for (fnm, fty, _) in fields {
                        let cty = fty.substitute(&subst, None);
                        self.ensure_concrete_type(&cty, line, depth + 1)?;
                        cfields.push((fnm.clone(), cty));
                    }
                    MonoVariantKind::Struct(cfields)
                }
            };
            variants.push(MonoVariant {
                name: v.name.clone(),
                kind,
            });
        }
        self.visiting_enums.remove(&key);

        let concrete = GType::Named {
            name: name.to_string(),
            args: type_args.to_vec(),
        };
        self.mono.enums.push(MonoEnum {
            public: en.public || !self.traits.is_empty(),
            mangled_name: concrete.mangle(),
            variants,
        });
        Ok(())
    }

    fn ensure_mono_struct(
        &mut self,
        name: &str,
        type_args: &[GType],
        line: usize,
        depth: usize,
    ) -> GResult {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                format!("monomorphization depth limit exceeded while expanding struct `{name}`"),
            ));
        }
        let Some(st) = self.structs.get(name).copied() else {
            return Ok(());
        };
        let key = (name.to_string(), type_args.to_vec());
        if self.visiting_structs.contains(&key) {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                format!("recursive struct `{name}` has infinite size"),
            ));
        }
        if !self.seen_structs.insert(key.clone()) {
            return Ok(());
        }

        // Enforce struct type-parameter bounds during specialization
        for (tp, arg) in st.type_params.iter().zip(type_args.iter()) {
            if arg.contains_str() {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("struct `{name}` cannot store borrowed `&str`"),
                ));
            }
            for req in &tp.bounds {
                self.ensure_concrete_bound(arg, req, line, depth + 1)?;
            }
        }

        self.visiting_structs.insert(key.clone());
        let subst: HashMap<String, GType> = st
            .type_params
            .iter()
            .zip(type_args.iter())
            .map(|(tp, a)| (tp.name.clone(), a.clone()))
            .collect();
        let mut fields = Vec::with_capacity(st.fields.len());
        for (fname, fty, _) in &st.fields {
            let cty = fty.substitute(&subst, None);
            self.ensure_concrete_type(&cty, line, depth + 1)?;
            fields.push((fname.clone(), cty));
        }
        self.visiting_structs.remove(&key);

        let concrete = GType::Named {
            name: name.to_string(),
            args: type_args.to_vec(),
        };
        self.mono.structs.push(MonoStruct {
            public: st.public || !self.traits.is_empty(),
            mangled_name: concrete.mangle(),
            fields,
        });
        Ok(())
    }

    fn ensure_concrete_bound(
        &mut self,
        concrete_ty: &GType,
        trait_name: &str,
        line: usize,
        depth: usize,
    ) -> GResult {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                "monomorphization depth limit exceeded",
            ));
        }
        self.ensure_concrete_type(concrete_ty, line, depth + 1)?;
        for imp in self.impls.iter().filter(|i| i.trait_name == trait_name) {
            let tp_set: HashSet<&str> = imp.type_params.iter().map(|p| p.name.as_str()).collect();
            let mut subst = HashMap::new();
            if match_pattern(&imp.target, concrete_ty, &tp_set, &mut subst) {
                let imp_bounds = merge_bounds(&imp.type_params, &imp.where_preds);
                for tp in &imp.type_params {
                    if let Some(reqs) = imp_bounds.get(&tp.name)
                        && let Some(bound_ty) = subst.get(&tp.name)
                    {
                        for req in reqs {
                            self.ensure_concrete_bound(bound_ty, req, line, depth + 1)?;
                        }
                    }
                }
                self.ensure_mono_impl(imp, &subst, line, depth + 1)?;
                return Ok(());
            }
        }
        Err(Diagnostic::new(
            "E-BOUND-001",
            line,
            format!(
                "type `{}` does not satisfy trait bound `{trait_name}`",
                concrete_ty.mangle()
            ),
        ))
    }

    fn ensure_mono_impl(
        &mut self,
        imp: &'a GImplDef,
        subst: &HashMap<String, GType>,
        line: usize,
        depth: usize,
    ) -> GResult {
        let concrete_target = imp.target.substitute(subst, None);
        let key = (imp.trait_name.clone(), concrete_target.clone());
        if !self.seen_impls.insert(key) {
            return Ok(());
        }
        self.ensure_concrete_type(&concrete_target, line, depth + 1)?;
        let imp_bounds = merge_bounds(&imp.type_params, &imp.where_preds);
        let mut mono_methods = Vec::with_capacity(imp.methods.len());
        for m in &imp.methods {
            let params: Vec<(String, GType)> = m
                .params
                .iter()
                .map(|(n, t)| (n.clone(), t.substitute(subst, Some(&concrete_target))))
                .collect();
            let ret = m.ret.substitute(subst, Some(&concrete_target));
            for (_, pt) in &params {
                self.ensure_concrete_type(pt, m.line, depth + 1)?;
            }
            self.ensure_concrete_type(&ret, m.line, depth + 1)?;
            if imp.line < self.stub_only_before_line && imp.type_params.is_empty() {
                mono_methods.push(MonoImplMethod {
                    name: m.name.clone(),
                    self_mode: m.self_mode,
                    params,
                    ret,
                    requires: Vec::new(),
                    ensures: Vec::new(),
                    budget: m.budget,
                    body: GBlock {
                        stmts: Vec::new(),
                        tail: None,
                    },
                });
                continue;
            }
            let mut env = ScopeEnv::new();
            let mut orig_env = ScopeEnv::new();
            for ((pn, orig_pt), (_, conc_pt)) in m.params.iter().zip(&params) {
                env.insert(
                    pn.clone(),
                    LocalVar {
                        ty: conc_pt.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
                orig_env.insert(
                    pn.clone(),
                    LocalVar {
                        ty: orig_pt.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
            }
            let mono_requires = self.mono_contracts(
                &m.requires,
                None,
                None,
                subst,
                Some(&concrete_target),
                Some(&imp.target),
                &imp_bounds,
                &mut env,
                &mut orig_env,
                depth,
            )?;
            let mono_ensures = self.mono_contracts(
                &m.ensures,
                Some(&ret),
                Some(&m.ret),
                subst,
                Some(&concrete_target),
                Some(&imp.target),
                &imp_bounds,
                &mut env,
                &mut orig_env,
                depth,
            )?;
            let prev_ret = std::mem::replace(&mut self.current_ret_ty, ret.clone());
            let body_res = self.mono_block_expected(
                &m.body,
                Some(&ret),
                subst,
                Some(&concrete_target),
                Some(&imp.target),
                &imp_bounds,
                &mut env,
                &mut orig_env,
                depth,
            );
            self.current_ret_ty = prev_ret;
            let (body, _) = body_res?;
            mono_methods.push(MonoImplMethod {
                name: m.name.clone(),
                self_mode: m.self_mode,
                params,
                ret,
                requires: mono_requires,
                ensures: mono_ensures,
                budget: m.budget,
                body,
            });
        }
        self.mono.impls.push(MonoImpl {
            trait_name: imp.trait_name.clone(),
            target: concrete_target,
            methods: mono_methods,
        });
        Ok(())
    }

    fn monomorphize_fn(
        &mut self,
        f: &'a GFnDef,
        type_args: &[GType],
        line: usize,
        depth: usize,
    ) -> GResult<String> {
        if depth > MAX_MONO_DEPTH {
            return Err(Diagnostic::new(
                "E-MONO-001",
                line,
                format!(
                    "monomorphization depth limit ({MAX_MONO_DEPTH}) exceeded while instantiating `{}`",
                    f.name
                ),
            ));
        }
        let mangled = if type_args.is_empty() {
            f.name.clone()
        } else {
            let suffix: Vec<_> = type_args.iter().map(GType::mangle).collect();
            format!(
                "{}__{}__{}__end",
                f.name,
                type_args.len(),
                suffix.join("__")
            )
        };
        let key = (f.name.clone(), type_args.to_vec());
        if !self.seen_fns.insert(key) {
            return Ok(mangled);
        }

        let subst: HashMap<String, GType> = f
            .type_params
            .iter()
            .zip(type_args.iter())
            .map(|(tp, ta)| (tp.name.clone(), ta.clone()))
            .collect();

        let f_bounds = merge_bounds(&f.type_params, &f.where_preds);
        for (tp, ta) in f.type_params.iter().zip(type_args.iter()) {
            self.ensure_concrete_type(ta, line, depth + 1)?;
            if let Some(reqs) = f_bounds.get(&tp.name) {
                for req in reqs {
                    self.ensure_concrete_bound(ta, req, line, depth + 1)?;
                }
            }
        }

        let mut mono_params = Vec::with_capacity(f.params.len());
        let mut env = ScopeEnv::new();
        let mut orig_env = ScopeEnv::new();
        for p in &f.params {
            let cty = p.ty.substitute(&subst, None);
            self.ensure_concrete_type(&cty, p.line, depth + 1)?;
            env.insert(
                p.name.clone(),
                LocalVar {
                    ty: cty.clone(),
                    mutable: p.mutable,
                    decl_line: 0,
                },
            );
            orig_env.insert(
                p.name.clone(),
                LocalVar {
                    ty: p.ty.clone(),
                    mutable: p.mutable,
                    decl_line: 0,
                },
            );
            mono_params.push(GParam {
                mutable: p.mutable,
                name: p.name.clone(),
                ty: cty,
                line: p.line,
            });
        }
        let mono_ret = f.ret.substitute(&subst, None);
        self.ensure_concrete_type(&mono_ret, f.line, depth + 1)?;

        if f.line < self.stub_only_before_line && f.type_params.is_empty() {
            self.mono.functions.push(MonoFn {
                public: f.public && type_args.is_empty(),
                mangled_name: mangled.clone(),
                params: mono_params,
                ret: mono_ret,
                requires: Vec::new(),
                ensures: Vec::new(),
                budget: f.budget,
                asm_kernel: f.asm_kernel.clone(),
                body: GBlock {
                    stmts: Vec::new(),
                    tail: None,
                },
            });
            return Ok(mangled);
        }

        let mono_requires = self.mono_contracts(
            &f.requires,
            None,
            None,
            &subst,
            None,
            None,
            &f_bounds,
            &mut env,
            &mut orig_env,
            depth,
        )?;
        let mono_ensures = self.mono_contracts(
            &f.ensures,
            Some(&mono_ret),
            Some(&f.ret),
            &subst,
            None,
            None,
            &f_bounds,
            &mut env,
            &mut orig_env,
            depth,
        )?;

        let prev_ret = std::mem::replace(&mut self.current_ret_ty, mono_ret.clone());
        let body_res = self.mono_block_expected(
            &f.body,
            Some(&mono_ret),
            &subst,
            None,
            None,
            &f_bounds,
            &mut env,
            &mut orig_env,
            depth,
        );
        self.current_ret_ty = prev_ret;
        let (mono_body, _) = body_res?;

        self.mono.functions.push(MonoFn {
            public: f.public && type_args.is_empty(),
            mangled_name: mangled.clone(),
            params: mono_params,
            ret: mono_ret,
            requires: mono_requires,
            ensures: mono_ensures,
            budget: f.budget,
            asm_kernel: f.asm_kernel.clone(),
            body: mono_body,
        });
        Ok(mangled)
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_block(
        &mut self,
        block: &GBlock,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GBlock, GType)> {
        self.mono_block_expected(
            block,
            None,
            subst,
            self_ty,
            orig_self_ty,
            orig_bounds,
            env,
            orig_env,
            depth,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_block_expected(
        &mut self,
        block: &GBlock,
        expected: Option<&GType>,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GBlock, GType)> {
        env.push();
        orig_env.push();
        let mut stmts = Vec::with_capacity(block.stmts.len());
        for s in &block.stmts {
            stmts.push(self.mono_stmt(
                s,
                subst,
                self_ty,
                orig_self_ty,
                orig_bounds,
                env,
                orig_env,
                depth,
            )?);
        }
        let (tail, tail_ty) = if let Some(t) = &block.tail {
            let (me, ty, _) = self.mono_expr_expected(
                t,
                expected,
                subst,
                self_ty,
                orig_self_ty,
                orig_bounds,
                env,
                orig_env,
                depth,
            )?;
            (Some(Box::new(me)), ty)
        } else {
            (None, GType::Unit)
        };
        env.pop();
        orig_env.pop();
        Ok((GBlock { stmts, tail }, tail_ty))
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_stmt(
        &mut self,
        stmt: &GStmt,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<GStmt> {
        let kind = match &stmt.kind {
            GStmtKind::Let {
                mutable,
                name,
                ty,
                init,
            } => {
                let mty = ty.as_ref().map(|t| t.substitute(subst, self_ty));
                let (minit, init_ty, orig_init_ty) = self.mono_expr_expected(
                    init,
                    mty.as_ref(),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let var_ty = mty.clone().unwrap_or(init_ty);
                let orig_var_ty = ty.clone().unwrap_or(orig_init_ty);
                self.ensure_concrete_type(&var_ty, stmt.line, depth + 1)?;
                env.insert(
                    name.clone(),
                    LocalVar {
                        ty: var_ty,
                        mutable: *mutable,
                        decl_line: 0,
                    },
                );
                orig_env.insert(
                    name.clone(),
                    LocalVar {
                        ty: orig_var_ty,
                        mutable: *mutable,
                        decl_line: 0,
                    },
                );
                GStmtKind::Let {
                    mutable: *mutable,
                    name: name.clone(),
                    ty: mty,
                    init: minit,
                }
            }
            GStmtKind::Assign {
                target,
                field,
                op,
                value,
            } => {
                let target_ty = if target == "self" {
                    self_ty.and_then(|st| {
                        if let Some(fname) = field {
                            self.lookup_field_type(st, fname, stmt.line).ok()
                        } else {
                            Some(st.clone())
                        }
                    })
                } else {
                    env.get(target).and_then(|v| {
                        if let Some(fname) = field {
                            self.lookup_field_type(&v.ty, fname, stmt.line).ok()
                        } else {
                            Some(v.ty.clone())
                        }
                    })
                };
                let (mval, _, _) = self.mono_expr_expected(
                    value,
                    target_ty.as_ref(),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Assign {
                    target: target.clone(),
                    field: field.clone(),
                    op: *op,
                    value: mval,
                }
            }
            GStmtKind::Expr(e) => {
                let (me, _, _) = self.mono_expr(
                    e,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Expr(me)
            }
            GStmtKind::Return(opt) => {
                let ret_exp = self.current_ret_ty.clone();
                let mopt = if let Some(e) = opt {
                    Some(
                        self.mono_expr_expected(
                            e,
                            Some(&ret_exp),
                            subst,
                            self_ty,
                            orig_self_ty,
                            orig_bounds,
                            env,
                            orig_env,
                            depth,
                        )?
                        .0,
                    )
                } else {
                    None
                };
                GStmtKind::Return(mopt)
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let (mc, _, _) = self.mono_expr(
                    cond,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let (mt, _) = self.mono_block(
                    then_branch,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let me = if let Some(eb) = else_branch {
                    Some(
                        self.mono_block(
                            eb,
                            subst,
                            self_ty,
                            orig_self_ty,
                            orig_bounds,
                            env,
                            orig_env,
                            depth,
                        )?
                        .0,
                    )
                } else {
                    None
                };
                GStmtKind::If {
                    cond: mc,
                    then_branch: mt,
                    else_branch: me,
                }
            }
            GStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                let (ms, me, range_ty) = if is_untyped_int_expr(start) && !is_untyped_int_expr(end)
                {
                    let (me, et, _) = self.mono_expr(
                        end,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (ms, _, _) = self.mono_expr_expected(
                        start,
                        Some(&et),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (ms, me, et)
                } else {
                    let (ms, st, _) = self.mono_expr(
                        start,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (me, _, _) = self.mono_expr_expected(
                        end,
                        Some(&st),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (ms, me, st)
                };
                env.push();
                orig_env.push();
                env.insert(
                    var.clone(),
                    LocalVar {
                        ty: range_ty.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
                orig_env.insert(
                    var.clone(),
                    LocalVar {
                        ty: range_ty,
                        mutable: false,
                        decl_line: 0,
                    },
                );
                let (mb, _) = self.mono_block(
                    body,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                env.pop();
                orig_env.pop();
                GStmtKind::ForRange {
                    var: var.clone(),
                    start: ms,
                    end: me,
                    body: mb,
                }
            }
            GStmtKind::While { cond, body } => {
                let (mc, _, _) = self.mono_expr(
                    cond,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let (mb, _) = self.mono_block(
                    body,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::While { cond: mc, body: mb }
            }
            GStmtKind::Break => GStmtKind::Break,
            GStmtKind::Continue => GStmtKind::Continue,
            GStmtKind::Defer(_)
            | GStmtKind::Scope(_)
            | GStmtKind::Spawn { .. }
            | GStmtKind::Select { .. }
            | GStmtKind::Assert { .. }
            | GStmtKind::AssertEq { .. }
            | GStmtKind::Println(_) => {
                return self.mono_conc_stmt(
                    stmt,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                );
            }
        };
        Ok(GStmt {
            line: stmt.line,
            kind,
        })
    }

    #[inline(never)]
    fn check_std_call(
        &self,
        line: usize,
        module: &str,
        func: &str,
        args: &[GExpr],
        env: &mut ScopeEnv,
        ctx: &CheckCtx,
    ) -> GResult<GType> {
        let Some(sig) = crate::stdlib::lookup_std_fn(module, func) else {
            return Err(Diagnostic::new(
                "E-STD-001",
                line,
                format!("unknown standard library function `std::{module}::{func}`"),
            ));
        };
        if let Some(req_cap) = sig.required_cap {
            self.check_capability(line, req_cap, &format!("std::{module}::{func}"))?;
        }
        if args.len() != sig.params.len() {
            return Err(Diagnostic::new(
                "E-STD-002",
                line,
                format!(
                    "`std::{module}::{func}` expects {} argument(s), found {}",
                    sig.params.len(),
                    args.len()
                ),
            ));
        }
        for (idx, (arg, param)) in args.iter().zip(sig.params.iter()).enumerate() {
            let hint = param.expected_hint();
            let got = self.check_expr_expected(arg, hint.as_ref(), env, ctx)?;
            if !param.matches(&got) {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    arg.line,
                    format!(
                        "`std::{module}::{func}` argument {} type mismatch: found `{got:?}`",
                        idx + 1
                    ),
                ));
            }
        }
        Ok(sig.ret)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn mono_std_call(
        &mut self,
        line: usize,
        module: &str,
        func: &str,
        args: &[GExpr],
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExpr, GType, GType)> {
        let sig = crate::stdlib::lookup_std_fn(module, func).ok_or_else(|| {
            Diagnostic::new(
                "E-STD-001",
                line,
                format!("unknown standard library function `std::{module}::{func}`"),
            )
        })?;
        let mut margs = Vec::with_capacity(args.len());
        for (arg, param) in args.iter().zip(sig.params.iter()) {
            let hint = param.expected_hint();
            let (ma, _, _) = self.mono_expr_expected(
                arg,
                hint.as_ref(),
                subst,
                self_ty,
                orig_self_ty,
                orig_bounds,
                env,
                orig_env,
                depth,
            )?;
            margs.push(ma);
        }
        Ok((
            GExpr {
                line,
                kind: GExprKind::StdCall {
                    module: module.to_string(),
                    func: func.to_string(),
                    args: margs,
                },
            },
            sig.ret.clone(),
            sig.ret,
        ))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn mono_chan_new(
        &mut self,
        line: usize,
        opt_t: &Option<GType>,
        cap: &GExpr,
        expected: Option<&GType>,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExpr, GType, GType)> {
        let (mcap, _, _) = self.mono_expr_expected(
            cap,
            Some(&GType::U64),
            subst,
            self_ty,
            orig_self_ty,
            orig_bounds,
            env,
            orig_env,
            depth,
        )?;
        let mt = if let Some(t) = opt_t {
            let cty = t.substitute(subst, self_ty);
            self.ensure_concrete_type(&cty, line, depth + 1)?;
            Some(cty)
        } else if let Some(GType::Chan(e)) = expected {
            self.ensure_concrete_type(e, line, depth + 1)?;
            Some((**e).clone())
        } else {
            None
        };
        let elem = mt.clone().unwrap_or(GType::Unit);
        let orig_elem = opt_t.clone().unwrap_or_else(|| elem.clone());
        Ok((
            GExpr {
                line,
                kind: GExprKind::ChanNew(mt, Box::new(mcap)),
            },
            GType::Chan(Box::new(elem)),
            GType::Chan(Box::new(orig_elem)),
        ))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn mono_conc_stmt(
        &mut self,
        stmt: &GStmt,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<GStmt> {
        let kind = match &stmt.kind {
            GStmtKind::Defer(body) => {
                let (mb, _) = self.mono_block(
                    body,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Defer(Box::new(mb))
            }
            GStmtKind::Scope(body) => {
                let (mb, _) = self.mono_block(
                    body,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Scope(Box::new(mb))
            }
            GStmtKind::Spawn { body, .. } => {
                let mut referenced = Vec::new();
                let mut seen_ref = HashSet::new();
                collect_free_vars_block(body, &HashSet::new(), &mut seen_ref, &mut referenced);
                let captures: Vec<(String, GType)> = referenced
                    .into_iter()
                    .filter_map(|name| env.get(&name).map(|lv| (name, lv.ty.clone())))
                    .collect();
                let (mb, _) = self.mono_block(
                    body,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Spawn {
                    body: Box::new(mb),
                    captures,
                }
            }
            GStmtKind::Select { arms } => {
                let mut marms = Vec::with_capacity(arms.len());
                for arm in arms {
                    match arm {
                        GSelectArm::Recv {
                            chan,
                            binding,
                            body,
                            line,
                        } => {
                            let (mch, ch_ty, orig_ch_ty) = self.mono_expr(
                                chan,
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            let elem_ty = match ch_ty {
                                GType::Chan(e) => *e,
                                _ => GType::Unit,
                            };
                            let orig_elem_ty = match orig_ch_ty {
                                GType::Chan(e) => *e,
                                _ => elem_ty.clone(),
                            };
                            env.push();
                            orig_env.push();
                            if let Some(b) = binding {
                                env.insert(
                                    b.clone(),
                                    LocalVar {
                                        ty: GType::Option(Box::new(elem_ty)),
                                        mutable: false,
                                        decl_line: 0,
                                    },
                                );
                                orig_env.insert(
                                    b.clone(),
                                    LocalVar {
                                        ty: GType::Option(Box::new(orig_elem_ty)),
                                        mutable: false,
                                        decl_line: 0,
                                    },
                                );
                            }
                            let (mb, _) = self.mono_block(
                                body,
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            env.pop();
                            orig_env.pop();
                            marms.push(GSelectArm::Recv {
                                chan: mch,
                                binding: binding.clone(),
                                body: mb,
                                line: *line,
                            });
                        }
                        GSelectArm::Timeout { ms, body, line } => {
                            let (mms, _, _) = self.mono_expr_expected(
                                ms,
                                Some(&GType::U64),
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            let (mb, _) = self.mono_block(
                                body,
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            marms.push(GSelectArm::Timeout {
                                ms: mms,
                                body: mb,
                                line: *line,
                            });
                        }
                        GSelectArm::Default { body, line } => {
                            let (mb, _) = self.mono_block(
                                body,
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            marms.push(GSelectArm::Default {
                                body: mb,
                                line: *line,
                            });
                        }
                    }
                }
                GStmtKind::Select { arms: marms }
            }
            GStmtKind::Assert { cond } => {
                let (mc, _, _) = self.mono_expr(
                    cond,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Assert { cond: Box::new(mc) }
            }
            GStmtKind::AssertEq { left, right } => {
                let (ml, mr) = if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                    let (r, rty, _) = self.mono_expr(
                        right,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (l, _, _) = self.mono_expr_expected(
                        left,
                        Some(&rty),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (l, r)
                } else {
                    let (l, lty, _) = self.mono_expr(
                        left,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (r, _, _) = self.mono_expr_expected(
                        right,
                        Some(&lty),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (l, r)
                };
                GStmtKind::AssertEq {
                    left: Box::new(ml),
                    right: Box::new(mr),
                }
            }
            GStmtKind::Println(e) => {
                let (me, _, _) = self.mono_expr(
                    e,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                GStmtKind::Println(Box::new(me))
            }
            _ => unreachable!(),
        };
        Ok(GStmt {
            line: stmt.line,
            kind,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_expr(
        &mut self,
        expr: &GExpr,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExpr, GType, GType)> {
        self.mono_expr_expected(
            expr,
            None,
            subst,
            self_ty,
            orig_self_ty,
            orig_bounds,
            env,
            orig_env,
            depth,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn mono_expr_expected(
        &mut self,
        expr: &GExpr,
        expected: Option<&GType>,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExpr, GType, GType)> {
        // Keep recursive generic calls off the much larger expression match frame.
        let (kind, ty, orig_ty) = match &expr.kind {
            GExprKind::Call {
                callee,
                type_args,
                args,
            } => {
                let func = self.fns[callee];
                let mut bindings: HashMap<String, GType> = HashMap::new();
                for (tp, ta) in func.type_params.iter().zip(type_args.iter()) {
                    bindings.insert(tp.name.clone(), ta.substitute(subst, self_ty));
                }
                let func_tp_set: HashSet<&str> =
                    func.type_params.iter().map(|p| p.name.as_str()).collect();
                let mut margs = Vec::with_capacity(args.len());
                for (a, param) in args.iter().zip(func.params.iter()) {
                    let expected_param = if func.type_params.is_empty() {
                        Some(param.ty.clone())
                    } else {
                        let candidate = param.ty.substitute(&bindings, None);
                        let mut unresolved = HashSet::new();
                        candidate.collect_type_params(&func_tp_set, &mut unresolved);
                        if unresolved.is_empty() {
                            Some(candidate)
                        } else {
                            None
                        }
                    };
                    let (ma, aty, _) = self.mono_expr_expected(
                        a,
                        expected_param.as_ref(),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    unify_type(&param.ty, &aty, &func.type_params, &mut bindings, expr.line)?;
                    margs.push(ma);
                }
                let concrete_args: Vec<GType> = func
                    .type_params
                    .iter()
                    .map(|tp| bindings[&tp.name].clone())
                    .collect();
                let mangled_callee =
                    self.monomorphize_fn(func, &concrete_args, expr.line, depth + 1)?;
                let ret_ty = func.ret.substitute(&bindings, None);
                (
                    GExprKind::Call {
                        callee: mangled_callee,
                        type_args: Vec::new(),
                        args: margs,
                    },
                    ret_ty.clone(),
                    ret_ty,
                )
            }
            _ => {
                return self.mono_non_call(
                    expr,
                    expected,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                );
            }
        };
        Ok((
            GExpr {
                line: expr.line,
                kind,
            },
            ty,
            orig_ty,
        ))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn mono_non_call(
        &mut self,
        expr: &GExpr,
        expected: Option<&GType>,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExpr, GType, GType)> {
        let (kind, ty, orig_ty) = match &expr.kind {
            GExprKind::Int(v) => {
                let ty = check_pos_int_lit(*v, expected, expr.line)?;
                let kind = if ty == GType::U64 {
                    GExprKind::Int(*v)
                } else {
                    GExprKind::TypedInt {
                        value: i128::from(*v),
                        ty: ty.clone(),
                    }
                };
                (kind, ty.clone(), ty)
            }
            GExprKind::TypedInt { value, ty } => (
                GExprKind::TypedInt {
                    value: *value,
                    ty: ty.clone(),
                },
                ty.clone(),
                ty.clone(),
            ),
            GExprKind::Bool(b) => (GExprKind::Bool(*b), GType::Bool, GType::Bool),
            GExprKind::Str(s) => (GExprKind::Str(s.clone()), GType::Str, GType::Str),
            GExprKind::Unit => (GExprKind::Unit, GType::Unit, GType::Unit),
            GExprKind::StringNew => (GExprKind::StringNew, GType::String, GType::String),
            GExprKind::StringFrom(s) => (
                GExprKind::StringFrom(s.clone()),
                GType::String,
                GType::String,
            ),
            GExprKind::BytesNew => (GExprKind::BytesNew, GType::Bytes, GType::Bytes),
            GExprKind::SaturatingRangeCap { start, end, stride } => {
                let (ms, _, _) = self.mono_expr(
                    start,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let (me, _, _) = self.mono_expr(
                    end,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::SaturatingRangeCap {
                        start: Box::new(ms),
                        end: Box::new(me),
                        stride: *stride,
                    },
                    GType::U64,
                    GType::U64,
                )
            }
            GExprKind::WaitGroupNew => {
                (GExprKind::WaitGroupNew, GType::WaitGroup, GType::WaitGroup)
            }
            GExprKind::AtomicU64New(init) => {
                let (mi, _, _) = self.mono_expr_expected(
                    init,
                    Some(&GType::U64),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::AtomicU64New(Box::new(mi)),
                    GType::AtomicU64,
                    GType::AtomicU64,
                )
            }
            GExprKind::StdCall { module, func, args } => {
                return self.mono_std_call(
                    expr.line,
                    module,
                    func,
                    args,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                );
            }
            GExprKind::ChanNew(opt_t, cap) => {
                return self.mono_chan_new(
                    expr.line,
                    opt_t,
                    cap,
                    expected,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                );
            }
            GExprKind::BytesWithCapacity(cap) => {
                let (mcap, _, _) = self.mono_expr(
                    cap,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::BytesWithCapacity(Box::new(mcap)),
                    GType::Bytes,
                    GType::Bytes,
                )
            }
            GExprKind::VecNew(opt_t) => {
                let mt = if let Some(t) = opt_t {
                    let cty = t.substitute(subst, self_ty);
                    self.ensure_concrete_type(&cty, expr.line, depth + 1)?;
                    Some(cty)
                } else if let Some(GType::Vec(e)) = expected {
                    self.ensure_concrete_type(e, expr.line, depth + 1)?;
                    Some((**e).clone())
                } else {
                    None
                };
                let elem = mt.clone().unwrap_or(GType::Unit);
                let orig_elem = opt_t.clone().unwrap_or_else(|| elem.clone());
                (
                    GExprKind::VecNew(mt),
                    GType::Vec(Box::new(elem)),
                    GType::Vec(Box::new(orig_elem)),
                )
            }
            GExprKind::VecWithCapacity(opt_t, cap) => {
                let (mcap, _, _) = self.mono_expr(
                    cap,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let mt = if let Some(t) = opt_t {
                    let cty = t.substitute(subst, self_ty);
                    self.ensure_concrete_type(&cty, expr.line, depth + 1)?;
                    Some(cty)
                } else if let Some(GType::Vec(e)) = expected {
                    self.ensure_concrete_type(e, expr.line, depth + 1)?;
                    Some((**e).clone())
                } else {
                    None
                };
                let elem = mt.clone().unwrap_or(GType::Unit);
                let orig_elem = opt_t.clone().unwrap_or_else(|| elem.clone());
                (
                    GExprKind::VecWithCapacity(mt, Box::new(mcap)),
                    GType::Vec(Box::new(elem)),
                    GType::Vec(Box::new(orig_elem)),
                )
            }
            GExprKind::MapNew(opt_kv) => {
                let mkv = if let Some((k, v)) = opt_kv {
                    let ck = k.substitute(subst, self_ty);
                    let cv = v.substitute(subst, self_ty);
                    let map_ty = GType::Map(Box::new(ck.clone()), Box::new(cv.clone()));
                    self.ensure_concrete_type(&map_ty, expr.line, depth + 1)?;
                    Some((ck, cv))
                } else if let Some(GType::Map(k, v)) = expected {
                    let map_ty = GType::Map(k.clone(), v.clone());
                    self.ensure_concrete_type(&map_ty, expr.line, depth + 1)?;
                    Some(((**k).clone(), (**v).clone()))
                } else {
                    None
                };
                let (ck, cv) = mkv.clone().unwrap_or((GType::Unit, GType::Unit));
                let (ok, ov) = opt_kv.clone().unwrap_or_else(|| (ck.clone(), cv.clone()));
                (
                    GExprKind::MapNew(mkv),
                    GType::Map(Box::new(ck), Box::new(cv)),
                    GType::Map(Box::new(ok), Box::new(ov)),
                )
            }
            GExprKind::SomeVal(inner) => {
                let exp_elem = match expected {
                    Some(GType::Option(e)) => Some(e.as_ref()),
                    _ => None,
                };
                let (mi, it, oit) = self.mono_expr_expected(
                    inner,
                    exp_elem,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::SomeVal(Box::new(mi)),
                    GType::Option(Box::new(it)),
                    GType::Option(Box::new(oit)),
                )
            }
            GExprKind::NoneVal(opt_t) => {
                let mt = if let Some(t) = opt_t {
                    let cty = t.substitute(subst, self_ty);
                    self.ensure_concrete_type(&cty, expr.line, depth + 1)?;
                    Some(cty)
                } else if let Some(GType::Option(e)) = expected {
                    self.ensure_concrete_type(e, expr.line, depth + 1)?;
                    Some((**e).clone())
                } else {
                    None
                };
                let elem = mt.clone().unwrap_or(GType::Unit);
                let orig_elem = opt_t.clone().unwrap_or_else(|| elem.clone());
                (
                    GExprKind::NoneVal(mt),
                    GType::Option(Box::new(elem)),
                    GType::Option(Box::new(orig_elem)),
                )
            }
            GExprKind::OkVal(inner) => {
                let (exp_ok, exp_err) = match expected {
                    Some(GType::Result(o, e)) => (Some(o.as_ref()), (**e).clone()),
                    _ => (None, GType::Unit),
                };
                let (mi, it, oit) = self.mono_expr_expected(
                    inner,
                    exp_ok,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::OkVal(Box::new(mi)),
                    GType::Result(Box::new(it), Box::new(exp_err.clone())),
                    GType::Result(Box::new(oit), Box::new(exp_err)),
                )
            }
            GExprKind::ErrVal(inner) => {
                let (exp_ok, exp_err) = match expected {
                    Some(GType::Result(o, e)) => ((**o).clone(), Some(e.as_ref())),
                    _ => (GType::Unit, None),
                };
                let (mi, it, oit) = self.mono_expr_expected(
                    inner,
                    exp_err,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::ErrVal(Box::new(mi)),
                    GType::Result(Box::new(exp_ok.clone()), Box::new(it)),
                    GType::Result(Box::new(exp_ok), Box::new(oit)),
                )
            }
            GExprKind::SelfVal => (
                GExprKind::SelfVal,
                self_ty.cloned().unwrap_or(GType::SelfTy),
                orig_self_ty.cloned().unwrap_or(GType::SelfTy),
            ),
            GExprKind::Var(n) => {
                let cty = env.get(n).map(|v| v.ty.clone()).unwrap_or(GType::Unit);
                let oty = orig_env
                    .get(n)
                    .map(|v| v.ty.clone())
                    .unwrap_or_else(|| cty.clone());
                (GExprKind::Var(n.clone()), cty, oty)
            }
            GExprKind::FieldAccess { base, field } => {
                let (mb, bty, obty) = self.mono_expr(
                    base,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let fty = self.lookup_field_type(&bty, field, expr.line)?;
                let ofty = self
                    .lookup_field_type(&obty, field, expr.line)
                    .unwrap_or_else(|_| fty.clone());
                (
                    GExprKind::FieldAccess {
                        base: Box::new(mb),
                        field: field.clone(),
                    },
                    fty,
                    ofty,
                )
            }
            GExprKind::UnaryNot(inner) => {
                let (mi, _, _) = self.mono_expr_expected(
                    inner,
                    Some(&GType::Bool),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (GExprKind::UnaryNot(Box::new(mi)), GType::Bool, GType::Bool)
            }
            GExprKind::UnaryNeg(inner) => {
                if let GExprKind::Int(v) = inner.kind {
                    let ty = check_neg_int_lit(v, expected, expr.line)?;
                    let val = -(i128::from(v));
                    (
                        GExprKind::TypedInt {
                            value: val,
                            ty: ty.clone(),
                        },
                        ty.clone(),
                        ty,
                    )
                } else {
                    let (mi, it, oit) = self.mono_expr_expected(
                        inner,
                        expected,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (GExprKind::UnaryNeg(Box::new(mi)), it, oit)
                }
            }
            GExprKind::Cast {
                expr: inner,
                target,
            } => {
                let ctarget = target.substitute(subst, self_ty);
                self.ensure_concrete_type(&ctarget, expr.line, depth + 1)?;
                let (mi, _, _) = self.mono_expr(
                    inner,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (
                    GExprKind::Cast {
                        expr: Box::new(mi),
                        target: ctarget.clone(),
                    },
                    ctarget,
                    target.clone(),
                )
            }
            GExprKind::BinOp { op, left, right } => {
                let exp_side = match op {
                    BinOp::And | BinOp::Or => Some(&GType::Bool),
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Rem
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr => expected.filter(|t| t.is_int()),
                    _ => None,
                };
                let (ml, lt, olt, mr) = if exp_side.is_some() {
                    let (ml, lt, olt) = self.mono_expr_expected(
                        left,
                        exp_side,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (mr, _, _) = self.mono_expr_expected(
                        right,
                        Some(&lt),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (ml, lt, olt, mr)
                } else if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                    let (mr, rt, ort) = self.mono_expr(
                        right,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (ml, _, _) = self.mono_expr_expected(
                        left,
                        Some(&rt),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (ml, rt, ort, mr)
                } else {
                    let (ml, lt, olt) = self.mono_expr(
                        left,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let (mr, _, _) = self.mono_expr_expected(
                        right,
                        Some(&lt),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (ml, lt, olt, mr)
                };
                let (rty, orty) = match op {
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::Div
                    | BinOp::Rem
                    | BinOp::BitXor
                    | BinOp::Shl
                    | BinOp::Shr => (lt, olt),
                    _ => (GType::Bool, GType::Bool),
                };
                (
                    GExprKind::BinOp {
                        op: *op,
                        left: Box::new(ml),
                        right: Box::new(mr),
                    },
                    rty,
                    orty,
                )
            }
            GExprKind::Block(blk) => {
                let (mblk, bty) = self.mono_block_expected(
                    blk,
                    expected,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                (GExprKind::Block(mblk), bty.clone(), bty)
            }
            GExprKind::RefineCheck { ty_name, arg } => {
                let rf = self.refinements[ty_name];
                let (marg, _, _) = self.mono_expr_expected(
                    arg,
                    Some(&rf.base),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let ret_ty = GType::Option(Box::new(GType::Named {
                    name: ty_name.clone(),
                    args: Vec::new(),
                }));
                (
                    GExprKind::RefineCheck {
                        ty_name: ty_name.clone(),
                        arg: Box::new(marg),
                    },
                    ret_ty.clone(),
                    ret_ty,
                )
            }
            GExprKind::RefineConstNew { ty_name, arg } => {
                let rf = self.refinements[ty_name];
                let (marg, _, _) = self.mono_expr_expected(
                    arg,
                    Some(&rf.base),
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let ret_ty = GType::Named {
                    name: ty_name.clone(),
                    args: Vec::new(),
                };
                (
                    GExprKind::RefineConstNew {
                        ty_name: ty_name.clone(),
                        arg: Box::new(marg),
                    },
                    ret_ty.clone(),
                    ret_ty,
                )
            }
            GExprKind::EnumLit {
                enum_name,
                type_args,
                variant,
                payload,
            } => {
                if let Some(rf) = self.refinements.get(enum_name).copied() {
                    let GEnumLitPayload::Tuple(arg_exprs) = payload else {
                        unreachable!()
                    };
                    let (marg, _, _) = self.mono_expr_expected(
                        &arg_exprs[0],
                        Some(&rf.base),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    if variant == "check" {
                        let ret_ty = GType::Option(Box::new(GType::Named {
                            name: enum_name.clone(),
                            args: Vec::new(),
                        }));
                        return Ok((
                            GExpr {
                                line: expr.line,
                                kind: GExprKind::RefineCheck {
                                    ty_name: enum_name.clone(),
                                    arg: Box::new(marg),
                                },
                            },
                            ret_ty.clone(),
                            ret_ty,
                        ));
                    } else {
                        let ret_ty = GType::Named {
                            name: enum_name.clone(),
                            args: Vec::new(),
                        };
                        return Ok((
                            GExpr {
                                line: expr.line,
                                kind: GExprKind::RefineConstNew {
                                    ty_name: enum_name.clone(),
                                    arg: Box::new(marg),
                                },
                            },
                            ret_ty.clone(),
                            ret_ty,
                        ));
                    }
                }
                let en = self.enums[enum_name];
                let vdef = en.variants.iter().find(|v| v.name == *variant).unwrap();
                let mut bindings: HashMap<String, GType> = HashMap::new();
                if !type_args.is_empty() {
                    for (tp, ta) in en.type_params.iter().zip(type_args.iter()) {
                        bindings.insert(tp.name.clone(), ta.substitute(subst, self_ty));
                    }
                } else if let Some(GType::Named {
                    name: exp_name,
                    args: exp_args,
                }) = expected
                    && exp_name == enum_name
                    && exp_args.len() == en.type_params.len()
                {
                    for (tp, ea) in en.type_params.iter().zip(exp_args.iter()) {
                        bindings.insert(tp.name.clone(), ea.clone());
                    }
                }
                let en_tp_set: HashSet<&str> =
                    en.type_params.iter().map(|p| p.name.as_str()).collect();
                let mpayload = match (&vdef.kind, payload) {
                    (GVariantKind::Unit, GEnumLitPayload::Unit) => GEnumLitPayload::Unit,
                    (GVariantKind::Tuple(vtys), GEnumLitPayload::Tuple(aexprs)) => {
                        let mut margs = Vec::with_capacity(aexprs.len());
                        for (aexpr, vt) in aexprs.iter().zip(vtys.iter()) {
                            let cand = vt.substitute(&bindings, None);
                            let mut unresolved = HashSet::new();
                            cand.collect_type_params(&en_tp_set, &mut unresolved);
                            let exp_a = if unresolved.is_empty() {
                                Some(cand)
                            } else {
                                None
                            };
                            let (ma, aty, _) = self.mono_expr_expected(
                                aexpr,
                                exp_a.as_ref(),
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            unify_type(vt, &aty, &en.type_params, &mut bindings, aexpr.line)?;
                            margs.push(ma);
                        }
                        GEnumLitPayload::Tuple(margs)
                    }
                    (GVariantKind::Struct(vfields), GEnumLitPayload::Struct(lfields)) => {
                        let mut mfields = Vec::with_capacity(lfields.len());
                        for (fname, fexpr) in lfields {
                            let vt = &vfields.iter().find(|(n, _, _)| n == fname).unwrap().1;
                            let cand = vt.substitute(&bindings, None);
                            let mut unresolved = HashSet::new();
                            cand.collect_type_params(&en_tp_set, &mut unresolved);
                            let exp_a = if unresolved.is_empty() {
                                Some(cand)
                            } else {
                                None
                            };
                            let (ma, aty, _) = self.mono_expr_expected(
                                fexpr,
                                exp_a.as_ref(),
                                subst,
                                self_ty,
                                orig_self_ty,
                                orig_bounds,
                                env,
                                orig_env,
                                depth,
                            )?;
                            unify_type(vt, &aty, &en.type_params, &mut bindings, fexpr.line)?;
                            mfields.push((fname.clone(), ma));
                        }
                        GEnumLitPayload::Struct(mfields)
                    }
                    _ => unreachable!(),
                };
                let concrete_args: Vec<GType> = en
                    .type_params
                    .iter()
                    .map(|tp| bindings[&tp.name].clone())
                    .collect();
                self.ensure_mono_enum(enum_name, &concrete_args, expr.line, depth + 1)?;
                let concrete_ty = GType::Named {
                    name: enum_name.clone(),
                    args: concrete_args,
                };
                let mangled = concrete_ty.mangle();
                (
                    GExprKind::EnumLit {
                        enum_name: mangled,
                        type_args: Vec::new(),
                        variant: variant.clone(),
                        payload: mpayload,
                    },
                    concrete_ty.clone(),
                    concrete_ty,
                )
            }
            GExprKind::Match { scrutinee, arms } => {
                let (mscrut, sty, osty) = self.mono_expr(
                    scrutinee,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let mut marms = Vec::with_capacity(arms.len());
                let mut res_ty: Option<GType> = expected.cloned();
                let mut orig_res_ty: Option<GType> = expected.cloned();
                for arm in arms {
                    env.push();
                    orig_env.push();
                    let mpat = self.mono_pattern(&arm.pattern, &sty, &osty, env, orig_env)?;
                    let (mbody, bty, obty) = self.mono_expr_expected(
                        &arm.body,
                        res_ty.as_ref(),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    let div = gexpr_diverges(&arm.body);
                    env.pop();
                    orig_env.pop();
                    if !div && res_ty.is_none() {
                        res_ty = Some(bty);
                        orig_res_ty = Some(obty);
                    }
                    marms.push(GMatchArm {
                        pattern: mpat,
                        body: mbody,
                        line: arm.line,
                    });
                }
                let final_ty = res_ty.unwrap_or(GType::Unit);
                let final_orig = orig_res_ty.unwrap_or_else(|| final_ty.clone());
                (
                    GExprKind::Match {
                        scrutinee: Box::new(mscrut),
                        arms: marms,
                    },
                    final_ty,
                    final_orig,
                )
            }
            GExprKind::Tuple(elems) => {
                let mut mes = Vec::with_capacity(elems.len());
                let mut tys = Vec::with_capacity(elems.len());
                let mut otys = Vec::with_capacity(elems.len());
                for e in elems {
                    let (me, et, oet) = self.mono_expr(
                        e,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    mes.push(me);
                    tys.push(et);
                    otys.push(oet);
                }
                (GExprKind::Tuple(mes), GType::Tuple(tys), GType::Tuple(otys))
            }
            GExprKind::StructLit {
                name,
                type_args,
                fields,
            } => {
                let st = self.structs[name];
                let mut mfields = Vec::with_capacity(fields.len());
                let mut bindings: HashMap<String, GType> = HashMap::new();
                for (tp, ta) in st.type_params.iter().zip(type_args.iter()) {
                    bindings.insert(tp.name.clone(), ta.substitute(subst, self_ty));
                }
                let st_tp_set: HashSet<&str> =
                    st.type_params.iter().map(|p| p.name.as_str()).collect();
                for (fname, fexpr) in fields {
                    let exp_field = st.fields.iter().find(|(n, _, _)| n == fname).and_then(
                        |(_, expected_fty, _)| {
                            let cand = expected_fty.substitute(&bindings, None);
                            let mut unresolved = HashSet::new();
                            cand.collect_type_params(&st_tp_set, &mut unresolved);
                            if unresolved.is_empty() {
                                Some(cand)
                            } else {
                                None
                            }
                        },
                    );
                    let (me, fty, _) = self.mono_expr_expected(
                        fexpr,
                        exp_field.as_ref(),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    if let Some((_, expected_fty, _)) =
                        st.fields.iter().find(|(n, _, _)| n == fname)
                    {
                        unify_type(
                            expected_fty,
                            &fty,
                            &st.type_params,
                            &mut bindings,
                            fexpr.line,
                        )?;
                    }
                    mfields.push((fname.clone(), me));
                }
                let concrete_args: Vec<GType> = st
                    .type_params
                    .iter()
                    .map(|tp| bindings[&tp.name].clone())
                    .collect();
                self.ensure_mono_struct(name, &concrete_args, expr.line, depth + 1)?;
                let concrete_ty = GType::Named {
                    name: name.clone(),
                    args: concrete_args,
                };
                let mangled = concrete_ty.mangle();
                (
                    GExprKind::StructLit {
                        name: mangled,
                        type_args: Vec::new(),
                        fields: mfields,
                    },
                    concrete_ty.clone(),
                    concrete_ty,
                )
            }
            GExprKind::Call { .. } => unreachable!("handled by mono_expr_expected"),
            GExprKind::MethodCall {
                recv, method, args, ..
            } => self.mono_method_call(
                recv,
                method,
                args,
                expr.line,
                subst,
                self_ty,
                orig_self_ty,
                orig_bounds,
                env,
                orig_env,
                depth,
            )?,
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let (mc, _, _) = self.mono_expr(
                    cond,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let (mt, then_ty) = self.mono_block_expected(
                    then_branch,
                    expected,
                    subst,
                    self_ty,
                    orig_self_ty,
                    orig_bounds,
                    env,
                    orig_env,
                    depth,
                )?;
                let (me, else_ty) = if let Some(eb) = else_branch {
                    let (mb, ety) = self.mono_block_expected(
                        eb,
                        expected,
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?;
                    (Some(mb), Some(ety))
                } else {
                    (None, None)
                };
                let rty = if gblock_always_returns(then_branch) {
                    else_ty.unwrap_or(GType::Unit)
                } else {
                    then_ty
                };
                (
                    GExprKind::If {
                        cond: Box::new(mc),
                        then_branch: mt,
                        else_branch: me,
                    },
                    rty.clone(),
                    rty,
                )
            }
        };
        Ok((
            GExpr {
                line: expr.line,
                kind,
            },
            ty,
            orig_ty,
        ))
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn mono_method_call(
        &mut self,
        recv: &GExpr,
        method: &str,
        args: &[GExpr],
        line: usize,
        subst: &HashMap<String, GType>,
        self_ty: Option<&GType>,
        orig_self_ty: Option<&GType>,
        orig_bounds: &HashMap<String, Vec<String>>,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
        depth: usize,
    ) -> GResult<(GExprKind, GType, GType)> {
        let (mrecv, rty, orty) = self.mono_expr(
            recv,
            subst,
            self_ty,
            orig_self_ty,
            orig_bounds,
            env,
            orig_env,
            depth,
        )?;
        if let Some((_, exp_args, ret_ty, bm)) = self
            .refinement_method_sig(&rty, method)
            .or_else(|| builtin_method_sig(&rty, method))
        {
            let mut margs = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                margs.push(
                    self.mono_expr_expected(
                        a,
                        exp_args.get(i),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?
                    .0,
                );
            }
            let orig_ret = self
                .refinement_method_sig(&orty, method)
                .or_else(|| builtin_method_sig(&orty, method))
                .map(|(_, _, rt, _)| rt)
                .unwrap_or_else(|| ret_ty.clone());
            Ok((
                GExprKind::MethodCall {
                    recv: Box::new(mrecv),
                    method: method.to_string(),
                    args: margs,
                    resolved_trait: None,
                    builtin: Some(bm),
                },
                ret_ty,
                orig_ret,
            ))
        } else {
            // Resolve using the ORIGINAL (pre-substitution) receiver type & bounds FIRST
            // so `fn f<T: A>(x: T) { x.m(); }` preserves trait `A` even when concrete `C`
            // implements both `A::m` and `B::m`!
            let (trait_name, sig) = self
                .resolve_method_sig(&orty, method, orig_bounds, line)
                .or_else(|_| {
                    let empty = HashMap::new();
                    self.resolve_method_sig(&rty, method, &empty, line)
                })?;
            let empty_subst = HashMap::new();
            let mut margs = Vec::with_capacity(args.len());
            for (i, a) in args.iter().enumerate() {
                let exp_a = sig
                    .params
                    .get(i)
                    .map(|(_, pt)| pt.substitute(&empty_subst, Some(&rty)));
                margs.push(
                    self.mono_expr_expected(
                        a,
                        exp_a.as_ref(),
                        subst,
                        self_ty,
                        orig_self_ty,
                        orig_bounds,
                        env,
                        orig_env,
                        depth,
                    )?
                    .0,
                );
            }
            self.ensure_concrete_bound(&rty, &trait_name, line, depth + 1)?;
            let ret_ty = sig.ret.substitute(&HashMap::new(), Some(&rty));
            let self_mode = sig.self_mode;
            Ok((
                GExprKind::MethodCall {
                    recv: Box::new(mrecv),
                    method: method.to_string(),
                    args: margs,
                    resolved_trait: Some((rty.clone(), trait_name, self_mode)),
                    builtin: None,
                },
                ret_ty.clone(),
                ret_ty,
            ))
        }
    }

    fn mono_pattern(
        &self,
        pat: &GPattern,
        ty: &GType,
        orig_ty: &GType,
        env: &mut ScopeEnv,
        orig_env: &mut ScopeEnv,
    ) -> GResult<GPattern> {
        match pat {
            GPattern::Wildcard => Ok(GPattern::Wildcard),
            GPattern::Bool(b) => Ok(GPattern::Bool(*b)),
            GPattern::Int {
                negative, value, ..
            } => Ok(GPattern::Int {
                negative: *negative,
                value: *value,
                ty: Some(ty.clone()),
            }),
            GPattern::None => Ok(GPattern::None),
            GPattern::Binding(name) => {
                env.insert(
                    name.clone(),
                    LocalVar {
                        ty: ty.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
                orig_env.insert(
                    name.clone(),
                    LocalVar {
                        ty: orig_ty.clone(),
                        mutable: false,
                        decl_line: 0,
                    },
                );
                Ok(GPattern::Binding(name.clone()))
            }
            GPattern::Some(inner) => {
                let elem = match ty {
                    GType::Option(e) => e.as_ref(),
                    _ => &GType::Unit,
                };
                let oelem = match orig_ty {
                    GType::Option(e) => e.as_ref(),
                    _ => elem,
                };
                Ok(GPattern::Some(Box::new(
                    self.mono_pattern(inner, elem, oelem, env, orig_env)?,
                )))
            }
            GPattern::Ok(inner) => {
                let ok_ty = match ty {
                    GType::Result(o, _) => o.as_ref(),
                    _ => &GType::Unit,
                };
                let ook_ty = match orig_ty {
                    GType::Result(o, _) => o.as_ref(),
                    _ => ok_ty,
                };
                Ok(GPattern::Ok(Box::new(
                    self.mono_pattern(inner, ok_ty, ook_ty, env, orig_env)?,
                )))
            }
            GPattern::Err(inner) => {
                let err_ty = match ty {
                    GType::Result(_, e) => e.as_ref(),
                    _ => &GType::Unit,
                };
                let oerr_ty = match orig_ty {
                    GType::Result(_, e) => e.as_ref(),
                    _ => err_ty,
                };
                Ok(GPattern::Err(Box::new(
                    self.mono_pattern(inner, err_ty, oerr_ty, env, orig_env)?,
                )))
            }
            GPattern::Enum {
                enum_name,
                variant,
                payload,
            } => {
                let en = self.enums[enum_name];
                let vdef = en.variants.iter().find(|v| v.name == *variant).unwrap();
                let ty_args = match ty {
                    GType::Named { args, .. } => args.as_slice(),
                    _ => &[],
                };
                let orig_args = match orig_ty {
                    GType::Named { args, .. } => args.as_slice(),
                    _ => ty_args,
                };
                let subst: HashMap<String, GType> = en
                    .type_params
                    .iter()
                    .zip(ty_args.iter())
                    .map(|(tp, a)| (tp.name.clone(), a.clone()))
                    .collect();
                let osubst: HashMap<String, GType> = en
                    .type_params
                    .iter()
                    .zip(orig_args.iter())
                    .map(|(tp, a)| (tp.name.clone(), a.clone()))
                    .collect();
                let mpayload = match (&vdef.kind, payload) {
                    (GVariantKind::Unit, GPatPayload::Unit) => GPatPayload::Unit,
                    (GVariantKind::Tuple(vtys), GPatPayload::Tuple(pats)) => {
                        let mut mpats = Vec::with_capacity(pats.len());
                        for (p, vt) in pats.iter().zip(vtys.iter()) {
                            let ft = vt.substitute(&subst, None);
                            let oft = vt.substitute(&osubst, None);
                            mpats.push(self.mono_pattern(p, &ft, &oft, env, orig_env)?);
                        }
                        GPatPayload::Tuple(mpats)
                    }
                    (GVariantKind::Struct(vfields), GPatPayload::Struct(pfields)) => {
                        let mut mpfields = Vec::with_capacity(pfields.len());
                        for (fname, fpat) in pfields {
                            let vt = &vfields.iter().find(|(n, _, _)| n == fname).unwrap().1;
                            let ft = vt.substitute(&subst, None);
                            let oft = vt.substitute(&osubst, None);
                            mpfields.push((
                                fname.clone(),
                                self.mono_pattern(fpat, &ft, &oft, env, orig_env)?,
                            ));
                        }
                        GPatPayload::Struct(mpfields)
                    }
                    _ => GPatPayload::Unit,
                };
                Ok(GPattern::Enum {
                    enum_name: ty.mangle(),
                    variant: variant.clone(),
                    payload: mpayload,
                })
            }
        }
    }
}

fn unify_type(
    pattern: &GType,
    actual: &GType,
    type_params: &[TypeParam],
    bindings: &mut HashMap<String, GType>,
    line: usize,
) -> GResult {
    match pattern {
        GType::Named { name, args }
            if args.is_empty() && type_params.iter().any(|tp| tp.name == *name) =>
        {
            if let Some(prev) = bindings.get(name) {
                if prev != actual {
                    return Err(Diagnostic::new(
                        "E-TYPE",
                        line,
                        format!(
                            "conflicting type arguments for `{name}`: `{prev:?}` vs `{actual:?}`"
                        ),
                    ));
                }
            } else {
                bindings.insert(name.clone(), actual.clone());
            }
            Ok(())
        }
        GType::Named {
            name: pn,
            args: pargs,
        } => {
            if let GType::Named {
                name: an,
                args: aargs,
            } = actual
                && pn == an
                && pargs.len() == aargs.len()
            {
                for (p, a) in pargs.iter().zip(aargs.iter()) {
                    unify_type(p, a, type_params, bindings, line)?;
                }
                return Ok(());
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Tuple(pe) => {
            if let GType::Tuple(ae) = actual
                && pe.len() == ae.len()
            {
                for (p, a) in pe.iter().zip(ae.iter()) {
                    unify_type(p, a, type_params, bindings, line)?;
                }
                return Ok(());
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Chan(pe) => {
            if let GType::Chan(ae) = actual {
                return unify_type(pe, ae, type_params, bindings, line);
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Vec(pe) => {
            if let GType::Vec(ae) = actual {
                return unify_type(pe, ae, type_params, bindings, line);
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Option(pe) => {
            if let GType::Option(ae) = actual {
                return unify_type(pe, ae, type_params, bindings, line);
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Map(pk, pv) => {
            if let GType::Map(ak, av) = actual {
                unify_type(pk, ak, type_params, bindings, line)?;
                return unify_type(pv, av, type_params, bindings, line);
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        GType::Result(po, pe) => {
            if let GType::Result(ao, ae) = actual {
                unify_type(po, ao, type_params, bindings, line)?;
                return unify_type(pe, ae, type_params, bindings, line);
            }
            Err(Diagnostic::new(
                "E-TYPE",
                line,
                format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
            ))
        }
        _ => {
            if pattern != actual {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("type mismatch: expected `{pattern:?}`, found `{actual:?}`"),
                ));
            }
            Ok(())
        }
    }
}

fn match_pattern(
    pattern: &GType,
    concrete: &GType,
    tp_set: &HashSet<&str>,
    subst: &mut HashMap<String, GType>,
) -> bool {
    match pattern {
        GType::Named { name, args } if args.is_empty() && tp_set.contains(name.as_str()) => {
            if let Some(prev) = subst.get(name) {
                prev == concrete
            } else {
                subst.insert(name.clone(), concrete.clone());
                true
            }
        }
        GType::Named {
            name: pn,
            args: pargs,
        } => {
            if let GType::Named {
                name: cn,
                args: cargs,
            } = concrete
            {
                pn == cn
                    && pargs.len() == cargs.len()
                    && pargs
                        .iter()
                        .zip(cargs.iter())
                        .all(|(p, c)| match_pattern(p, c, tp_set, subst))
            } else {
                false
            }
        }
        GType::Tuple(pe) => {
            if let GType::Tuple(ce) = concrete {
                pe.len() == ce.len()
                    && pe
                        .iter()
                        .zip(ce.iter())
                        .all(|(p, c)| match_pattern(p, c, tp_set, subst))
            } else {
                false
            }
        }
        GType::Chan(pe) => {
            if let GType::Chan(ce) = concrete {
                match_pattern(pe, ce, tp_set, subst)
            } else {
                false
            }
        }
        GType::Vec(pe) => {
            if let GType::Vec(ce) = concrete {
                match_pattern(pe, ce, tp_set, subst)
            } else {
                false
            }
        }
        GType::Option(pe) => {
            if let GType::Option(ce) = concrete {
                match_pattern(pe, ce, tp_set, subst)
            } else {
                false
            }
        }
        GType::Map(pk, pv) => {
            if let GType::Map(ck, cv) = concrete {
                match_pattern(pk, ck, tp_set, subst) && match_pattern(pv, cv, tp_set, subst)
            } else {
                false
            }
        }
        GType::Result(po, pe) => {
            if let GType::Result(co, ce) = concrete {
                match_pattern(po, co, tp_set, subst) && match_pattern(pe, ce, tp_set, subst)
            } else {
                false
            }
        }
        _ => pattern == concrete,
    }
}

/// Resolves built-in method signatures on `String`, `Vec<T>`, `Map<K, V>`,
/// `Option<T>`, `Result<T, E>`, and `Bytes`.
///
/// Returns `(needs_mut, expected_arg_types, return_type, builtin_lowering)`.
fn builtin_method_sig(
    recv_ty: &GType,
    method: &str,
) -> Option<(bool, Vec<GType>, GType, BuiltinMethod)> {
    match recv_ty {
        GType::U64 | GType::I32 | GType::I64 => match method {
            "saturating_add" => Some((
                false,
                vec![recv_ty.clone()],
                recv_ty.clone(),
                BuiltinMethod::IntSaturatingAdd,
            )),
            "saturating_sub" => Some((
                false,
                vec![recv_ty.clone()],
                recv_ty.clone(),
                BuiltinMethod::IntSaturatingSub,
            )),
            "wrapping_add" => Some((
                false,
                vec![recv_ty.clone()],
                recv_ty.clone(),
                BuiltinMethod::IntWrappingAdd,
            )),
            "wrapping_sub" => Some((
                false,
                vec![recv_ty.clone()],
                recv_ty.clone(),
                BuiltinMethod::IntWrappingSub,
            )),
            "wrapping_mul" => Some((
                false,
                vec![recv_ty.clone()],
                recv_ty.clone(),
                BuiltinMethod::IntWrappingMul,
            )),
            "checked_add" => Some((
                false,
                vec![recv_ty.clone()],
                GType::Option(Box::new(recv_ty.clone())),
                BuiltinMethod::IntCheckedAdd,
            )),
            "checked_sub" => Some((
                false,
                vec![recv_ty.clone()],
                GType::Option(Box::new(recv_ty.clone())),
                BuiltinMethod::IntCheckedSub,
            )),
            "checked_mul" => Some((
                false,
                vec![recv_ty.clone()],
                GType::Option(Box::new(recv_ty.clone())),
                BuiltinMethod::IntCheckedMul,
            )),
            "checked_div" => Some((
                false,
                vec![recv_ty.clone()],
                GType::Option(Box::new(recv_ty.clone())),
                BuiltinMethod::IntCheckedDiv,
            )),
            "checked_rem" => Some((
                false,
                vec![recv_ty.clone()],
                GType::Option(Box::new(recv_ty.clone())),
                BuiltinMethod::IntCheckedRem,
            )),
            "try_to_i32" => Some((
                false,
                vec![],
                GType::Option(Box::new(GType::I32)),
                BuiltinMethod::IntTryToI32,
            )),
            "try_to_i64" => Some((
                false,
                vec![],
                GType::Option(Box::new(GType::I64)),
                BuiltinMethod::IntTryToI64,
            )),
            "try_to_u64" => Some((
                false,
                vec![],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::IntTryToU64,
            )),
            _ => None,
        },
        GType::Str => match method {
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::LenAsU64)),
            "is_empty" => Some((false, vec![], GType::Bool, BuiltinMethod::StrIsEmpty)),
            "contains" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrContains,
            )),
            "starts_with" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrStartsWith,
            )),
            "ends_with" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrEndsWith,
            )),
            "to_ascii_lowercase" => Some((
                false,
                vec![],
                GType::String,
                BuiltinMethod::StrToAsciiLowercase,
            )),
            "as_bytes" => Some((false, vec![], GType::Bytes, BuiltinMethod::StrAsBytes)),
            "trim" => Some((false, vec![], GType::String, BuiltinMethod::StrTrim)),
            "eq_ignore_ascii_case" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrEqIgnoreAsciiCase,
            )),
            "to_string" => Some((false, vec![], GType::String, BuiltinMethod::StrToString)),
            _ => None,
        },
        GType::String => match method {
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::LenAsU64)),
            "is_empty" => Some((false, vec![], GType::Bool, BuiltinMethod::StrIsEmpty)),
            "push_str" => Some((
                true,
                vec![GType::Str],
                GType::Unit,
                BuiltinMethod::StringPushStr,
            )),
            "contains" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrContains,
            )),
            "starts_with" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrStartsWith,
            )),
            "ends_with" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrEndsWith,
            )),
            "to_ascii_lowercase" => Some((
                false,
                vec![],
                GType::String,
                BuiltinMethod::StrToAsciiLowercase,
            )),
            "as_bytes" => Some((false, vec![], GType::Bytes, BuiltinMethod::StrAsBytes)),
            "trim" => Some((false, vec![], GType::String, BuiltinMethod::StrTrim)),
            "eq_ignore_ascii_case" => Some((
                false,
                vec![GType::Str],
                GType::Bool,
                BuiltinMethod::StrEqIgnoreAsciiCase,
            )),
            "to_string" => Some((false, vec![], GType::String, BuiltinMethod::StrToString)),
            _ => None,
        },
        GType::WaitGroup => match method {
            "add" => Some((false, vec![GType::U64], GType::Unit, BuiltinMethod::WgAdd)),
            "done" => Some((false, vec![], GType::Unit, BuiltinMethod::WgDone)),
            "wait" => Some((false, vec![], GType::Unit, BuiltinMethod::WgWait)),
            "clone" => Some((false, vec![], GType::WaitGroup, BuiltinMethod::WgClone)),
            _ => None,
        },
        GType::AtomicU64 => match method {
            "load" => Some((false, vec![], GType::U64, BuiltinMethod::AtomicLoad)),
            "store" => Some((
                false,
                vec![GType::U64],
                GType::Unit,
                BuiltinMethod::AtomicStore,
            )),
            "add" => Some((
                false,
                vec![GType::U64],
                GType::U64,
                BuiltinMethod::AtomicAdd,
            )),
            "sub" => Some((
                false,
                vec![GType::U64],
                GType::U64,
                BuiltinMethod::AtomicSub,
            )),
            "cas" => Some((
                false,
                vec![GType::U64, GType::U64],
                GType::Bool,
                BuiltinMethod::AtomicCas,
            )),
            "clone" => Some((false, vec![], GType::AtomicU64, BuiltinMethod::AtomicClone)),
            _ => None,
        },
        GType::Chan(elem) => match method {
            "send" => Some((
                false,
                vec![(**elem).clone()],
                GType::Bool,
                BuiltinMethod::ChanSend,
            )),
            "try_send" => Some((
                false,
                vec![(**elem).clone()],
                GType::Bool,
                BuiltinMethod::ChanTrySend,
            )),
            "recv" => Some((
                false,
                vec![],
                GType::Option(elem.clone()),
                BuiltinMethod::ChanRecv,
            )),
            "try_recv" => Some((
                false,
                vec![],
                GType::Option(elem.clone()),
                BuiltinMethod::ChanTryRecv,
            )),
            "close" => Some((false, vec![], GType::Unit, BuiltinMethod::ChanClose)),
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::ChanLen)),
            "is_closed" => Some((false, vec![], GType::Bool, BuiltinMethod::ChanIsClosed)),
            "clone" => Some((
                false,
                vec![],
                GType::Chan(elem.clone()),
                BuiltinMethod::ChanClone,
            )),
            _ => None,
        },
        GType::Vec(elem) => match method {
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::LenAsU64)),
            "capacity" => Some((false, vec![], GType::U64, BuiltinMethod::CapAsU64)),
            "is_empty" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "push" => Some((
                true,
                vec![(**elem).clone()],
                GType::Unit,
                BuiltinMethod::Plain,
            )),
            "pop" => Some((
                true,
                vec![],
                GType::Option(elem.clone()),
                BuiltinMethod::Plain,
            )),
            "get" => Some((
                false,
                vec![GType::U64],
                GType::Option(elem.clone()),
                BuiltinMethod::VecGet,
            )),
            "reserve" => Some((
                true,
                vec![GType::U64],
                GType::Unit,
                BuiltinMethod::VecReserve,
            )),
            "clear" => Some((true, vec![], GType::Unit, BuiltinMethod::Plain)),
            _ => None,
        },
        GType::Map(k, v) => match method {
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::LenAsU64)),
            "is_empty" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "insert" => Some((
                true,
                vec![(**k).clone(), (**v).clone()],
                GType::Option(v.clone()),
                BuiltinMethod::Plain,
            )),
            "get" => Some((
                false,
                vec![(**k).clone()],
                GType::Option(v.clone()),
                BuiltinMethod::MapGet,
            )),
            "remove" => Some((
                true,
                vec![(**k).clone()],
                GType::Option(v.clone()),
                BuiltinMethod::MapRemove,
            )),
            "contains_key" => Some((
                false,
                vec![(**k).clone()],
                GType::Bool,
                BuiltinMethod::MapContainsKey,
            )),
            "clear" => Some((true, vec![], GType::Unit, BuiltinMethod::Plain)),
            _ => None,
        },
        GType::Option(elem) => match method {
            "is_some" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "is_none" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "unwrap_or" => Some((
                false,
                vec![(**elem).clone()],
                (**elem).clone(),
                BuiltinMethod::Plain,
            )),
            _ => None,
        },
        GType::Result(ok, _) => match method {
            "is_ok" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "is_err" => Some((false, vec![], GType::Bool, BuiltinMethod::Plain)),
            "unwrap_or" => Some((
                false,
                vec![(**ok).clone()],
                (**ok).clone(),
                BuiltinMethod::Plain,
            )),
            _ => None,
        },
        GType::Bytes => match method {
            "len" => Some((false, vec![], GType::U64, BuiltinMethod::LenAsU64)),
            "capacity" => Some((false, vec![], GType::U64, BuiltinMethod::CapAsU64)),
            "is_empty" => Some((false, vec![], GType::Bool, BuiltinMethod::BytesIsEmpty)),
            "push_byte" => Some((
                true,
                vec![GType::U64],
                GType::Unit,
                BuiltinMethod::BytesPushByte,
            )),
            "extend_str" => Some((
                true,
                vec![GType::Str],
                GType::Unit,
                BuiltinMethod::BytesExtendStr,
            )),
            "get_byte" => Some((
                false,
                vec![GType::U64],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::BytesGetByte,
            )),
            "find_byte" => Some((
                false,
                vec![GType::U64, GType::U64],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::BytesFindByte,
            )),
            "find_byte2" => Some((
                false,
                vec![GType::U64, GType::U64, GType::U64],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::BytesFindByte2,
            )),
            "rfind_byte" => Some((
                false,
                vec![GType::U64, GType::U64, GType::U64],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::BytesRfindByte,
            )),
            "count_byte" => Some((
                false,
                vec![GType::U64, GType::U64, GType::U64],
                GType::U64,
                BuiltinMethod::BytesCountByte,
            )),
            "find_json_escape" => Some((
                false,
                vec![GType::U64],
                GType::Option(Box::new(GType::U64)),
                BuiltinMethod::BytesFindJsonEscape,
            )),
            "to_ascii_lowercase" => Some((
                false,
                vec![],
                GType::Bytes,
                BuiltinMethod::BytesToAsciiLowercase,
            )),
            "contains" => Some((
                false,
                vec![GType::Bytes],
                GType::Bool,
                BuiltinMethod::BytesContains,
            )),
            "starts_with" => Some((
                false,
                vec![GType::Bytes],
                GType::Bool,
                BuiltinMethod::BytesStartsWith,
            )),
            "ends_with" => Some((
                false,
                vec![GType::Bytes],
                GType::Bool,
                BuiltinMethod::BytesEndsWith,
            )),
            "reserve" => Some((
                true,
                vec![GType::U64],
                GType::Unit,
                BuiltinMethod::VecReserve,
            )),
            "clear" => Some((true, vec![], GType::Unit, BuiltinMethod::Plain)),
            _ => None,
        },
        _ => None,
    }
}

fn is_untyped_int_expr(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::Int(_) => true,
        GExprKind::UnaryNeg(inner) => matches!(inner.kind, GExprKind::Int(_)),
        _ => false,
    }
}

fn is_bad_shift(amount: &GExpr, width: u64) -> bool {
    match &amount.kind {
        GExprKind::Int(n) => *n >= width,
        GExprKind::UnaryNeg(inner) => matches!(inner.kind, GExprKind::Int(n) if n != 0),
        _ => false,
    }
}

fn is_zero_literal(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::Int(n) => *n == 0,
        GExprKind::UnaryNeg(inner) => matches!(inner.kind, GExprKind::Int(0)),
        _ => false,
    }
}

fn signed_lit_i128(negative: bool, value: u64) -> i128 {
    if negative {
        -(i128::from(value))
    } else {
        i128::from(value)
    }
}

fn check_pos_int_lit(value: u64, expected: Option<&GType>, line: usize) -> GResult<GType> {
    match expected {
        Some(GType::I32) => {
            if value > i32::MAX as u64 {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("integer literal `{value}` out of range for `i32`"),
                ));
            }
            Ok(GType::I32)
        }
        Some(GType::I64) => {
            if value > i64::MAX as u64 {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("integer literal `{value}` out of range for `i64`"),
                ));
            }
            Ok(GType::I64)
        }
        _ => Ok(GType::U64),
    }
}

fn check_neg_int_lit(value: u64, expected: Option<&GType>, line: usize) -> GResult<GType> {
    match expected {
        Some(GType::U64) => Err(Diagnostic::new(
            "E-TYPE",
            line,
            "cannot apply unary `-` to unsigned `u64` literal",
        )),
        Some(GType::I32) => {
            if value > (i32::MAX as u64) + 1 {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("negative integer literal `-{value}` out of range for `i32`"),
                ));
            }
            Ok(GType::I32)
        }
        Some(GType::I64) | None => {
            if value > (i64::MAX as u64) + 1 {
                return Err(Diagnostic::new(
                    "E-TYPE",
                    line,
                    format!("negative integer literal `-{value}` out of range for `i64`"),
                ));
            }
            Ok(GType::I64)
        }
        Some(other) => Err(Diagnostic::new(
            "E-TYPE",
            line,
            format!("negative integer literal cannot have type `{other:?}`"),
        )),
    }
}

fn gexpr_always_returns(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::If {
            then_branch,
            else_branch: Some(eb),
            ..
        } => gblock_always_returns(then_branch) && gblock_always_returns(eb),
        GExprKind::Block(blk) => gblock_always_returns(blk),
        GExprKind::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| gexpr_always_returns(&a.body))
        }
        _ => false,
    }
}

fn gblock_always_returns(block: &GBlock) -> bool {
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Return(_) => return true,
            GStmtKind::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } if gblock_always_returns(then_branch) && gblock_always_returns(eb) => return true,
            GStmtKind::Expr(e) if gexpr_always_returns(e) => return true,
            _ => {}
        }
    }
    block.tail.as_deref().is_some_and(gexpr_always_returns)
}

fn gexpr_diverges(expr: &GExpr) -> bool {
    match &expr.kind {
        GExprKind::If {
            then_branch,
            else_branch: Some(eb),
            ..
        } => gblock_diverges(then_branch) && gblock_diverges(eb),
        GExprKind::Block(blk) => gblock_diverges(blk),
        GExprKind::Match { arms, .. } => {
            !arms.is_empty() && arms.iter().all(|a| gexpr_diverges(&a.body))
        }
        _ => false,
    }
}

fn gblock_diverges(block: &GBlock) -> bool {
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Return(_) | GStmtKind::Break | GStmtKind::Continue => return true,
            GStmtKind::If {
                then_branch,
                else_branch: Some(eb),
                ..
            } if gblock_diverges(then_branch) && gblock_diverges(eb) => return true,
            GStmtKind::Expr(e) if gexpr_diverges(e) => return true,
            _ => {}
        }
    }
    block.tail.as_deref().is_some_and(gexpr_diverges)
}

fn find_mutated_outer_var(block: &GBlock, outer: &HashSet<String>) -> Option<String> {
    let mut locals: HashSet<String> = HashSet::new();
    find_mutated_outer_in_block(block, outer, &mut locals)
}

fn find_mutated_outer_in_block(
    block: &GBlock,
    outer: &HashSet<String>,
    locals: &mut HashSet<String>,
) -> Option<String> {
    let saved = locals.clone();
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Let { name, .. } => {
                locals.insert(name.clone());
            }
            GStmtKind::Assign { target, .. } => {
                if outer.contains(target) && !locals.contains(target) {
                    return Some(target.clone());
                }
            }
            GStmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                if let Some(m) = find_mutated_outer_in_block(then_branch, outer, locals) {
                    return Some(m);
                }
                if let Some(eb) = else_branch
                    && let Some(m) = find_mutated_outer_in_block(eb, outer, locals)
                {
                    return Some(m);
                }
            }
            GStmtKind::ForRange { var, body, .. } => {
                let mut inner = locals.clone();
                inner.insert(var.clone());
                if let Some(m) = find_mutated_outer_in_block(body, outer, &mut inner) {
                    return Some(m);
                }
            }
            GStmtKind::While { body, .. } => {
                if let Some(m) = find_mutated_outer_in_block(body, outer, locals) {
                    return Some(m);
                }
            }
            GStmtKind::Defer(body) | GStmtKind::Scope(body) | GStmtKind::Spawn { body, .. } => {
                if let Some(m) = find_mutated_outer_in_block(body, outer, locals) {
                    return Some(m);
                }
            }
            GStmtKind::Select { arms } => {
                for arm in arms {
                    let mut inner = locals.clone();
                    let body = match arm {
                        GSelectArm::Recv { binding, body, .. } => {
                            if let Some(b) = binding {
                                inner.insert(b.clone());
                            }
                            body
                        }
                        GSelectArm::Timeout { body, .. } | GSelectArm::Default { body, .. } => body,
                    };
                    if let Some(m) = find_mutated_outer_in_block(body, outer, &mut inner) {
                        return Some(m);
                    }
                }
            }
            _ => {}
        }
    }
    *locals = saved;
    None
}

fn collect_free_vars_block(
    block: &GBlock,
    bound: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    let mut lb = bound.clone();
    for s in &block.stmts {
        match &s.kind {
            GStmtKind::Let { name, init, .. } => {
                collect_free_vars_expr(init, &lb, seen, out);
                lb.insert(name.clone());
            }
            GStmtKind::Assign { target, value, .. } => {
                if !lb.contains(target) && seen.insert(target.clone()) {
                    out.push(target.clone());
                }
                collect_free_vars_expr(value, &lb, seen, out);
            }
            GStmtKind::Expr(e) => collect_free_vars_expr(e, &lb, seen, out),
            GStmtKind::Println(e) => collect_free_vars_expr(e, &lb, seen, out),
            GStmtKind::Return(opt) => {
                if let Some(e) = opt {
                    collect_free_vars_expr(e, &lb, seen, out);
                }
            }
            GStmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                collect_free_vars_expr(cond, &lb, seen, out);
                collect_free_vars_block(then_branch, &lb, seen, out);
                if let Some(eb) = else_branch {
                    collect_free_vars_block(eb, &lb, seen, out);
                }
            }
            GStmtKind::ForRange {
                var,
                start,
                end,
                body,
            } => {
                collect_free_vars_expr(start, &lb, seen, out);
                collect_free_vars_expr(end, &lb, seen, out);
                let mut inner = lb.clone();
                inner.insert(var.clone());
                collect_free_vars_block(body, &inner, seen, out);
            }
            GStmtKind::While { cond, body } => {
                collect_free_vars_expr(cond, &lb, seen, out);
                collect_free_vars_block(body, &lb, seen, out);
            }
            GStmtKind::Defer(b) | GStmtKind::Scope(b) | GStmtKind::Spawn { body: b, .. } => {
                collect_free_vars_block(b, &lb, seen, out)
            }
            GStmtKind::Select { arms } => {
                for arm in arms {
                    match arm {
                        GSelectArm::Recv {
                            chan,
                            binding,
                            body,
                            ..
                        } => {
                            collect_free_vars_expr(chan, &lb, seen, out);
                            let mut inner = lb.clone();
                            if let Some(b) = binding {
                                inner.insert(b.clone());
                            }
                            collect_free_vars_block(body, &inner, seen, out);
                        }
                        GSelectArm::Timeout { ms, body, .. } => {
                            collect_free_vars_expr(ms, &lb, seen, out);
                            collect_free_vars_block(body, &lb, seen, out);
                        }
                        GSelectArm::Default { body, .. } => {
                            collect_free_vars_block(body, &lb, seen, out)
                        }
                    }
                }
            }
            GStmtKind::Assert { cond } => collect_free_vars_expr(cond, &lb, seen, out),
            GStmtKind::AssertEq { left, right } => {
                collect_free_vars_expr(left, &lb, seen, out);
                collect_free_vars_expr(right, &lb, seen, out);
            }
            GStmtKind::Break | GStmtKind::Continue => {}
        }
    }
    if let Some(t) = &block.tail {
        collect_free_vars_expr(t, &lb, seen, out);
    }
}

fn collect_free_vars_expr(
    expr: &GExpr,
    bound: &HashSet<String>,
    seen: &mut HashSet<String>,
    out: &mut Vec<String>,
) {
    match &expr.kind {
        GExprKind::Var(n) => {
            if !bound.contains(n) && seen.insert(n.clone()) {
                out.push(n.clone());
            }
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
        | GExprKind::RefineConstNew { arg: base, .. } => collect_free_vars_expr(base, bound, seen, out),
        GExprKind::BinOp { left, right, .. }
        | GExprKind::SaturatingRangeCap {
            start: left,
            end: right,
            ..
        } => {
            collect_free_vars_expr(left, bound, seen, out);
            collect_free_vars_expr(right, bound, seen, out);
        }
        GExprKind::Tuple(es)
        | GExprKind::Call { args: es, .. }
        | GExprKind::StdCall { args: es, .. } => {
            for e in es {
                collect_free_vars_expr(e, bound, seen, out);
            }
        }
        GExprKind::StructLit { fields, .. } => {
            for (_, e) in fields {
                collect_free_vars_expr(e, bound, seen, out);
            }
        }
        GExprKind::EnumLit { payload, .. } => match payload {
            GEnumLitPayload::Unit => {}
            GEnumLitPayload::Tuple(es) => {
                for e in es {
                    collect_free_vars_expr(e, bound, seen, out);
                }
            }
            GEnumLitPayload::Struct(fs) => {
                for (_, e) in fs {
                    collect_free_vars_expr(e, bound, seen, out);
                }
            }
        },
        GExprKind::Match { scrutinee, arms } => {
            collect_free_vars_expr(scrutinee, bound, seen, out);
            for a in arms {
                let mut inner = bound.clone();
                collect_pat_bindings(&a.pattern, &mut inner);
                collect_free_vars_expr(&a.body, &inner, seen, out);
            }
        }
        GExprKind::Block(b) => collect_free_vars_block(b, bound, seen, out),
        GExprKind::MethodCall { recv, args, .. } => {
            collect_free_vars_expr(recv, bound, seen, out);
            for a in args {
                collect_free_vars_expr(a, bound, seen, out);
            }
        }
        GExprKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_free_vars_expr(cond, bound, seen, out);
            collect_free_vars_block(then_branch, bound, seen, out);
            if let Some(eb) = else_branch {
                collect_free_vars_block(eb, bound, seen, out);
            }
        }
        _ => {}
    }
}

fn collect_pat_bindings(pat: &GPattern, out: &mut HashSet<String>) {
    match pat {
        GPattern::Binding(n) => {
            out.insert(n.clone());
        }
        GPattern::Some(p) | GPattern::Ok(p) | GPattern::Err(p) => collect_pat_bindings(p, out),
        GPattern::Enum { payload, .. } => match payload {
            GPatPayload::Unit => {}
            GPatPayload::Tuple(ps) => {
                for p in ps {
                    collect_pat_bindings(p, out);
                }
            }
            GPatPayload::Struct(fs) => {
                for (_, p) in fs {
                    collect_pat_bindings(p, out);
                }
            }
        },
        _ => {}
    }
}

// ---------------------------------------------------------------- Wave E4B: Purity & Const Refinement Eval

fn is_concurrency_or_mutating_builtin(bm: BuiltinMethod) -> bool {
    matches!(
        bm,
        BuiltinMethod::VecReserve
            | BuiltinMethod::MapRemove
            | BuiltinMethod::BytesPushByte
            | BuiltinMethod::BytesExtendStr
            | BuiltinMethod::StringPushStr
            | BuiltinMethod::ChanSend
            | BuiltinMethod::ChanTrySend
            | BuiltinMethod::ChanRecv
            | BuiltinMethod::ChanTryRecv
            | BuiltinMethod::ChanClose
            | BuiltinMethod::WgAdd
            | BuiltinMethod::WgDone
            | BuiltinMethod::WgWait
            | BuiltinMethod::AtomicStore
            | BuiltinMethod::AtomicAdd
            | BuiltinMethod::AtomicSub
            | BuiltinMethod::AtomicCas
    )
}

fn is_concurrency_method_name(method: &str) -> bool {
    matches!(
        method,
        "send"
            | "try_send"
            | "recv"
            | "try_recv"
            | "close"
            | "add"
            | "sub"
            | "cas"
            | "done"
            | "wait"
            | "store"
            | "fetch_add"
            | "fetch_sub"
            | "compare_exchange"
    )
}

fn is_direct_mutating_method_name(method: &str) -> bool {
    is_concurrency_method_name(method)
        || matches!(
            method,
            "push"
                | "pop"
                | "clear"
                | "insert"
                | "remove"
                | "push_byte"
                | "extend_str"
                | "push_str"
                | "reserve"
        )
}

fn is_pure_builtin_method_name(method: &str) -> bool {
    matches!(
        method,
        "len"
            | "capacity"
            | "is_empty"
            | "get"
            | "get_byte"
            | "find_byte"
            | "find_byte2"
            | "rfind_byte"
            | "count_byte"
            | "find_json_escape"
            | "to_ascii_lowercase"
            | "contains"
            | "contains_key"
            | "starts_with"
            | "ends_with"
            | "as_bytes"
            | "trim"
            | "eq_ignore_ascii_case"
            | "to_string"
            | "as_str"
            | "into_inner"
            | "is_some"
            | "is_none"
            | "is_ok"
            | "is_err"
            | "unwrap_or"
            | "load"
            | "saturating_add"
            | "saturating_sub"
            | "wrapping_add"
            | "wrapping_sub"
            | "wrapping_mul"
            | "checked_add"
            | "checked_sub"
            | "checked_mul"
            | "checked_div"
            | "checked_rem"
            | "try_to_i32"
            | "try_to_i64"
            | "try_to_u64"
    )
}

impl<'a> Engine<'a> {
    fn check_expr_purity(
        &self,
        expr: &GExpr,
        kind: PureExprKind,
        default_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let code = match kind {
            PureExprKind::Refinement => "E-REFINE-002",
            PureExprKind::Contract => "E-CONTRACT-002",
        };
        let label = match kind {
            PureExprKind::Refinement => "refinement predicate",
            PureExprKind::Contract => "contract clause",
        };
        let line = if expr.line > 0 { expr.line } else { default_line };
        match &expr.kind {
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
            | GExprKind::NoneVal(_) => Ok(()),
            GExprKind::ChanNew(_, _) | GExprKind::WaitGroupNew | GExprKind::AtomicU64New(_) => {
                Err(Diagnostic::new(
                    code,
                    line,
                    format!("concurrency primitives are not allowed inside a pure {label}"),
                ))
            }
            GExprKind::FieldAccess { base, .. }
            | GExprKind::UnaryNot(base)
            | GExprKind::UnaryNeg(base)
            | GExprKind::Cast { expr: base, .. }
            | GExprKind::VecWithCapacity(_, base)
            | GExprKind::BytesWithCapacity(base)
            | GExprKind::SomeVal(base)
            | GExprKind::OkVal(base)
            | GExprKind::ErrVal(base)
            | GExprKind::RefineCheck { arg: base, .. }
            | GExprKind::RefineConstNew { arg: base, .. } => {
                self.check_expr_purity(base, kind, line, visited)
            }
            GExprKind::BinOp { left, right, .. }
            | GExprKind::SaturatingRangeCap {
                start: left,
                end: right,
                ..
            } => {
                self.check_expr_purity(left, kind, line, visited)?;
                self.check_expr_purity(right, kind, line, visited)
            }
            GExprKind::Tuple(es) => {
                for e in es {
                    self.check_expr_purity(e, kind, line, visited)?;
                }
                Ok(())
            }
            GExprKind::Call { callee, args, .. } => {
                for a in args {
                    self.check_expr_purity(a, kind, line, visited)?;
                }
                self.check_callee_purity(callee, kind, line, visited)
            }
            GExprKind::StdCall { module, func, args } => {
                if module == "testing" {
                    return Err(Diagnostic::new(
                        code,
                        line,
                        format!(
                            "`std::testing::{func}` is stateful and not allowed inside a pure {label}"
                        ),
                    ));
                }
                if let Some(cap) =
                    crate::stdlib::lookup_std_fn(module, func).and_then(|s| s.required_cap)
                {
                    return Err(Diagnostic::new(
                        code,
                        line,
                        format!(
                            "`std::{module}::{func}` requires capability `{cap}` and is not allowed inside a pure {label}"
                        ),
                    ));
                }
                for a in args {
                    self.check_expr_purity(a, kind, line, visited)?;
                }
                Ok(())
            }
            GExprKind::StructLit { fields, .. } => {
                for (_, e) in fields {
                    self.check_expr_purity(e, kind, line, visited)?;
                }
                Ok(())
            }
            GExprKind::EnumLit { payload, .. } => match payload {
                GEnumLitPayload::Unit => Ok(()),
                GEnumLitPayload::Tuple(es) => {
                    for e in es {
                        self.check_expr_purity(e, kind, line, visited)?;
                    }
                    Ok(())
                }
                GEnumLitPayload::Struct(fs) => {
                    for (_, e) in fs {
                        self.check_expr_purity(e, kind, line, visited)?;
                    }
                    Ok(())
                }
            },
            GExprKind::MethodCall {
                recv,
                method,
                args,
                resolved_trait,
                builtin,
            } => {
                if builtin.is_some_and(is_concurrency_or_mutating_builtin)
                    || (resolved_trait.is_none() && is_direct_mutating_method_name(method))
                {
                    return Err(Diagnostic::new(
                        code,
                        line,
                        format!(
                            "mutating/effectful method `{method}` is not allowed inside a pure {label}"
                        ),
                    ));
                }
                self.check_expr_purity(recv, kind, line, visited)?;
                for a in args {
                    self.check_expr_purity(a, kind, line, visited)?;
                }
                self.check_method_callee_purity(
                    method,
                    resolved_trait.as_ref(),
                    kind,
                    line,
                    visited,
                )
            }
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr_purity(cond, kind, line, visited)?;
                self.check_block_purity(then_branch, kind, line, visited)?;
                if let Some(eb) = else_branch {
                    self.check_block_purity(eb, kind, line, visited)?;
                }
                Ok(())
            }
            GExprKind::Match { scrutinee, arms } => {
                self.check_expr_purity(scrutinee, kind, line, visited)?;
                for a in arms {
                    self.check_expr_purity(&a.body, kind, a.line, visited)?;
                }
                Ok(())
            }
            GExprKind::Block(b) => self.check_block_purity(b, kind, line, visited),
        }
    }

    fn check_block_purity(
        &self,
        block: &GBlock,
        kind: PureExprKind,
        default_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let code = match kind {
            PureExprKind::Refinement => "E-REFINE-002",
            PureExprKind::Contract => "E-CONTRACT-002",
        };
        let label = match kind {
            PureExprKind::Refinement => "refinement predicate",
            PureExprKind::Contract => "contract clause",
        };
        for s in &block.stmts {
            match &s.kind {
                GStmtKind::Let { init, .. } => {
                    self.check_expr_purity(init, kind, s.line, visited)?;
                }
                GStmtKind::Expr(e) => {
                    self.check_expr_purity(e, kind, s.line, visited)?;
                }
                GStmtKind::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    self.check_expr_purity(cond, kind, s.line, visited)?;
                    self.check_block_purity(then_branch, kind, s.line, visited)?;
                    if let Some(eb) = else_branch {
                        self.check_block_purity(eb, kind, s.line, visited)?;
                    }
                }
                _ => {
                    return Err(Diagnostic::new(
                        code,
                        s.line,
                        format!(
                            "side-effecting or control-flow statement is not allowed inside a pure {label}"
                        ),
                    ));
                }
            }
        }
        if let Some(tail) = &block.tail {
            self.check_expr_purity(tail, kind, default_line, visited)?;
        }
        Ok(())
    }

    fn check_callee_purity(
        &self,
        callee: &str,
        kind: PureExprKind,
        call_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let key = format!("fn:{callee}");
        if !visited.insert(key) {
            return Ok(());
        }
        if let Some(f) = self.fns.get(callee) {
            self.check_helper_block_purity(&f.body, callee, kind, call_line, visited)?;
        }
        Ok(())
    }

    fn check_method_callee_purity(
        &self,
        method: &str,
        resolved_trait: Option<&(GType, String, SelfMode)>,
        kind: PureExprKind,
        call_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let code = match kind {
            PureExprKind::Refinement => "E-REFINE-002",
            PureExprKind::Contract => "E-CONTRACT-002",
        };
        let label = match kind {
            PureExprKind::Refinement => "refinement predicate",
            PureExprKind::Contract => "contract clause",
        };
        if let Some((target_ty, trait_name, self_mode)) = resolved_trait {
            if *self_mode == SelfMode::MutRef {
                return Err(Diagnostic::new(
                    code,
                    call_line,
                    format!(
                        "mutating trait method `{trait_name}::{method}` is not allowed inside a pure {label}"
                    ),
                ));
            }
            let target_mangled = target_ty.mangle();
            for imp in self.impls {
                if imp.trait_name != *trait_name {
                    continue;
                }
                if let Some(m) = imp.methods.iter().find(|m| m.name == method) {
                    let key = format!("impl:{trait_name}:{target_mangled}::{}", m.name);
                    if visited.insert(key) {
                        self.check_helper_block_purity(
                            &m.body,
                            &format!("{trait_name}::{method}"),
                            kind,
                            call_line,
                            visited,
                        )?;
                    }
                }
            }
            return Ok(());
        }
        if is_pure_builtin_method_name(method) {
            return Ok(());
        }
        for imp in self.impls {
            if !self.impl_visible_from(imp, call_line) {
                continue;
            }
            if let Some(m) = imp.methods.iter().find(|m| m.name == method) {
                if m.self_mode == SelfMode::MutRef {
                    return Err(Diagnostic::new(
                        code,
                        call_line,
                        format!(
                            "mutating trait method `{}::{method}` is not allowed inside a pure {label}",
                            imp.trait_name
                        ),
                    ));
                }
                let key = format!(
                    "impl:{}:{}::{}",
                    imp.trait_name,
                    imp.target.mangle(),
                    m.name
                );
                if visited.insert(key) {
                    self.check_helper_block_purity(
                        &m.body,
                        &format!("{}::{method}", imp.trait_name),
                        kind,
                        call_line,
                        visited,
                    )?;
                }
            }
        }
        Ok(())
    }

    fn check_helper_block_purity(
        &self,
        block: &GBlock,
        helper_name: &str,
        kind: PureExprKind,
        call_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let code = match kind {
            PureExprKind::Refinement => "E-REFINE-002",
            PureExprKind::Contract => "E-CONTRACT-002",
        };
        let label = match kind {
            PureExprKind::Refinement => "refinement predicate",
            PureExprKind::Contract => "contract clause",
        };
        for s in &block.stmts {
            match &s.kind {
                GStmtKind::Let { init, .. } => {
                    self.check_helper_expr_purity(init, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Assign { value, .. } => {
                    self.check_helper_expr_purity(value, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Expr(e) => {
                    self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Return(Some(e)) => {
                    self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Return(None) | GStmtKind::Break | GStmtKind::Continue => {}
                GStmtKind::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    self.check_helper_expr_purity(cond, helper_name, kind, call_line, visited)?;
                    self.check_helper_block_purity(
                        then_branch,
                        helper_name,
                        kind,
                        call_line,
                        visited,
                    )?;
                    if let Some(eb) = else_branch {
                        self.check_helper_block_purity(eb, helper_name, kind, call_line, visited)?;
                    }
                }
                GStmtKind::ForRange {
                    start, end, body, ..
                } => {
                    self.check_helper_expr_purity(start, helper_name, kind, call_line, visited)?;
                    self.check_helper_expr_purity(end, helper_name, kind, call_line, visited)?;
                    self.check_helper_block_purity(body, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::While { cond, body } => {
                    self.check_helper_expr_purity(cond, helper_name, kind, call_line, visited)?;
                    self.check_helper_block_purity(body, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Assert { cond } => {
                    self.check_helper_expr_purity(cond, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::AssertEq { left, right } => {
                    self.check_helper_expr_purity(left, helper_name, kind, call_line, visited)?;
                    self.check_helper_expr_purity(right, helper_name, kind, call_line, visited)?;
                }
                GStmtKind::Println(_)
                | GStmtKind::Scope(_)
                | GStmtKind::Spawn { .. }
                | GStmtKind::Select { .. }
                | GStmtKind::Defer(_) => {
                    return Err(Diagnostic::new(
                        code,
                        call_line,
                        format!(
                            "helper `{helper_name}` performs side effects or concurrency and cannot be called from a pure {label}"
                        ),
                    ));
                }
            }
        }
        if let Some(tail) = &block.tail {
            self.check_helper_expr_purity(tail, helper_name, kind, call_line, visited)?;
        }
        Ok(())
    }

    fn check_helper_expr_purity(
        &self,
        expr: &GExpr,
        helper_name: &str,
        kind: PureExprKind,
        call_line: usize,
        visited: &mut HashSet<String>,
    ) -> GResult {
        let code = match kind {
            PureExprKind::Refinement => "E-REFINE-002",
            PureExprKind::Contract => "E-CONTRACT-002",
        };
        let label = match kind {
            PureExprKind::Refinement => "refinement predicate",
            PureExprKind::Contract => "contract clause",
        };
        match &expr.kind {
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
            | GExprKind::NoneVal(_) => Ok(()),
            GExprKind::ChanNew(_, _) | GExprKind::WaitGroupNew | GExprKind::AtomicU64New(_) => {
                Err(Diagnostic::new(
                    code,
                    call_line,
                    format!(
                        "helper `{helper_name}` uses concurrency primitives and cannot be called from a pure {label}"
                    ),
                ))
            }
            GExprKind::FieldAccess { base, .. }
            | GExprKind::UnaryNot(base)
            | GExprKind::UnaryNeg(base)
            | GExprKind::Cast { expr: base, .. }
            | GExprKind::VecWithCapacity(_, base)
            | GExprKind::BytesWithCapacity(base)
            | GExprKind::SomeVal(base)
            | GExprKind::OkVal(base)
            | GExprKind::ErrVal(base)
            | GExprKind::RefineCheck { arg: base, .. }
            | GExprKind::RefineConstNew { arg: base, .. } => {
                self.check_helper_expr_purity(base, helper_name, kind, call_line, visited)
            }
            GExprKind::BinOp { left, right, .. }
            | GExprKind::SaturatingRangeCap {
                start: left,
                end: right,
                ..
            } => {
                self.check_helper_expr_purity(left, helper_name, kind, call_line, visited)?;
                self.check_helper_expr_purity(right, helper_name, kind, call_line, visited)
            }
            GExprKind::Tuple(es) => {
                for e in es {
                    self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                }
                Ok(())
            }
            GExprKind::Call { callee, args, .. } => {
                for a in args {
                    self.check_helper_expr_purity(a, helper_name, kind, call_line, visited)?;
                }
                self.check_callee_purity(callee, kind, call_line, visited)
            }
            GExprKind::StdCall { module, func, args } => {
                if module == "testing" {
                    return Err(Diagnostic::new(
                        code,
                        call_line,
                        format!(
                            "helper `{helper_name}` calls stateful `std::testing::{func}` and cannot be called from a pure {label}"
                        ),
                    ));
                }
                if let Some(cap) =
                    crate::stdlib::lookup_std_fn(module, func).and_then(|s| s.required_cap)
                {
                    return Err(Diagnostic::new(
                        code,
                        call_line,
                        format!(
                            "helper `{helper_name}` calls `std::{module}::{func}` (requires `{cap}`) and cannot be called from a pure {label}"
                        ),
                    ));
                }
                for a in args {
                    self.check_helper_expr_purity(a, helper_name, kind, call_line, visited)?;
                }
                Ok(())
            }
            GExprKind::StructLit { fields, .. } => {
                for (_, e) in fields {
                    self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                }
                Ok(())
            }
            GExprKind::EnumLit { payload, .. } => match payload {
                GEnumLitPayload::Unit => Ok(()),
                GEnumLitPayload::Tuple(es) => {
                    for e in es {
                        self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                    }
                    Ok(())
                }
                GEnumLitPayload::Struct(fs) => {
                    for (_, e) in fs {
                        self.check_helper_expr_purity(e, helper_name, kind, call_line, visited)?;
                    }
                    Ok(())
                }
            },
            GExprKind::MethodCall {
                recv,
                method,
                args,
                resolved_trait,
                ..
            } => {
                if is_concurrency_method_name(method) {
                    return Err(Diagnostic::new(
                        code,
                        call_line,
                        format!(
                            "helper `{helper_name}` calls shared-state/concurrency method `{method}` and cannot be called from a pure {label}"
                        ),
                    ));
                }
                self.check_helper_expr_purity(recv, helper_name, kind, call_line, visited)?;
                for a in args {
                    self.check_helper_expr_purity(a, helper_name, kind, call_line, visited)?;
                }
                self.check_method_callee_purity(
                    method,
                    resolved_trait.as_ref(),
                    kind,
                    call_line,
                    visited,
                )
            }
            GExprKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_helper_expr_purity(cond, helper_name, kind, call_line, visited)?;
                self.check_helper_block_purity(then_branch, helper_name, kind, call_line, visited)?;
                if let Some(eb) = else_branch {
                    self.check_helper_block_purity(eb, helper_name, kind, call_line, visited)?;
                }
                Ok(())
            }
            GExprKind::Match { scrutinee, arms } => {
                self.check_helper_expr_purity(scrutinee, helper_name, kind, call_line, visited)?;
                for a in arms {
                    self.check_helper_expr_purity(&a.body, helper_name, kind, call_line, visited)?;
                }
                Ok(())
            }
            GExprKind::Block(b) => {
                self.check_helper_block_purity(b, helper_name, kind, call_line, visited)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConstVal {
    U64(u64),
    I32(i32),
    I64(i64),
    Bool(bool),
    Str(String),
    Bytes(Vec<u8>),
    EmptyVec,
}

impl std::fmt::Display for ConstVal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ConstVal::U64(v) => write!(f, "{v}"),
            ConstVal::I32(v) => write!(f, "{v}"),
            ConstVal::I64(v) => write!(f, "{v}"),
            ConstVal::Bool(v) => write!(f, "{v}"),
            ConstVal::Str(s) => write!(f, "{s:?}"),
            ConstVal::Bytes(b) => write!(f, "Bytes(len={})", b.len()),
            ConstVal::EmptyVec => write!(f, "Vec::new()"),
        }
    }
}

enum ConstEvalErr {
    NonConst,
    Trap(String),
}

fn check_refine_const_new(rf: &GRefinementDef, arg: &GExpr, line: usize) -> GResult {
    let val = match eval_const_expr(arg, None, Some(&rf.base)) {
        Ok(v) => v,
        Err(ConstEvalErr::NonConst) => {
            return Err(Diagnostic::new(
                "E-REFINE-001",
                line,
                format!(
                    "`{}::const_new(...)` requires a compile-time constant argument; use `{}::check(...)` for runtime values",
                    rf.name, rf.name
                ),
            ));
        }
        Err(ConstEvalErr::Trap(msg)) => {
            return Err(Diagnostic::new(
                "E-REFINE-001",
                line,
                format!(
                    "compile-time evaluation failed in `{}::const_new(...)`: {msg}",
                    rf.name
                ),
            ));
        }
    };
    match eval_const_expr(&rf.predicate, Some(&val), Some(&GType::Bool)) {
        Ok(ConstVal::Bool(true)) => Ok(()),
        Ok(ConstVal::Bool(false)) => Err(Diagnostic::new(
            "E-REFINE-001",
            line,
            format!(
                "refinement `{}` predicate `{}` failed at compile time for `{val}`",
                rf.name, rf.pred_text
            ),
        )),
        Ok(_) => Err(Diagnostic::new(
            "E-REFINE-001",
            line,
            format!(
                "refinement `{}` predicate did not evaluate to `bool`",
                rf.name
            ),
        )),
        Err(ConstEvalErr::Trap(msg)) => Err(Diagnostic::new(
            "E-REFINE-001",
            line,
            format!(
                "refinement `{}` predicate `{}` failed at compile time for `{val}`: {msg}",
                rf.name, rf.pred_text
            ),
        )),
        Err(ConstEvalErr::NonConst) => Err(Diagnostic::new(
            "E-REFINE-001",
            line,
            format!(
                "refinement `{}` predicate `{}` cannot be folded at compile time; use `{}::check(...)`",
                rf.name, rf.pred_text, rf.name
            ),
        )),
    }
}

fn eval_const_expr(
    expr: &GExpr,
    self_val: Option<&ConstVal>,
    expected: Option<&GType>,
) -> Result<ConstVal, ConstEvalErr> {
    match &expr.kind {
        GExprKind::SelfVal => self_val.cloned().ok_or(ConstEvalErr::NonConst),
        GExprKind::Bool(b) => Ok(ConstVal::Bool(*b)),
        GExprKind::Str(s) | GExprKind::StringFrom(s) => Ok(ConstVal::Str(s.clone())),
        GExprKind::StringNew => Ok(ConstVal::Str(String::new())),
        GExprKind::BytesNew => Ok(ConstVal::Bytes(Vec::new())),
        GExprKind::VecNew(_) => Ok(ConstVal::EmptyVec),
        GExprKind::Int(n) => match expected {
            Some(GType::I32) => i32::try_from(*n)
                .map(ConstVal::I32)
                .map_err(|_| ConstEvalErr::Trap("integer literal out of i32 range".into())),
            Some(GType::I64) => i64::try_from(*n)
                .map(ConstVal::I64)
                .map_err(|_| ConstEvalErr::Trap("integer literal out of i64 range".into())),
            _ => Ok(ConstVal::U64(*n)),
        },
        GExprKind::TypedInt { value, ty } => match ty {
            GType::U64 => u64::try_from(*value)
                .map(ConstVal::U64)
                .map_err(|_| ConstEvalErr::Trap("integer out of u64 range".into())),
            GType::I32 => i32::try_from(*value)
                .map(ConstVal::I32)
                .map_err(|_| ConstEvalErr::Trap("integer out of i32 range".into())),
            GType::I64 => i64::try_from(*value)
                .map(ConstVal::I64)
                .map_err(|_| ConstEvalErr::Trap("integer out of i64 range".into())),
            _ => Err(ConstEvalErr::NonConst),
        },
        GExprKind::UnaryNot(inner) => match eval_const_expr(inner, self_val, Some(&GType::Bool))? {
            ConstVal::Bool(b) => Ok(ConstVal::Bool(!b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        GExprKind::UnaryNeg(inner) => {
            if let GExprKind::Int(n) = inner.kind {
                return match expected {
                    Some(GType::I32) => {
                        if n == (i32::MAX as u64) + 1 {
                            Ok(ConstVal::I32(i32::MIN))
                        } else {
                            i32::try_from(n)
                                .map(|v| ConstVal::I32(-v))
                                .map_err(|_| ConstEvalErr::Trap("i32 negation overflow".into()))
                        }
                    }
                    _ => {
                        if n == (i64::MAX as u64) + 1 {
                            Ok(ConstVal::I64(i64::MIN))
                        } else {
                            i64::try_from(n)
                                .map(|v| ConstVal::I64(-v))
                                .map_err(|_| ConstEvalErr::Trap("i64 negation overflow".into()))
                        }
                    }
                };
            }
            match eval_const_expr(inner, self_val, expected)? {
                ConstVal::I32(v) => v
                    .checked_neg()
                    .map(ConstVal::I32)
                    .ok_or_else(|| ConstEvalErr::Trap("i32 negation overflow".into())),
                ConstVal::I64(v) => v
                    .checked_neg()
                    .map(ConstVal::I64)
                    .ok_or_else(|| ConstEvalErr::Trap("i64 negation overflow".into())),
                _ => Err(ConstEvalErr::NonConst),
            }
        }
        GExprKind::Cast { expr: inner, target } => {
            let v = eval_const_expr(inner, self_val, None)?;
            match (v, target) {
                (ConstVal::U64(n), GType::U64) => Ok(ConstVal::U64(n)),
                (ConstVal::U64(n), GType::I64) => Ok(ConstVal::I64(n as i64)),
                (ConstVal::U64(n), GType::I32) => Ok(ConstVal::I32(n as i32)),
                (ConstVal::I64(n), GType::U64) => Ok(ConstVal::U64(n as u64)),
                (ConstVal::I64(n), GType::I64) => Ok(ConstVal::I64(n)),
                (ConstVal::I64(n), GType::I32) => Ok(ConstVal::I32(n as i32)),
                (ConstVal::I32(n), GType::U64) => Ok(ConstVal::U64(n as u64)),
                (ConstVal::I32(n), GType::I64) => Ok(ConstVal::I64(n as i64)),
                (ConstVal::I32(n), GType::I32) => Ok(ConstVal::I32(n)),
                _ => Err(ConstEvalErr::NonConst),
            }
        }
        GExprKind::BinOp { op, left, right } => match op {
            BinOp::And => {
                let ConstVal::Bool(l) = eval_const_expr(left, self_val, Some(&GType::Bool))? else {
                    return Err(ConstEvalErr::NonConst);
                };
                if !l {
                    return Ok(ConstVal::Bool(false));
                }
                eval_const_expr(right, self_val, Some(&GType::Bool))
            }
            BinOp::Or => {
                let ConstVal::Bool(l) = eval_const_expr(left, self_val, Some(&GType::Bool))? else {
                    return Err(ConstEvalErr::NonConst);
                };
                if l {
                    return Ok(ConstVal::Bool(true));
                }
                eval_const_expr(right, self_val, Some(&GType::Bool))
            }
            _ => {
                let (lv, rv) = if is_untyped_int_expr(left) && !is_untyped_int_expr(right) {
                    let r = eval_const_expr(right, self_val, expected)?;
                    let rty = const_val_type(&r);
                    let l = eval_const_expr(left, self_val, rty.as_ref())?;
                    (l, r)
                } else {
                    let l = eval_const_expr(left, self_val, expected)?;
                    let lty = const_val_type(&l);
                    let r = eval_const_expr(right, self_val, lty.as_ref())?;
                    (l, r)
                };
                eval_const_binop(*op, lv, rv)
            }
        },
        GExprKind::MethodCall { recv, method, args, .. } => {
            let rv = eval_const_expr(recv, self_val, None)?;
            match (rv, method.as_str()) {
                (ConstVal::Str(s), "len") if args.is_empty() => Ok(ConstVal::U64(s.len() as u64)),
                (ConstVal::Str(s), "is_empty") if args.is_empty() => {
                    Ok(ConstVal::Bool(s.is_empty()))
                }
                (ConstVal::Str(s), "contains") if args.len() == 1 => {
                    let ConstVal::Str(p) = eval_const_expr(&args[0], self_val, Some(&GType::Str))?
                    else {
                        return Err(ConstEvalErr::NonConst);
                    };
                    Ok(ConstVal::Bool(s.contains(p.as_str())))
                }
                (ConstVal::Str(s), "starts_with") if args.len() == 1 => {
                    let ConstVal::Str(p) = eval_const_expr(&args[0], self_val, Some(&GType::Str))?
                    else {
                        return Err(ConstEvalErr::NonConst);
                    };
                    Ok(ConstVal::Bool(s.starts_with(p.as_str())))
                }
                (ConstVal::Str(s), "ends_with") if args.len() == 1 => {
                    let ConstVal::Str(p) = eval_const_expr(&args[0], self_val, Some(&GType::Str))?
                    else {
                        return Err(ConstEvalErr::NonConst);
                    };
                    Ok(ConstVal::Bool(s.ends_with(p.as_str())))
                }
                (ConstVal::Bytes(b), "len") if args.is_empty() => Ok(ConstVal::U64(b.len() as u64)),
                (ConstVal::Bytes(b), "is_empty") if args.is_empty() => {
                    Ok(ConstVal::Bool(b.is_empty()))
                }
                (ConstVal::EmptyVec, "len") if args.is_empty() => Ok(ConstVal::U64(0)),
                (ConstVal::EmptyVec, "is_empty") if args.is_empty() => Ok(ConstVal::Bool(true)),
                _ => Err(ConstEvalErr::NonConst),
            }
        }
        _ => Err(ConstEvalErr::NonConst),
    }
}

fn const_val_type(v: &ConstVal) -> Option<GType> {
    match v {
        ConstVal::U64(_) => Some(GType::U64),
        ConstVal::I32(_) => Some(GType::I32),
        ConstVal::I64(_) => Some(GType::I64),
        ConstVal::Bool(_) => Some(GType::Bool),
        ConstVal::Str(_) => Some(GType::String),
        ConstVal::Bytes(_) => Some(GType::Bytes),
        ConstVal::EmptyVec => None,
    }
}

fn eval_const_binop(op: BinOp, l: ConstVal, r: ConstVal) -> Result<ConstVal, ConstEvalErr> {
    match (l, r) {
        (ConstVal::U64(a), ConstVal::U64(b)) => match op {
            BinOp::Add => a
                .checked_add(b)
                .map(ConstVal::U64)
                .ok_or_else(|| ConstEvalErr::Trap("u64 addition overflow".into())),
            BinOp::Sub => a
                .checked_sub(b)
                .map(ConstVal::U64)
                .ok_or_else(|| ConstEvalErr::Trap("u64 subtraction underflow".into())),
            BinOp::Mul => a
                .checked_mul(b)
                .map(ConstVal::U64)
                .ok_or_else(|| ConstEvalErr::Trap("u64 multiplication overflow".into())),
            BinOp::Div => a
                .checked_div(b)
                .map(ConstVal::U64)
                .ok_or_else(|| ConstEvalErr::Trap("division by zero".into())),
            BinOp::Rem => a
                .checked_rem(b)
                .map(ConstVal::U64)
                .ok_or_else(|| ConstEvalErr::Trap("remainder by zero".into())),
            BinOp::BitXor => Ok(ConstVal::U64(a ^ b)),
            BinOp::Shl => {
                if b >= 64 {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::U64(a << b))
                }
            }
            BinOp::Shr => {
                if b >= 64 {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::U64(a >> b))
                }
            }
            BinOp::Eq => Ok(ConstVal::Bool(a == b)),
            BinOp::Ne => Ok(ConstVal::Bool(a != b)),
            BinOp::Lt => Ok(ConstVal::Bool(a < b)),
            BinOp::Le => Ok(ConstVal::Bool(a <= b)),
            BinOp::Gt => Ok(ConstVal::Bool(a > b)),
            BinOp::Ge => Ok(ConstVal::Bool(a >= b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        (ConstVal::I32(a), ConstVal::I32(b)) => match op {
            BinOp::Add => a
                .checked_add(b)
                .map(ConstVal::I32)
                .ok_or_else(|| ConstEvalErr::Trap("i32 addition overflow".into())),
            BinOp::Sub => a
                .checked_sub(b)
                .map(ConstVal::I32)
                .ok_or_else(|| ConstEvalErr::Trap("i32 subtraction overflow".into())),
            BinOp::Mul => a
                .checked_mul(b)
                .map(ConstVal::I32)
                .ok_or_else(|| ConstEvalErr::Trap("i32 multiplication overflow".into())),
            BinOp::Div => a
                .checked_div(b)
                .map(ConstVal::I32)
                .ok_or_else(|| ConstEvalErr::Trap("i32 division overflow/zero".into())),
            BinOp::Rem => a
                .checked_rem(b)
                .map(ConstVal::I32)
                .ok_or_else(|| ConstEvalErr::Trap("i32 remainder overflow/zero".into())),
            BinOp::BitXor => Ok(ConstVal::I32(a ^ b)),
            BinOp::Shl => {
                if !(0..32).contains(&b) {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::I32(a << b))
                }
            }
            BinOp::Shr => {
                if !(0..32).contains(&b) {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::I32(a >> b))
                }
            }
            BinOp::Eq => Ok(ConstVal::Bool(a == b)),
            BinOp::Ne => Ok(ConstVal::Bool(a != b)),
            BinOp::Lt => Ok(ConstVal::Bool(a < b)),
            BinOp::Le => Ok(ConstVal::Bool(a <= b)),
            BinOp::Gt => Ok(ConstVal::Bool(a > b)),
            BinOp::Ge => Ok(ConstVal::Bool(a >= b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        (ConstVal::I64(a), ConstVal::I64(b)) => match op {
            BinOp::Add => a
                .checked_add(b)
                .map(ConstVal::I64)
                .ok_or_else(|| ConstEvalErr::Trap("i64 addition overflow".into())),
            BinOp::Sub => a
                .checked_sub(b)
                .map(ConstVal::I64)
                .ok_or_else(|| ConstEvalErr::Trap("i64 subtraction overflow".into())),
            BinOp::Mul => a
                .checked_mul(b)
                .map(ConstVal::I64)
                .ok_or_else(|| ConstEvalErr::Trap("i64 multiplication overflow".into())),
            BinOp::Div => a
                .checked_div(b)
                .map(ConstVal::I64)
                .ok_or_else(|| ConstEvalErr::Trap("i64 division overflow/zero".into())),
            BinOp::Rem => a
                .checked_rem(b)
                .map(ConstVal::I64)
                .ok_or_else(|| ConstEvalErr::Trap("i64 remainder overflow/zero".into())),
            BinOp::BitXor => Ok(ConstVal::I64(a ^ b)),
            BinOp::Shl => {
                if !(0..64).contains(&b) {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::I64(a << b))
                }
            }
            BinOp::Shr => {
                if !(0..64).contains(&b) {
                    Err(ConstEvalErr::Trap("shift overflow".into()))
                } else {
                    Ok(ConstVal::I64(a >> b))
                }
            }
            BinOp::Eq => Ok(ConstVal::Bool(a == b)),
            BinOp::Ne => Ok(ConstVal::Bool(a != b)),
            BinOp::Lt => Ok(ConstVal::Bool(a < b)),
            BinOp::Le => Ok(ConstVal::Bool(a <= b)),
            BinOp::Gt => Ok(ConstVal::Bool(a > b)),
            BinOp::Ge => Ok(ConstVal::Bool(a >= b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        (ConstVal::Bool(a), ConstVal::Bool(b)) => match op {
            BinOp::Eq => Ok(ConstVal::Bool(a == b)),
            BinOp::Ne => Ok(ConstVal::Bool(a != b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        (ConstVal::Str(a), ConstVal::Str(b)) => match op {
            BinOp::Eq => Ok(ConstVal::Bool(a == b)),
            BinOp::Ne => Ok(ConstVal::Bool(a != b)),
            _ => Err(ConstEvalErr::NonConst),
        },
        _ => Err(ConstEvalErr::NonConst),
    }
}
