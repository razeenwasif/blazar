//! Gate 2: independent path-count oracle for a finite async CFG grammar.
use std::{fs, process::Command};
const PROTOCOL: &str = include_str!("../examples/async.blz");
const CHILD: &str = r#"
async fn child(g:StreamGuard) {
    yield_once().await;
    g.finish("child");
}
"#;

fn action(code: usize, slot: &str) -> String {
    match code {
        0 => String::new(),
        1 => "g.finish(\"ok\");".into(),
        2 => format!("let {slot}=child(g); {slot}.await;"),
        3 => format!("let {slot}=child(g); cancel({slot});"),
        4 => format!("let {slot}=child(g);"),
        _ => unreachable!(),
    }
}

// For one initial owner a terminal path must settle it exactly once.
// An abandoned child (4) cannot count as discharge. No checker states used.
fn complete(edges: &[usize]) -> bool {
    !edges.contains(&4) && edges.iter().filter(|&&edge| edge != 0).count() == 1
}

#[test]
fn combined_control_flow() {
    let mut accepted = Vec::new();
    let mut total = 0;
    // One backedge, two break predecessors, a fallible suspension and
    // distinct success and error actions. Error 5 means implicit propagation.
    for code in 0..5usize.pow(4) * 6 {
        let [back, left, right, ok] = std::array::from_fn(|i| code / 5usize.pow(i as u32) % 5);
        let err = code / 625;
        let handler = if err == 5 {
            String::new()
        } else {
            format!("on err(e) {{ {} return Err(e); }}", action(err, "failed"))
        };
        let src = format!(
            r#"{PROTOCOL}{CHILD}
pub async fn flow(g:StreamGuard, repeat:bool, flag:bool, req:StreamTurnRequest) -> Result<String,StreamError> {{
    loop {{
        yield_once().await;
        if repeat {{ {} continue; }}
        if flag {{ {} break; }} else {{ {} break; }}
    }}
    let text=read_sse(req).await? {handler};
    {}
    Ok(text)
}}"#,
            action(back, "retry"),
            action(left, "a"),
            action(right, "b"),
            action(ok, "done")
        );
        // Any nonempty action on a repeating edge spends the owner.
        let valid = back == 0
            && [left, right]
                .into_iter()
                .all(|exit| complete(&[exit, ok]) && complete(&[exit, err % 5]));
        total += 1;
        match blazar::compile(&src) {
            Ok(rust) if valid => accepted.push(rust),
            Err(e)
                if !valid
                    && matches!(
                        e.code,
                        "E-LIN-001" | "E-LIN-002" | "E-LIN-003" | "E-LIN-004" | "E-CANCEL-003"
                    ) => {}
            result => panic!(
                "case {code} expected {valid}, diagnostic {:?}: {src}",
                result.err()
            ),
        }
    }
    assert_eq!(total, 3750);
    // Both breaks spend (3×3) and both endpoints preserve (2 forms);
    // or both breaks preserve and both endpoints spend (3×3).
    assert_eq!(accepted.len(), 27);
    verify_generated(&accepted, "flow");
}

fn verify_generated(programs: &[String], name: &str) {
    let dir =
        std::env::temp_dir().join(format!("blazar-async-matrix-{name}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let mut root = String::from("#![forbid(unsafe_code)]\n");
    for (i, rust) in programs.iter().enumerate() {
        assert!(rust.starts_with("#![forbid(unsafe_code)]"));
        let module = dir.join(format!("case{i}"));
        fs::create_dir(&module).unwrap();
        fs::write(module.join("mod.rs"), rust).unwrap();
        fs::write(
            module.join("blazar_host.rs"),
            include_str!("fixtures/blazar_host.rs"),
        )
        .unwrap();
        root.push_str(&format!("pub mod case{i};\n"));
    }
    fs::write(dir.join("cases.rs"), root).unwrap();
    let compile = || {
        let mut cmd = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()));
        cmd.args([
            "--edition=2024",
            "-Funsafe-code",
            "-Dwarnings",
            "--crate-type=lib",
            "--out-dir",
        ])
        .arg(&dir);
        cmd
    };
    let runtime = dir.join("librustpp_rt.rlib");
    let build = compile()
        .args(["--crate-name=rustpp_rt", "runtime/src/lib.rs"])
        .output()
        .unwrap();
    let result = if build.status.success() {
        compile()
            .arg(dir.join("cases.rs"))
            .arg("--emit=metadata")
            .arg("--extern")
            .arg(format!("rustpp_rt={}", runtime.display()))
            .output()
            .unwrap()
    } else {
        build
    };
    fs::remove_dir_all(dir).unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn reject(body: &str, code: &str) {
    let src = format!("{PROTOCOL}{CHILD} async fn probe(g:StreamGuard,flag:bool){{{body}}}");
    assert_eq!(blazar::compile(&src).unwrap_err().code, code, "{body}");
}

#[test]
fn diagnostics_on_edges() {
    for (body, code) in [
        (
            "if flag {let x=StreamGuard::begin(1);} g.cancel();",
            "E-LIN-003",
        ),
        ("if flag {g.cancel();}", "E-LIN-002"),
        ("if flag {return;} g.cancel();", "E-LIN-003"),
        ("loop {g.cancel();continue;}", "E-LIN-002"),
        ("loop {g.cancel();}", "E-LIN-002"),
        ("loop {if flag {break;} g.cancel();break;}", "E-LIN-002"),
        (
            "loop {let x=StreamGuard::begin(1);break;} g.cancel();",
            "E-LIN-002",
        ),
        (
            "if flag {let x=StreamGuard::begin(1);yield_once().await;x.cancel();} g.cancel();",
            "E-CANCEL-001",
        ),
        (
            "if flag {let f=child(g);} else {g.cancel();}",
            "E-CANCEL-003",
        ),
        ("let f=child(g); if flag {f.await;}", "E-LIN-002"),
        (
            "loop {let x=StreamGuard::begin(1);let f=child(g);break;}",
            "E-CANCEL-003",
        ),
        ("loop {let f=child(g);break;}", "E-CANCEL-003"),
        (
            "if flag {let f=probe(g,flag);f.await;} else {g.cancel();}",
            "E-TYPE",
        ),
        ("loop {let f=probe(g,flag);cancel(f);break;}", "E-TYPE"),
        ("if g {g.cancel();}", "E-TYPE"),
        ("break;", "E-TYPE"),
        ("continue;", "E-TYPE"),
        ("g.cancel();return;yield_once().await;", "E-TYPE"),
    ] {
        reject(body, code);
    }
}

// Distinguish owner identity from the number of live owners. Each mask
// independently selects a and b. Left transfers to children, right consumes
// directly, and both continuations must discharge the exact residual set.
#[test]
fn two_owners_across_join_and_error() {
    let mut outputs = Vec::new();
    let actions = |mask: usize, transfer: bool| {
        ["a", "b"]
            .into_iter()
            .enumerate()
            .filter(|(i, _)| mask & (1 << i) != 0)
            .map(|(_, n)| {
                if transfer {
                    format!("let task_{n}=child({n}); task_{n}.await;")
                } else {
                    format!("{n}.cancel();")
                }
            })
            .collect::<String>()
    };
    for code in 0..256usize {
        let [left, right, ok, err] = std::array::from_fn(|i| (code >> (2 * i)) & 3);
        let src = format!(
            r#"{PROTOCOL}{CHILD}
pub async fn two(a:StreamGuard,b:StreamGuard,flag:bool,req:StreamTurnRequest)->Result<String,StreamError>{{
    if flag {{ {} }} else {{ {} }}
    let text=read_sse(req).await? on err(e) {{ {} return Err(e); }};
    {}
    Ok(text)
}}"#,
            actions(left, true),
            actions(right, false),
            actions(err, false),
            actions(ok, true)
        );
        let valid = [left, right]
            .into_iter()
            .all(|edge| edge ^ ok == 3 && edge ^ err == 3);
        let result = blazar::compile(&src);
        if valid {
            outputs.push(result.unwrap());
        } else {
            let diagnostic = result.unwrap_err();
            if left != right {
                assert_eq!(diagnostic.code, "E-LIN-002");
            } else {
                assert!(
                    matches!(diagnostic.code, "E-LIN-003" | "E-LIN-004"),
                    "{diagnostic:?}"
                );
            }
        }
    }
    assert_eq!(outputs.len(), 4);
    verify_generated(&outputs, "two");
}

#[test]
fn nested_edges_keep_their_own_scope() {
    let src = format!(
        r#"{PROTOCOL}{CHILD}
async fn nested(g:StreamGuard,flag:bool,again:bool) {{
    loop {{
        loop {{ if flag {{ g.cancel(); return; }} break; }}
        if again {{ yield_once().await; continue; }}
        break;
    }}
    let f=child(g);
    if flag {{ f.await; }} else {{ cancel(f); }}
}}
async fn local(flag:bool) {{
    loop {{
        let g=StreamGuard::begin(1) on cancel {{ g.cancel(); }};
        yield_once().await;
        g.cancel();
        if flag {{ break; }}
    }}
    let g=StreamGuard::begin(2);
    g.finish("ok");
}}"#
    );
    verify_generated(&[blazar::compile(&src).unwrap()], "nested");
}
