//! Lower checked async functions and `LinearCancel` impls (SPEC §14) to plain
//! Rust. Every owner parameter is armed with `Armed::new` inside a synchronous
//! constructor before the `async move` future is returned, so dropping the
//! future before its first poll fires `LinearCancel::cancel` exactly once.
use super::*;

const FUTURE: &str = "::std::future::Future";
const RESULT_TY: &str = "Result<String, StreamError>";

pub(super) fn emit(program: &AsyncProgram) -> String {
    let mut e = Emitter {
        out: String::new(),
        owners: program
            .implementations
            .iter()
            .map(|(ty, _, _)| ty.clone())
            .collect(),
        next: 0,
    };
    if program.protocol {
        e.line(0, "#[allow(dead_code)]");
        e.line(0, "pub trait LinearCancel {");
        e.line(1, "fn cancel(self);");
        e.line(0, "}");
    }
    for (ty, field, _) in &program.implementations {
        e.line(0, &format!("impl LinearCancel for {ty} {{"));
        e.line(1, "fn cancel(self) {");
        e.line(2, &format!("abort_turn_nonblocking(self.{field});"));
        e.line(1, "}");
        e.line(0, "}");
    }
    for f in &program.functions {
        e.function(f);
    }
    e.out
}

struct Emitter {
    out: String,
    owners: Vec<String>,
    next: usize,
}

impl Emitter {
    fn line(&mut self, depth: usize, text: &str) {
        for _ in 0..depth {
            self.out.push_str("    ");
        }
        self.out.push_str(text);
        self.out.push('\n');
    }

    fn fresh(&mut self, base: &str) -> String {
        self.next += 1;
        format!("{base}_{}", self.next)
    }

    fn is_owner(&self, ty: &str) -> bool {
        self.owners.iter().any(|o| o.as_str() == ty)
    }

    fn function(&mut self, f: &AsyncFn) {
        let vis = if f.public { "pub " } else { "" };
        let mut params = Vec::new();
        let mut owners: Vec<(String, String)> = Vec::new();
        for (name, ty) in &f.params {
            params.push(format!("{name}: {ty}"));
            if self.is_owner(ty) {
                owners.push((name.clone(), ty.clone()));
            }
        }
        let ret = if f.result { RESULT_TY } else { "()" };
        self.line(0, "#[allow(unused_variables, dead_code)]");
        self.line(
            0,
            &format!(
                "{vis}fn {}({}) -> impl {FUTURE}<Output = {ret}> + use<> {{",
                f.name,
                params.join(", ")
            ),
        );
        for (name, ty) in &owners {
            self.line(
                1,
                &format!(
                    "let {name} = ::rustpp_rt::Armed::new({name}, <{ty} as LinearCancel>::cancel);"
                ),
            );
        }
        self.line(1, "async move {");
        // Even a diverging body with no syntactic use must retain the guard.
        for (name, _) in &owners {
            self.line(2, &format!("let {name} = {name};"));
        }
        let mut armed: Vec<String> = owners.iter().map(|(n, _)| n.clone()).collect();
        self.block(&f.body, 2, &mut armed);
        self.line(1, "}");
        self.line(0, "}");
    }

    fn block(&mut self, body: &[AsyncStmt], depth: usize, armed: &mut Vec<String>) {
        for s in body {
            self.stmt(s, depth, armed);
        }
    }

    fn stmt(&mut self, s: &AsyncStmt, depth: usize, armed: &mut Vec<String>) {
        match &s.kind {
            AsyncKind::Acquire {
                local,
                ty,
                id,
                handler,
            } => match handler {
                None => self.line(depth, &format!("let {local} = {ty}::begin({id});")),
                Some(stmts) => {
                    // The cancel closure is created before acquisition; its body
                    // sees the owner as a plain typed value, so nothing is armed
                    // inside it.
                    let cancel = self.fresh("__blz_cancel");
                    self.line(depth, &format!("let {cancel} = move |{local}: {ty}| {{"));
                    self.block(stmts, depth + 1, &mut Vec::new());
                    self.line(depth, "};");
                    self.line(
                        depth,
                        &format!(
                            "let {local} = ::rustpp_rt::Armed::new({ty}::begin({id}), {cancel});"
                        ),
                    );
                    armed.push(local.clone());
                }
            },
            AsyncKind::Read {
                local,
                request,
                handler,
            } => {
                let req = consume_name(request, armed);
                match handler {
                    None => self.line(depth, &format!("let {local} = read_sse({req}).await?;")),
                    Some((err, stmts)) => {
                        self.line(
                            depth,
                            &format!("let {local} = match read_sse({req}).await {{"),
                        );
                        self.line(depth + 1, "Ok(__blz_ok) => __blz_ok,");
                        self.line(depth + 1, &format!("Err({err}) => {{"));
                        // The error handler exits the block, so its disarming must
                        // not leak into the success path.
                        let mut inner = armed.clone();
                        self.block(stmts, depth + 2, &mut inner);
                        self.line(depth + 1, "}");
                        self.line(depth, "};");
                    }
                }
            }
            AsyncKind::Yield => self.line(depth, "yield_once().await;"),
            AsyncKind::Consume(recv, method, arg) => {
                let recv = consume_name(recv, armed);
                let arg = value_src(arg);
                self.line(depth, &format!("{recv}.{method}({arg});"));
            }
            AsyncKind::Log(tag) => self.line(depth, &format!("log_cancel({tag});")),
            AsyncKind::Ok(v) => self.line(depth, &format!("return Ok({v});")),
            AsyncKind::Err(e) => self.line(depth, &format!("return Err({e});")),
            AsyncKind::Start(local, func, args) => {
                let args: Vec<String> = args.iter().map(|a| consume_name(a, armed)).collect();
                self.line(
                    depth,
                    &format!("let {local} = {func}({});", args.join(", ")),
                );
            }
            AsyncKind::Await(f) => self.line(depth, &format!("{f}.await;")),
            AsyncKind::Cancel(f) => self.line(depth, &format!("::std::mem::drop({f});")),
            AsyncKind::Discard(_) => unreachable!("unchecked discard"),
            AsyncKind::If(cond, then_body, else_body) => {
                // The checker forbids rebinding or reuse after a move. A
                // surviving outer binding keeps its original representation.
                self.line(depth, &format!("if {cond} {{"));
                self.block(then_body, depth + 1, &mut armed.clone());
                if !else_body.is_empty() {
                    self.line(depth, "} else {");
                    self.block(else_body, depth + 1, &mut armed.clone());
                }
                self.line(depth, "}");
            }
            AsyncKind::Loop(body) => {
                self.line(depth, "loop {");
                self.block(body, depth + 1, &mut armed.clone());
                self.line(depth, "}");
            }
            AsyncKind::Break => self.line(depth, "break;"),
            AsyncKind::Continue => self.line(depth, "continue;"),
            AsyncKind::Return => self.line(depth, "return;"),
        }
    }
}

/// Returns the expression that moves `name` out. An armed owner is disarmed
/// with `take()`; the tracker forgets it so later uses on this path stay raw.
fn consume_name(name: &str, armed: &mut Vec<String>) -> String {
    match armed.iter().position(|n| n.as_str() == name) {
        Some(i) => {
            armed.remove(i);
            format!("{name}.take()")
        }
        None => name.to_owned(),
    }
}

fn value_src(v: &LValue) -> String {
    match v {
        LValue::None => String::new(),
        LValue::Ref(x) => format!("&{x}"),
        LValue::Literal(s) => format!("{s:?}"),
    }
}
