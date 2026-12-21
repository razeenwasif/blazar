//! Lower checked arena operations to the shared safe runtime. The tether
//! acquires references once; loop bodies have no access to keys or slots.
use super::*;
use std::fmt::Write;

const PRELUDE: &str = r#"
pub use ::rustpp_rt::{AllocError, Arena, Key};
#[derive(Debug, PartialEq, Eq)]
pub enum TetherError { InvalidPair }
pub struct Node { pub x: f32 }
pub struct Session { pub label: String, pub touched: bool }
impl Session {
    pub fn new(label: &str)->Self { Self { label: label.into(), touched: false } }
    pub fn touch(&mut self) { self.touched = true; }
}
"#;

pub(super) fn emit(functions: &[ArenaFn]) -> String {
    let mut out = PRELUDE.to_owned();
    for f in functions {
        let args = f
            .params
            .iter()
            .map(|(n, t)| {
                let ty = match t {
                    APType::Arena(elem) => format!("&mut Arena<'_, {elem}>"),
                    APType::Key(elem) => format!("Key<{elem}>"),
                    APType::Deltas => "&[f32]".to_owned(),
                };
                format!("{n}: {ty}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        let ret = match f.ret {
            ARet::Step => " -> Result<(), TetherError>",
            ARet::Lifecycle => " -> Result<bool, AllocError>",
            ARet::Unit => "",
        };
        let vis = if f.public { "pub " } else { "" };
        writeln!(
            out,
            "#[allow(unused_mut)]\n{vis}fn {}({args}){ret} {{",
            f.name
        )
        .unwrap();
        block(&mut out, &f.body, &f.ret, 1);
        out.push_str("}\n");
    }
    out
}

fn block(out: &mut String, body: &[AStmt], ret: &ARet, depth: usize) {
    let pad = "    ".repeat(depth);
    for s in body {
        match &s.kind {
            AKind::Scope(name, body) => {
                let (annotation, end) = if *ret == ARet::Lifecycle {
                    (" -> Result<bool, AllocError>", ")?")
                } else {
                    ("", ").expect(\"arena ID exhausted\");")
                };
                writeln!(
                    out,
                    "{pad}::rustpp_rt::with_arena::<Session, _>(|mut {name}|{annotation} {{"
                )
                .unwrap();
                block(out, body, ret, depth + 1);
                writeln!(out, "{pad}}}{end}").unwrap();
            }
            AKind::Insert {
                local,
                arena,
                label,
                fallible,
                ..
            } => {
                let op = if *fallible { "?" } else { ".unwrap()" };
                writeln!(
                    out,
                    "{pad}let {local} = {arena}.insert(Session::new({label:?})){op};"
                )
                .unwrap();
            }
            AKind::Key(n, a, h) => writeln!(out, "{pad}let {n} = {a}.to_key({h});").unwrap(),
            AKind::Op(a, method, arg) => {
                writeln!(out, "{pad}let _ = {a}.{method}({arg});").unwrap()
            }
            AKind::Stale(a, h, k) => writeln!(
                out,
                "{pad}Ok({a}.get({h}).is_none() && {a}.get_by_key({k}).is_none())"
            )
            .unwrap(),
            AKind::Tether {
                mutable,
                locals,
                arena,
                keys,
                invalid_pair,
                body,
            } => {
                let method = if *mutable {
                    "get_disjoint_mut_keys"
                } else {
                    "get_disjoint_keys"
                };
                let fail = if *invalid_pair {
                    "return Err(TetherError::InvalidPair);"
                } else {
                    "return;"
                };
                writeln!(
                    out,
                    "{pad}{{\n{pad}    let Some([{}]) = {arena}.{method}([{}]) else {{ {fail} }};",
                    locals.join(", "),
                    keys.join(", ")
                )
                .unwrap();
                block(out, body, ret, depth + 1);
                writeln!(out, "{pad}}}").unwrap();
            }
            AKind::Loop {
                delta,
                slice,
                updates,
            } => {
                writeln!(out, "{pad}for &{delta} in {slice} {{").unwrap();
                for (n, add) in updates {
                    let op = if *add { "+=" } else { "-=" };
                    writeln!(out, "{pad}    {n}.x {op} {delta};").unwrap();
                }
                writeln!(out, "{pad}}}").unwrap();
            }
            AKind::Touch(n) => writeln!(out, "{pad}{n}.touch();").unwrap(),
            AKind::Call(n, args) => writeln!(out, "{pad}{n}({});", args.join(", ")).unwrap(),
            AKind::OkUnit => writeln!(out, "{pad}Ok(())").unwrap(),
            AKind::Escape => unreachable!("checked scoped values cannot escape"),
        }
    }
}
