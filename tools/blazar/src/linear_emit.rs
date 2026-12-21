//! Lower checked linear types and functions to plain Rust. Linear structs are
//! ordinary non-Copy values with no Drop glue or runtime wrappers; the checker
//! has already proven every obligation is discharged on each path.
use super::*;
use std::fmt::Write;

const FETCH_TY: &str = "Result<String, StreamError>";

pub(super) fn emit(types: &[LinearType], functions: &[LinearFn]) -> String {
    let mut out = String::from("#[allow(dead_code)]\npub struct StreamError {}\n");
    for t in types {
        emit_type(&mut out, t);
    }
    for f in functions {
        emit_fn(&mut out, f);
    }
    out
}

fn emit_type(out: &mut String, t: &LinearType) {
    let name = &t.name;
    let field = &t.field;
    writeln!(
        out,
        "#[allow(dead_code)]\npub struct {name} {{ pub {field}: u64 }}"
    )
    .unwrap();
    writeln!(out, "#[allow(dead_code)]\nimpl {name} {{").unwrap();
    writeln!(
        out,
        "    pub fn begin(value: u64) -> Self {{ Self {{ {field}: value }} }}"
    )
    .unwrap();
    for (method, arg) in &t.methods {
        let param = match arg {
            LArg::None => "",
            LArg::Text => ", _arg: &str",
            LArg::Error => ", _err: &StreamError",
        };
        writeln!(out, "    pub fn {method}(self{param}) {{}}").unwrap();
    }
    out.push_str("}\n");
}

fn emit_fn(out: &mut String, f: &LinearFn) {
    let vis = if f.public { "pub " } else { "" };
    let name = &f.name;
    let mut params: Vec<String> = f.params.iter().map(|(n, t)| format!("{n}: {t}")).collect();
    if f.ret == LRet::Result {
        params.push(format!("mut __blz_fetch: impl FnMut() -> {FETCH_TY}"));
    }
    let params = params.join(", ");
    let ret = match &f.ret {
        LRet::Unit => String::new(),
        LRet::Result => format!(" -> {FETCH_TY}"),
        LRet::Owner(t) => format!(" -> {t}"),
    };
    writeln!(
        out,
        "#[allow(unused_mut, unused_variables, dead_code)]\n{vis}fn {name}({params}){ret} {{"
    )
    .unwrap();
    block(out, &f.body, 1);
    out.push_str("}\n");
}

fn block(out: &mut String, body: &[LStmt], depth: usize) {
    let pad = "    ".repeat(depth);
    for s in body {
        match &s.kind {
            LKind::Bind(name, expr) => {
                writeln!(out, "{pad}let {name} = {};", expr_src(expr)).unwrap();
            }
            LKind::Fetch(text, None) => {
                writeln!(out, "{pad}let {text} = __blz_fetch()?;").unwrap();
            }
            LKind::Fetch(text, Some((err, handler))) => {
                writeln!(out, "{pad}let {text} = match __blz_fetch() {{").unwrap();
                writeln!(out, "{pad}    Ok(__blz_ok) => __blz_ok,").unwrap();
                writeln!(out, "{pad}    Err({err}) => {{").unwrap();
                block(out, handler, depth + 2);
                writeln!(out, "{pad}    }}").unwrap();
                writeln!(out, "{pad}}};").unwrap();
            }
            LKind::Consume(recv, method, arg) => {
                let a = value_src(arg);
                writeln!(out, "{pad}{recv}.{method}({a});").unwrap();
            }
            LKind::Call(name, args) => {
                writeln!(out, "{pad}{name}({});", args.join(", ")).unwrap();
            }
            LKind::If(cond, then, els) => {
                writeln!(out, "{pad}if {cond} {{").unwrap();
                block(out, then, depth + 1);
                if els.is_empty() {
                    writeln!(out, "{pad}}}").unwrap();
                } else {
                    writeln!(out, "{pad}}} else {{").unwrap();
                    block(out, els, depth + 1);
                    writeln!(out, "{pad}}}").unwrap();
                }
            }
            LKind::Loop(body) => {
                writeln!(out, "{pad}loop {{").unwrap();
                block(out, body, depth + 1);
                writeln!(out, "{pad}}}").unwrap();
            }
            LKind::Break => writeln!(out, "{pad}break;").unwrap(),
            LKind::Continue => writeln!(out, "{pad}continue;").unwrap(),
            LKind::Return(exit) => {
                let line = match exit {
                    LExit::Unit => "return;".to_owned(),
                    LExit::Ok(v) => format!("return Ok({v});"),
                    LExit::Err(e) => format!("return Err({e});"),
                    LExit::Owner(v) => format!("return {v};"),
                };
                writeln!(out, "{pad}{line}").unwrap();
            }
            LKind::Forbidden => unreachable!("checked linear escapes cannot be emitted"),
        }
    }
}

fn expr_src(expr: &LExpr) -> String {
    match expr {
        LExpr::Begin(ty, arg) => format!("{ty}::begin({arg})"),
        LExpr::Move(var) => var.clone(),
        LExpr::Phi(cond, then, els) => format!(
            "if {cond} {{ {} }} else {{ {} }}",
            expr_src(then),
            expr_src(els)
        ),
        LExpr::Call(name, args) => format!("{name}({})", args.join(", ")),
    }
}

fn value_src(v: &LValue) -> String {
    match v {
        LValue::None => String::new(),
        LValue::Ref(x) => format!("&{x}"),
        LValue::Literal(s) => format!("{s:?}"),
    }
}
