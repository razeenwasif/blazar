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
    let e = blazar::compile(src).unwrap_err();
    assert_eq!(e.code, code, "{e:?}: {src}");
}

#[test]
fn conflict_requires_a_live_content_reference() {
    let src = corpus("R03");
    let error = blazar::compile(src).unwrap_err();
    assert_eq!(error.code, "E-DOM-001");
    assert!(
        src.lines()
            .nth(error.line - 1)
            .unwrap()
            .contains("b.title =")
    );
    let call = src
        .replace("b.title =", "set_title(b,")
        .replace("into();", "into());");
    rejects(&format!("{}\n{call}", corpus("A04")), "E-DOM-001");
}

#[test]
fn scopes_and_authority() {
    let a = corpus("A04");
    rejects(&a.replace("write(ui)", "read(ui)"), "E-PERM-001");
    rejects(
        &a.replace(
            "node.title = title;",
            "node.title = title; node.title = title;",
        ),
        "E-TYPE",
    );
    rejects(
        &a.replace(
            "let alias_b = &root;",
            "let alias_b = &root; return alias_b;",
        ),
        "E-DOM-002",
    );
    rejects(
        &a.replace("let alias_b = &root;", "let alias_b = &root; tick().await;"),
        "E-DOM-002",
    );
    rejects(
        &a.replace("set_title(alias_a", "} with domain ui { set_title(alias_a"),
        "E-DOM-002",
    );
}

#[test]
fn execute_aliases_and_last_use() {
    let a = corpus("A04");
    assert_eq!(a, include_str!("../examples/domain.blz"));
    blazar::compile(a).unwrap();
    let extra = r#"
fn observe(n: &Cell<WindowNode, d>) uses read(d) {
    let text = &n.title;
    let _ = text.len();
}
fn after(a: &Cell<WindowNode, d>, b: &Cell<WindowNode, d>) uses write(d) {
    let text = &a.title;
    observe(b);
    let _ = text.len();
    set_title(b, "after".into());
    assert_eq!(a.title, "after");
}
"#;
    let body = a
        .split_once("pub fn rename_aliased() {")
        .unwrap()
        .1
        .trim()
        .strip_suffix('}')
        .unwrap()
        .replace(
            "assert_eq!(alias_b.title, \"Baryon\");",
            "assert_eq!(alias_b.title, \"Baryon\"); after(alias_a, alias_b);",
        );
    let program = format!(
        "{a}\n{extra}\npub fn twice() {{ {body} {body} }}\n{}",
        corpus("A02")
    );
    let mut rust = blazar::compile(&program).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    rust.push_str(
        r#"
fn main() {
    use ghost_cell::{GhostCell,GhostToken};
    use std::mem::{size_of,align_of};
    assert_eq!(size_of::<GhostToken<'static>>(),0);
    assert_eq!(size_of::<GhostCell<'static,WindowNode>>(),size_of::<WindowNode>());
    assert_eq!(align_of::<GhostCell<'static,WindowNode>>(),align_of::<WindowNode>());
    rename_aliased();
    twice();
}
"#,
    );
    let dir = std::env::temp_dir().join(format!("blazar-domain-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/main.rs"), &rust).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        format!(
            "[workspace]\n[package]\nname=\"blazar\"\nversion=\"{}\"\nedition=\"2024\"\n[dependencies]\nghost-cell={{version=\"=0.2.6\",default-features=false}}\n",
            env!("CARGO_PKG_VERSION"),
        ),
    )
    .unwrap();
    fs::write(dir.join("Cargo.lock"), include_str!("../Cargo.lock")).unwrap();
    let result = Command::new(env!("CARGO"))
        .current_dir(&dir)
        .args(["run", "--quiet", "--offline", "--locked"])
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .env("RUSTFLAGS", "-Dwarnings")
        .output()
        .unwrap();
    // Deliberately give the generated helper the wrong token. These are
    // simultaneously live brands, not just two non-overlapping lexical scopes.
    rust.push_str(
        r#"
fn wrong_brand(){
    use ghost_cell::{GhostCell,GhostToken};
    GhostToken::new(|mut first|{
        let node=GhostCell::new(WindowNode::default());
        set_title(&node,String::new(),&mut first);
        GhostToken::new(|mut second|set_title(&node,String::new(),&mut second));
    });
}
"#,
    );
    fs::write(dir.join("src/main.rs"), rust).unwrap();
    let wrong = Command::new(env!("CARGO"))
        .current_dir(&dir)
        .args(["check", "--offline", "--locked"])
        .env("CARGO_TARGET_DIR", dir.join("target"))
        .output()
        .unwrap();
    fs::remove_dir_all(&dir).unwrap();
    let errors = String::from_utf8_lossy(&wrong.stderr);
    assert!(
        !wrong.status.success() && errors.contains("E0521"),
        "{errors}"
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

// Exhaust all 2^4 ways to place uses of two content references on either
// side of one write. Earlier uses never discharge a later use.
#[test]
fn two_loan_last_use_matrix() {
    for mask in 0..16 {
        let use_at = |bit: u8, name: &str| {
            if (mask & (1 << bit)) != 0 {
                format!("let _ = {name}.len();")
            } else {
                String::new()
            }
        };
        let src = format!(
            r#"fn check(a: &Cell<WindowNode, d>, b: &Cell<WindowNode, d>) uses write(d) {{
            let first = &a.title;
            let second = &b.title;
            {} {}
            b.title = "next".into();
            {} {}
        }}"#,
            use_at(0, "first"),
            use_at(1, "second"),
            use_at(2, "first"),
            use_at(3, "second")
        );
        if mask & 12 == 0 {
            blazar::compile(&src).unwrap();
        } else {
            rejects(&src, "E-DOM-001");
        }
    }
}

#[test]
fn reviewed_boundaries() {
    let a = corpus("A04");
    rejects(
        &a.replace("set_title(alias_a", "} set_title(alias_a")
            .replace("assert_eq!(alias_b.title, \"Baryon\");\n    }", ""),
        "E-DOM-002",
    );
    rejects(
        &a.replace(
            "set_title(alias_a",
            "let loan = &alias_b.title; set_title(alias_a",
        )
        .replace("assert_eq!", "let _ = loan.len(); assert_eq!"),
        "E-DOM-001",
    );
    rejects(
        "fn spin(a: &Cell<WindowNode, ui>) uses read(ui) { spin(a); }",
        "E-TYPE",
    );
    rejects(
        "fn bad(n: &Cell<WindowNode, ui>) uses read(ui) { return nonexistent; }",
        "E-TYPE",
    );
    rejects(
        "pub fn leak() -> &Cell<WindowNode, ui> { with domain ui {} }",
        "E-DOM-002",
    );
    rejects(
        &a.replace("let alias_a = &root;", "let _ = tick().await;"),
        "E-DOM-002",
    );
    rejects(&a.replace("let alias_a = &root;", "return;"), "E-PARSE");
    rejects(
        &a.replace("let alias_a = &root;", "let __blz_tok = &root;"),
        "E-TYPE",
    );
    blazar::compile("fn rename(t: String, n: &Cell<WindowNode, d>) uses write(d) { n.title = t; }")
        .unwrap();
    assert!(
        !blazar::compile("struct WindowNode {} fn empty() {}")
            .unwrap()
            .contains("ghost_cell")
    );
}

#[test]
fn cli_domain_example() {
    for op in ["check", "emit"] {
        let out = Command::new(env!("CARGO_BIN_EXE_blazar"))
            .args([op, "examples/domain.blz"])
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty());
        if op == "check" {
            assert!(out.stdout.is_empty());
        } else {
            assert_eq!(
                out.stdout,
                blazar::compile(corpus("A04")).unwrap().as_bytes()
            );
        }
    }
}
