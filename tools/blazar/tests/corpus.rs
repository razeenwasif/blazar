use std::{fs, process::Command};

fn snippet(id: &str) -> &'static str {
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

#[test]
fn r01_rejects_shared_receiver_at_call() {
    let source = format!("{}\n{}", snippet("A01"), snippet("R01"));
    let error = blazar::compile(&source).unwrap_err();
    assert_eq!(error.code, "E-PERM-001");
    assert!(
        source
            .lines()
            .nth(error.line - 1)
            .unwrap()
            .contains("begin_turn(router, tok)")
    );
}

#[test]
fn a01_and_exclusive_caller_lower_to_safe_rust() {
    let source = format!(
        "{}\n{}",
        snippet("A01"),
        snippet("R01").replace("&RouterState", "&mut RouterState")
    );
    let output = blazar::compile(&source).unwrap();
    assert!(output.contains("#![forbid(unsafe_code)]"));
    assert!(output.contains("BeginTurnView<'r0, 'r1, 'r2>"));
    assert_eq!(
        snippet("A01").trim(),
        include_str!("../examples/turn.blz").trim()
    );
    rustc(&format!(
        "{output} {HARNESS}",
        HARNESS = r#"
fn keep_live(router: &mut RouterState, tok: CancellationToken) -> &BridgeSettings {
    let live = &router.preferences.settings;
    begin_turn(BeginTurnView { preferences: &router.preferences, session: &router.session, streaming: &mut router.streaming }, tok);
    live
}
"#
    ));
}

#[test]
fn generated_names_and_nested_types() {
    let src = "struct R { region a { n: u64 } } fn _1(x: view R) uses write(x.a) { x.a.n += 1; }";
    rustc(&blazar::compile(src).unwrap());
    let collision =
        "struct u { region _64 { n: u64 } } fn f(x: view u) uses write(x._64) { x._64.n += 1; }";
    rustc(&blazar::compile(collision).unwrap());
    let deep = src.replace("u64", &"Option<".repeat(50_000));
    assert_eq!(blazar::compile(&deep).unwrap_err().code, "E-PARSE");
}

fn rustc(source: &str) {
    let result = compile_rust(source);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn compile_rust(source: &str) -> std::process::Output {
    let dir = std::env::temp_dir().join(format!(
        "blazar-{}-{}",
        std::process::id(),
        std::thread::current().name().unwrap()
    ));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("lib.rs"), source).unwrap();
    let result = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args([
            "--edition=2024",
            "--crate-type=lib",
            "--emit=metadata",
            "-Funsafe-code",
            "-Dwarnings",
            "lib.rs",
        ])
        .output()
        .unwrap();
    fs::remove_dir_all(dir).unwrap();
    result
}

// Two flat regions, each absent/read/write. Exclude the empty signature.
fn effects(n: usize) -> String {
    ["left", "right"]
        .into_iter()
        .zip([n % 3, n / 3])
        .filter_map(|(region, perm)| match perm {
            1 => Some(format!("read(x.{region})")),
            2 => Some(format!("write(x.{region})")),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[test]
fn all_two_region_call_projections() {
    let record = "struct Pair { region left { n: u64 } region right { n: u64 } }";
    let mut accepted = record.to_owned();
    for required in 1..9 {
        let callee = format!(
            "fn take{required}(x: view Pair) uses {} {{}}",
            effects(required)
        );
        accepted.push_str(&callee);
        for available in 1..9 {
            let caller = format!(
                "fn give{available}_{required}(x: view Pair) uses {} {{ take{required}(x); }}",
                effects(available)
            );
            let result = blazar::compile(&format!("{record}{callee}{caller}"));
            if available % 3 >= required % 3 && available / 3 >= required / 3 {
                result.unwrap();
                accepted.push_str(&caller);
            } else {
                assert_eq!(result.unwrap_err().code, "E-PERM-001", "{caller}");
            }
        }
    }
    rustc(&blazar::compile(&accepted).unwrap());
}

#[test]
fn invalid_bodies_and_conflicting_declarations_fail_closed() {
    let valid = snippet("A01");
    for (from, to, code, marker) in [
        (
            "write(router.streaming)",
            "read(router.streaming)",
            "E-PERM-001",
            "Some(tok)",
        ),
        (
            "write(router.streaming)",
            "read(router.streaming), write(router.streaming)",
            "E-PERM-001",
            "uses",
        ),
        (
            "read(router.session)",
            "read(router.unknown)",
            "E-TYPE",
            "uses",
        ),
        ("&router.session.", "&router.typo.", "E-TYPE", "typo"),
        (
            "Some(tok);",
            "Some(tok); router.streaming.active_cancel = Some(tok);",
            "E-TYPE",
            "Some(tok)",
        ),
        ("+= 1;", "+= 1; unsafe {}", "E-PARSE", "unsafe"),
        ("+= 1;", "+= 1; return router;", "E-PARSE", "return"),
        ("+= 1;", "+= 18446744073709551616;", "E-PARSE", "+="),
    ] {
        let src = valid.replace(from, to);
        let error = blazar::compile(&src).unwrap_err();
        assert_eq!(error.code, code, "{to}");
        assert!(
            src.lines().nth(error.line - 1).unwrap().contains(marker),
            "{error:?}"
        );
    }
}

#[test]
fn shared_wrapper_and_region_name_collision() {
    let src = "struct R { region data { n: u64 } } struct RData {}
    fn inspect(r: view R) uses read(r.data) { let n = &r.data.n; }
    fn caller(r: &R) { inspect(r); }
    fn bump(r: &mut R) { r.data.n += 1; inspect(r); }";
    let output = blazar::compile(src).unwrap();
    assert!(output.contains("pub struct RData2"));
    rustc(&output);
}

#[test]
fn reject_unchecked_call_shapes() {
    for (body, code) in [("f();", "E-TYPE"), ("f(x);", "E-PERM-001")] {
        let src = format!(
            "struct R {{ region a {{ n: u64 }} }} fn f(x: view R) uses write(x.a) {{}} fn g(x: &R) {{ {body} }}"
        );
        assert_eq!(blazar::compile(&src).unwrap_err().code, code);
    }
}

#[test]
fn repeated_forward_reborrow() {
    let src = "struct R { region data { n: u64 } }
    fn twice(r: view R) uses write(r.data) { bump(r); bump(r); }
    fn bump(r: view R) uses write(r.data) { r.data.n += 1; }";
    rustc(&blazar::compile(src).unwrap());
}

#[test]
fn cli_contract() {
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_blazar"))
            .args(args)
            .output()
            .unwrap()
    };
    let checked = run(&["check", "examples/turn.blz"]);
    assert!(checked.status.success() && checked.stdout.is_empty() && checked.stderr.is_empty());
    let emitted = run(&["emit", "examples/turn.blz"]);
    assert!(emitted.status.success() && emitted.stderr.is_empty());
    assert_eq!(
        emitted.stdout,
        blazar::compile(snippet("A01")).unwrap().as_bytes()
    );
    for (args, marker) in [
        (vec!["bad"], "usage:"),
        (vec!["check", "missing.blz"], "missing.blz:"),
        (vec!["emit", "Cargo.toml"], "Cargo.toml:1: E-PARSE:"),
    ] {
        let out = run(&args);
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains(marker));
    }
}

#[test]
fn a02_keeps_only_the_theme_loan() {
    let output = blazar::compile(snippet("A02")).unwrap();
    let probe = format!(
        "{output} {}",
        r#"
fn probe(app: &mut AppState) -> &Theme {
    let theme = refresh_and_theme(RefreshAndThemeView {
        config: &app.config, __leaf1: &mut app.layout.canvas
    });
    app.layout.canvas.dirty = false;
    app.layout.sidebar.width = 5.0;
    theme
}
"#
    );
    rustc(&probe);
    let denied = compile_rust(&probe.replace(
        "app.layout.canvas.dirty = false;",
        "app.config.theme = Theme(2);",
    ));
    assert!(!denied.status.success());
    assert!(String::from_utf8_lossy(&denied.stderr).contains("E0506"));
    for (from, to, code) in [
        (
            "&app.config Theme",
            "&app.layout.canvas Theme",
            "E-PERM-003",
        ),
        ("&app.config Theme", "&app.config bool", "E-PERM-003"),
        (
            "write(app.layout.canvas)",
            "read(app.layout.canvas)",
            "E-PERM-001",
        ),
        ("write(app.layout.canvas)", "write(app.layout)", "E-TYPE"),
        ("dirty: bool", "dirty: u64", "E-TYPE"),
    ] {
        assert_eq!(
            blazar::compile(&snippet("A02").replace(from, to))
                .unwrap_err()
                .code,
            code,
            "{to}"
        );
    }
}

const TREE: &str =
    "struct R { region a { region b { n: u64 } region c { n: u64 } } region __leaf0 { n: u64 } }";
#[test]
fn transitive_effects_and_nested_return() {
    let src = format!(
        "{TREE}
    pub fn get(x: view R) -> &x.a.c u64 uses write(x.a.b), read(x.a.c), read(x.__leaf0) {{
        helper(x); &x.a.c.n
    }}
    fn helper(y: view R) {{ let old = &y.a.b.n; bump(y); }}
    fn bump(z: view R) {{ z.a.b.n += 1; }}
    fn call(x: &mut R) {{ get(x); }}
    fn nothing(x: view R) {{}}
    pub fn empty(x: view R) {{ nothing(x); }}"
    );
    rustc(&blazar::compile(&src).unwrap());
    for denied in [
        src.replace("write(x.a.b)", "read(x.a.b)"),
        src.replace("fn helper", "pub fn helper"),
    ] {
        assert_eq!(blazar::compile(&denied).unwrap_err().code, "E-PERM-001");
    }
    assert_eq!(
        blazar::compile(&src.replace("&x.a.c.n", "&x.a.b.n"))
            .unwrap_err()
            .code,
        "E-PERM-003"
    );
}

#[test]
fn cycle_contracts() {
    // §7.2 requires explicit uses on recursive cycles even for public functions.
    let spin = format!("{TREE} pub fn spin(x: view R) {{ spin(x); }}");
    assert_eq!(blazar::compile(&spin).unwrap_err().code, "E-PERM-001");
    let src = format!(
        "{TREE} fn f(x: view R) uses read(x.a.b) {{ g(x); h(x); }}
        fn g(x: view R) uses read(x.a.b) {{ f(x); }}
        fn h(x: view R) {{ g(x); }}"
    );
    assert_eq!(blazar::compile(&src).unwrap_err().code, "E-PERM-001");
    blazar::compile(&src.replace("fn h(x: view R)", "fn h(x: view R) uses read(x.a.b)")).unwrap();
}

#[test]
fn type_errors_precede_inference() {
    for bad in [
        "fn f(f: view R) { f(f); }",
        "fn spin(x: &R) { spin(x); }",
        "pub fn caller(x: view R) { bad(x); } fn bad(x: view R) { wrong.a.b.n += 1; }",
        "struct S { region z { n: u64 } } pub fn caller(x: view R) { bad(x); }
         fn bad(x: view R) { bump(x); } fn bump(y: view S) { y.z.n += 1; }",
    ] {
        assert_eq!(
            blazar::compile(&format!("{TREE} {bad}")).unwrap_err().code,
            "E-TYPE",
            "{bad}"
        );
    }
}

#[test]
fn tail_alone_infers_read() {
    let src = format!(
        "{TREE} fn get(x: view R) -> &x.a.b u64 {{ &x.a.b.n }}
        fn good(r: &R) {{ get(r); }}"
    );
    rustc(&blazar::compile(&src).unwrap());
    let bad = format!("{src} pub fn bad(x: view R) {{ get(x); }}");
    assert_eq!(blazar::compile(&bad).unwrap_err().code, "E-PERM-001");
}
