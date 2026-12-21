use std::{fs, process::Command};
fn corpus(id: &str) -> &'static str {
    include_str!("../../../docs/lang/CORPUS.md")
        .split_once(&format!("### {id} —"))
        .unwrap()
        .1
        .split_once("```rust\n")
        .unwrap()
        .1
        .split_once("```")
        .unwrap()
        .0
}
fn rejects(src: &str, code: &str) {
    let err = blazar::compile(src).unwrap_err();
    assert_eq!(err.code, code, "{err:?}\n{src}");
}
const LOCAL: &str = r#"
pub async fn local(tag: String, id: u64) {
    let guard = StreamGuard::begin(id) on cancel {
        log_cancel(tag);
        guard.cancel();
    };
    yield_once().await;
    guard.finish("ok");
}
"#;
const CHILD: &str = r#"
async fn child(g: StreamGuard) {
    yield_once().await;
    g.finish("done");
}
pub async fn parent(g: StreamGuard) {
    let f = child(g);
    f.await;
}
"#;

#[test]
fn cancellation_contracts() {
    rejects(corpus("R07"), "E-CANCEL-001");
    rejects(corpus("R08"), "E-CAPTURE-001");
    let a = corpus("A08");
    rejects(
        &a.replace(
            " on err(e) {\n        guard.fail(&e);\n        return Err(e);\n    }",
            "",
        ),
        "E-LIN-001",
    );
    rejects(&a.replace("guard.fail(&e);", ""), "E-LIN-003");
    rejects(&a.replace("guard.finish(&text);", ""), "E-LIN-003");
    let local = format!("{a}{LOCAL}");
    for replacement in [
        "",
        "guard.cancel(); guard.cancel();",
        "yield_once().await; guard.cancel();",
    ] {
        rejects(
            &local.replace("guard.cancel();", replacement),
            "E-CANCEL-002",
        );
    }
    rejects(
        &local.replace("log_cancel(tag);", "log_cancel(guard);"),
        "E-CAPTURE-001",
    );
    rejects(
        &format!(
            "{a} async fn unsafe_wait(id:u64) {{ let g=StreamGuard::begin(id); yield_once().await; g.finish(\"ok\"); }}"
        ),
        "E-CANCEL-001",
    );
}
#[test]
fn children_are_obligations() {
    let src = format!("{}{CHILD}", corpus("A08"));
    for exit in [
        "",
        "drop(f);",
        "std::mem::forget(f);",
        "cancel(f); f.await;",
    ] {
        rejects(&src.replace("f.await;", exit), "E-CANCEL-003");
    }
    rejects(
        &src.replace("f.await;", "f.await; g.finish(\"oops\");"),
        "E-LIN-004",
    );
}

fn run(cmd: &mut Command) {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn poll_and_drop_emitted_code() {
    let a = corpus("A08");
    assert_eq!(a, include_str!("../examples/async.blz"));
    blazar::compile(a).unwrap();
    let flow = include_str!("../examples/async_flow.blz");
    blazar::compile(flow).unwrap();
    let flow = &flow[flow.find("pub async fn poll_turn").unwrap()..];
    let source = format!(
        "{}\n{a}{flow}{LOCAL}{CHILD}
        pub async fn forever(g:StreamGuard) {{ loop {{ yield_once().await; }} }}
         pub async fn stop(g: StreamGuard) {{ let f=child(g); cancel(f); }}",
        corpus("A07")
    );
    let mut rust = blazar::compile(&source).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    for (method, action) in [
        ("finish(self, _arg: &str)", "finish"),
        ("fail(self, _err: &StreamError)", "fail"),
    ] {
        let marker = format!("fn {method} {{}}");
        assert!(rust.contains(&marker));
        rust = rust.replace(
            &marker,
            &format!("fn {method} {{ log_cancel(format!(\"{action}:{{}}\",self.turn_id)); }}"),
        );
    }
    rust.push_str(include_str!("fixtures/poll.rs"));
    let dir = std::env::temp_dir().join(format!("blazar-async-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(
        dir.join("blazar_host.rs"),
        include_str!("fixtures/blazar_host.rs"),
    )
    .unwrap();
    fs::write(dir.join("main.rs"), rust).unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let lib = dir.join("librustpp_rt.rlib");
    run(Command::new(&rustc)
        .args([
            "--edition=2024",
            "-Funsafe-code",
            "-Dwarnings",
            "--crate-type=rlib",
            "--crate-name=rustpp_rt",
            "runtime/src/lib.rs",
            "-o",
        ])
        .arg(&lib));
    run(Command::new(&rustc).current_dir(&dir).args([
        "--edition=2024",
        "-Dwarnings",
        "-Funsafe-code",
        "--extern",
        "rustpp_rt=librustpp_rt.rlib",
        "main.rs",
        "-o",
        "check",
    ]));
    run(&mut Command::new(dir.join("check")));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn lowering_boundaries() {
    let a = corpus("A08");
    for code in [
        "async fn recurse() { let f = recurse(); f.await; }",
        "async fn first() { let f = second(); f.await; } async fn second() { let g = first(); cancel(g); }",
    ] {
        rejects(code, "E-TYPE");
    }
    rejects(
        "async fn child(tag:&str) {} async fn f(tag:&str) { let x = child(tag); x.await; }",
        "E-CAPTURE-001",
    );
    rejects(
        &format!(
            "{a} async fn bad(g:StreamGuard) {{ let x=StreamGuard::begin(1) on cancel {{ g.cancel(); x.cancel(); }}; g.finish(\"done\"); x.finish(\"done\"); }}"
        ),
        "E-CAPTURE-001",
    );
    rejects(
        &format!("{a}{LOCAL}").replace("guard.cancel();", "guard.cancel()?;"),
        "E-CANCEL-002",
    );
    rejects(
        &a.replace(
            "abort_turn_nonblocking(self.turn_id)",
            "abort_turn_nonblocking(self.unknown)",
        ),
        "E-TYPE",
    );
    rejects(
        &a.replace("req: StreamTurnRequest", "__blz_ok: StreamTurnRequest"),
        "E-TYPE",
    );
}

#[test]
fn handler_exits_and_discard_forms() {
    let a = corpus("A08");
    rejects(&a.replace("return Err(e);", "Err(e)"), "E-PARSE");
    let child = format!("{a}{CHILD}");
    for op in ["let _ = f;", "mem::forget(f);"] {
        rejects(&child.replace("f.await;", op), "E-CANCEL-003");
    }
    for op in ["tick().await;", "try_cleanup()?;", "guard.cancel()?;"] {
        rejects(
            &format!("{a}{LOCAL}").replace("guard.cancel();", op),
            "E-CANCEL-002",
        );
    }
}
