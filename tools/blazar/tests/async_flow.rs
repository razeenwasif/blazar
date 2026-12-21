use std::{fs, process::Command};

const FLOW: &str = r#"
async fn choose(g: StreamGuard, flag: bool) {
    loop {
        yield_once().await;
        if flag { break; } else { continue; }
    }
    g.finish("choice");
}
async fn endless(g: StreamGuard) {
    loop {
        yield_once().await;
        continue;
    }
}
async fn child(g: StreamGuard) {
    yield_once().await;
    g.finish("child");
}
async fn transfer(g: StreamGuard) {
    let f = child(g);
    cancel(f);
}
async fn result_flow(req: StreamTurnRequest, flag: bool) -> Result<String, StreamError> {
    let guard = StreamGuard::begin(40) on cancel { guard.cancel(); };
    if flag {
        yield_once().await;
        let text = read_sse(req).await? on err(e) {
            guard.fail(&e);
            return Err(e);
        };
        guard.finish(&text);
        return Ok(text);
    } else {
        yield_once().await;
        let text = read_sse(req).await? on err(e) {
            guard.fail(&e);
            return Err(e);
        };
        guard.finish(&text);
        return Ok(text);
    }
}
"#;

fn run(cmd: &mut Command) {
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn branches_loops_and_linear_future_runtime() {
    let base = include_str!("../examples/async.blz");
    let source = format!("{base}\n{FLOW}");
    let mut rust = blazar::compile(&source).unwrap();
    for (method, action) in [
        ("finish(self, _arg: &str)", "finish"),
        ("fail(self, _err: &StreamError)", "fail"),
    ] {
        let marker = format!("fn {method} {{}}");
        assert!(rust.contains(&marker), "{marker}");
        rust = rust.replace(
            &marker,
            &format!("fn {method} {{ log_cancel(format!(\"{action}:{{}}\", self.turn_id)); }}"),
        );
    }
    rust.push_str(include_str!("fixtures/flow.rs"));
    let dir = std::env::temp_dir().join(format!("blazar-flow-{}", std::process::id()));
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
