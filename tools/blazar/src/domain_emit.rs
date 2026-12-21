//! Branded capability domain emission (SPEC §9, CORPUS A04/R03).
//!
//! Lowers `with domain` scopes and `Cell<T, d>` functions to `ghost_cell`
//! (requires `ghost-cell = "=0.2.6"`). The output is appended after the
//! existing Rust output and contains no inner attributes.
//!
//! Conventions:
//! - Every generated identifier that is not a user name starts with `__blz`.
//! - The branded token is always named `__blz_tok`. Inside a `with domain`
//!   closure it is owned; in a function with an effect it is a hidden last
//!   parameter (`&GhostToken` for read, `&mut GhostToken` for write).
//! - Each domain `d` becomes lifetime `'__blz_d`.
//! - `New` locals are owned `GhostCell`s ("roots"). Aliases, parameters and
//!   other cell names are references. Roots are borrowed with `&` when used
//!   as cell references, so calls pass aliases rather than roots.
//! - `Return or Await` is never checked by this emitter. It emits `compile_error!` so
//!   generated code fails closed instead of silently accepting it.

use std::collections::{BTreeSet, HashSet};

use super::*;

const TOKEN: &str = "__blz_tok";

const PRELUDE: &str = "\
// Domain support. Requires `ghost-cell = \"=0.2.6\"` (crate `ghost_cell`).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WindowNode {
    pub title: String,
}

";

struct Ctx<'a> {
    functions: &'a [DomainFn],
    /// Owned `GhostCell` locals created by `New` in the current scope.
    roots: HashSet<String>,
    /// True inside a `with domain` closure, where the token is owned.
    owned: bool,
}

pub(super) fn emit(functions: &[DomainFn]) -> String {
    if functions.is_empty() {
        return String::new();
    }
    let mut out = String::from(if needs_cells(functions) { PRELUDE } else { "" });
    for function in functions {
        emit_function(&mut out, functions, function);
    }
    out
}

fn lifetime(domain: &str) -> String {
    format!("'__blz_{domain}")
}

/// Rust string literal for decoded text. `Debug` on `str` always yields a
/// valid, escaped Rust literal.
fn lit(text: &str) -> String {
    format!("{text:?}")
}

fn emit_function(out: &mut String, functions: &[DomainFn], function: &DomainFn) {
    let mut domains: BTreeSet<&str> = BTreeSet::new();
    for (_, domain) in &function.params {
        if let Some(domain) = domain {
            domains.insert(domain.as_str());
        }
    }
    if let Some((domain, _)) = &function.effect {
        domains.insert(domain.as_str());
    }
    let generics = if domains.is_empty() {
        String::new()
    } else {
        let list: Vec<String> = domains.iter().map(|d| lifetime(d)).collect();
        format!("<{}>", list.join(", "))
    };

    let mut sig: Vec<String> = Vec::new();
    for (name, domain) in &function.params {
        let ty = match domain {
            Some(domain) => format!("&::ghost_cell::GhostCell<{}, WindowNode>", lifetime(domain)),
            None => "String".to_string(),
        };
        sig.push(format!("{name}: {ty}"));
    }
    if let Some((domain, write)) = &function.effect {
        let mutability = if *write { "mut " } else { "" };
        sig.push(format!(
            "{TOKEN}: &{mutability}::ghost_cell::GhostToken<{}>",
            lifetime(domain)
        ));
    }

    let vis = if function.public { "pub " } else { "" };
    let name = &function.name;
    let params = sig.join(", ");
    out.push_str(&format!(
        "// source line {}\n#[allow(unused_mut)]\n{vis}fn {name}{generics}({params}) {{\n",
        function.line
    ));

    let mut ctx = Ctx {
        functions,
        roots: HashSet::new(),
        owned: false,
    };
    emit_stmts(out, &mut ctx, &function.body, 1);
    out.push_str("}\n\n");
}

fn emit_stmts(out: &mut String, ctx: &mut Ctx, stmts: &[DStmt], depth: usize) {
    for stmt in stmts {
        emit_stmt(out, ctx, stmt, depth);
    }
}

fn emit_stmt(out: &mut String, ctx: &mut Ctx, stmt: &DStmt, depth: usize) {
    let pad = "    ".repeat(depth);
    out.push_str(&format!("{pad}// source line {}\n", stmt.line));
    match &stmt.kind {
        DKind::Scope(_, body) => {
            out.push_str(&format!(
                "{pad}::ghost_cell::GhostToken::new(|mut {TOKEN}| {{\n"
            ));
            let saved_roots = ctx.roots.clone();
            let saved_owned = ctx.owned;
            ctx.owned = true;
            emit_stmts(out, ctx, body, depth + 1);
            ctx.roots = saved_roots;
            ctx.owned = saved_owned;
            out.push_str(&format!("{pad}}});\n"));
        }
        DKind::New(local, _) => {
            ctx.roots.insert(local.clone());
            out.push_str(&format!(
                "{pad}let {local} = ::ghost_cell::GhostCell::new(WindowNode::default());\n"
            ));
        }
        DKind::Alias(local, cell) => {
            let source = cell_ref(ctx, cell);
            ctx.roots.remove(local);
            out.push_str(&format!("{pad}let {local} = {source};\n"));
        }
        DKind::Borrow(local, cell) => {
            let source = cell_ref(ctx, cell);
            let token = token_expr(ctx, false);
            ctx.roots.remove(local);
            out.push_str(&format!(
                "{pad}let {local} = &::ghost_cell::GhostCell::borrow({source}, {token}).title;\n"
            ));
        }
        DKind::Len(local) => {
            out.push_str(&format!("{pad}let _ = {local}.len();\n"));
        }
        DKind::Set(cell, arg) => {
            let source = cell_ref(ctx, cell);
            let token = token_expr(ctx, true);
            let value = arg_expr(ctx, arg);
            out.push_str(&format!(
                "{pad}::ghost_cell::GhostCell::borrow_mut({source}, {token}).title = {value};\n"
            ));
        }
        DKind::Call(name, args) => match ctx.functions.iter().find(|f| f.name == *name) {
            None => {
                out.push_str(&format!(
                    "{pad}compile_error!({});\n",
                    lit(&format!("Blazar: unresolved domain callee `{name}`"))
                ));
            }
            Some(callee) => {
                let mut values: Vec<String> = args.iter().map(|a| arg_expr(ctx, a)).collect();
                if let Some((_, write)) = &callee.effect {
                    values.push(token_expr(ctx, *write));
                }
                out.push_str(&format!("{pad}{name}({});\n", values.join(", ")));
            }
        },
        DKind::Assert(cell, text) => {
            let source = cell_ref(ctx, cell);
            let token = token_expr(ctx, false);
            out.push_str(&format!(
                "{pad}assert_eq!(::ghost_cell::GhostCell::borrow({source}, {token}).title.as_str(), {});\n",
                lit(text)
            ));
        }
        DKind::Return(_) | DKind::Await => {
            out.push_str(&format!(
                "{pad}compile_error!({});\n",
                lit("Blazar E-DOM-002: domain reference escapes its scope")
            ));
        }
    }
}

/// Reference to a cell name: roots are borrowed, aliases and parameters are
/// already references and pass through unchanged.
fn cell_ref(ctx: &Ctx, name: &str) -> String {
    if ctx.roots.contains(name) {
        format!("&{name}")
    } else {
        name.to_string()
    }
}

/// Token expression at the current site. Reborrows an `&mut`/`&` parameter
/// explicitly; passes the owned token of a `with domain` closure by borrow.
fn token_expr(ctx: &Ctx, write: bool) -> String {
    match (ctx.owned, write) {
        (true, false) => format!("&{TOKEN}"),
        (true, true) => format!("&mut {TOKEN}"),
        (false, false) => format!("&*{TOKEN}"),
        (false, true) => format!("&mut *{TOKEN}"),
    }
}

fn arg_expr(ctx: &Ctx, arg: &DArg) -> String {
    match arg {
        DArg::Var(name) => cell_ref(ctx, name),
        DArg::Literal(text) => format!("::std::string::String::from({})", lit(text)),
    }
}
