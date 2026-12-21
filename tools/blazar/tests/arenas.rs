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

fn rejects(src: &str, code: &str) {
    let err = blazar::compile(src).unwrap_err();
    assert_eq!(err.code, code, "{err:?}\n{src}");
}

#[test]
fn rejects_brand_and_indirect_mutation() {
    rejects(snippet("R04"), "E-ARENA-001");
    rejects(snippet("R05"), "E-TETHER-001");
    let indirect = format!(
        "{}\nfn forward(a: &mut Arena<Session>, key: Key<Session>) {{ evict_session(a,key); }}",
        snippet("R05").replace("evict_session(sessions, k2);", "forward(sessions, k2);")
    );
    rejects(&indirect, "E-TETHER-001");
    for kind in ["tether mut s", "tether s"] {
        let direct = snippet("R05").replace("tether mut s", kind).replace(
            "evict_session(sessions, k2);",
            "let _ = sessions.remove_by_key(k2);",
        );
        rejects(&direct, "E-TETHER-001");
    }
    rejects(
        &snippet("R04").replace("let _ = second.get(h);", "return h;"),
        "E-ARENA-002",
    );
    for op in ["return s;", "tick().await;"] {
        rejects(
            &snippet("R05").replace("evict_session(sessions, k2);", op),
            "E-TETHER-002",
        );
    }
}

fn run(cmd: &mut Command) {
    let result = cmd.output().unwrap();
    assert!(
        result.status.success(),
        "{cmd:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}
#[test]
fn generated_session_and_node_program() {
    let src = format!("{}\n{}", snippet("A05"), snippet("A06"));
    assert_eq!(src, include_str!("../examples/arena.blz"));
    let rust = blazar::compile(&src).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    let (setup, body) = rust.split_once("for &d in deltas").unwrap();
    assert_eq!(setup.matches(".get_disjoint_mut_keys(").count(), 1);
    assert!(!body.contains(".get"));
    let dir = std::env::temp_dir().join(format!("blazar-arenas-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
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
    let output = dir.join("run");
    let main = dir.join("main.rs");
    fs::write(&main, format!("{rust}\n{HARNESS}")).unwrap();
    run(Command::new(&rustc)
        .args(["--edition=2024", "-Dwarnings", "-Funsafe-code", "--extern"])
        .arg(format!("rustpp_rt={}", lib.display()))
        .arg(&main)
        .arg("-o")
        .arg(&output));
    run(&mut Command::new(&output));
    fs::remove_dir_all(dir).unwrap();
}

const HARNESS: &str = r#"
fn main(){
    assert!(session_lifecycle().unwrap());
    rustpp_rt::with_arena(|mut nodes|{
        let left=nodes.insert(Node{x:1.0}).unwrap();
        let right=nodes.insert(Node{x:2.0}).unwrap();
        let a=nodes.to_key(left);
        let b=nodes.to_key(right);
        step_pair(&mut nodes,b,a,&[0.5;4096]).unwrap();
        assert_eq!(nodes.get(left).unwrap().x,-2047.0);
        assert_eq!(nodes.get(right).unwrap().x,2050.0);
        assert_eq!(step_pair(&mut nodes,a,a,&[]),Err(TetherError::InvalidPair));
        nodes.remove(left).unwrap();
        let new=nodes.insert(Node{x:10.0}).unwrap();
        assert!(nodes.get(left).is_none() && nodes.get_by_key(a).is_none());
        assert_eq!(step_pair(&mut nodes,b,a,&[9.0]),Err(TetherError::InvalidPair));
        assert_eq!(nodes.get(right).unwrap().x,2050.0);
        assert_eq!(nodes.get(new).unwrap().x,10.0);
        rustpp_rt::with_arena(|mut other|{
            let h=other.insert(Node{x:5.0}).unwrap();
            let foreign=other.to_key(h);
            assert_eq!(step_pair(&mut nodes,b,foreign,&[9.0]),Err(TetherError::InvalidPair));
        }).unwrap();
    }).unwrap();
}
"#;

#[test]
fn review_boundaries() {
    rejects("pub fn f(Theme: Key<Node>) {}", "E-TYPE");
    rejects("pub fn f() { with arena SessionId: Session {} }", "E-TYPE");
    rejects(
        &snippet("A05").replace("Key<Session>", "Key<Node>"),
        "E-TYPE",
    );
    rejects(
        &snippet("A06").replace("tether mut", "tether"),
        "E-PERM-001",
    );
    rejects(
        &snippet("R04").replace("let _ = second.get(h);", "h"),
        "E-ARENA-002",
    );
    for op in ["s", "return s", "tick().await"] {
        rejects(
            &format!(
                "fn f(a: &mut Arena<Session>, k: Key<Session>) {{ tether mut s = a[k] else {{ return; }} {{ {op} }} }}"
            ),
            "E-TETHER-002",
        );
    }
    let indirect = snippet("R05").replace("evict_session(sessions, k2);", "forward(sessions, k2);");
    let error = blazar::compile(&format!(
        "{indirect} fn forward(a: &mut Arena<Session>, k: Key<Session>) {{ evict_session(a,k); }}"
    ))
    .unwrap_err();
    assert!(error.message.contains("structural"), "{error:?}");
}
