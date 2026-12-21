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
const TICKET: &str = "linear struct Ticket { id: u64 }
impl Ticket {
 pub fn begin(id:u64) -> Self { Self { id } }
 pub consume fn close(self) {}
}";
fn program(body: &str) -> String {
    format!("{TICKET} fn run(flag:bool) {{ let a=Ticket::begin(1); {body} }}")
}
fn rejects(src: &str, code: &str) {
    let e = blazar::compile(src).unwrap_err();
    assert_eq!(e.code, code, "{e:?}\n{src}");
}
#[test]
fn error_edges() {
    let a = corpus("A07");
    let r = corpus("R06");
    let decl = a.split_once("pub fn run_sync_turn").unwrap().0;
    let src = format!("{decl}{r}");
    let e = blazar::compile(&src).unwrap_err();
    assert_eq!(e.code, "E-LIN-001");
    assert!(
        src.lines()
            .nth(e.line - 1)
            .unwrap()
            .contains("fetch_response()?")
    );
    for removed in ["guard.finish(&text);", "guard.fail(&e);"] {
        rejects(&a.replace(removed, ""), "E-LIN-003");
    }
    rejects(&a.replace("return Err(e);", ""), "E-TYPE");
    rejects(
        &a.replace("guard.fail(&e);", "guard.fail(&e); guard.fail(&e);"),
        "E-LIN-004",
    );
    let early = src
        .replace("let text =", "guard.finish(\"done\"); let text =")
        .replace("guard.finish(&text);", "");
    blazar::compile(&early).unwrap();
}

#[test]
fn branch_matrix() {
    // For each of two guards each edge independently consumes or preserves it.
    // The continuation consumes exactly the left edge's residual owners.
    let consume = |mask: usize| {
        ["a.close();", "b.close();"]
            .into_iter()
            .enumerate()
            .filter_map(|(i, stmt)| (mask & (1 << i) != 0).then_some(stmt))
            .collect::<String>()
    };
    for left in 0..4 {
        for right in 0..4 {
            let src = program(&format!(
                "let b=Ticket::begin(2); if flag {{ {} }} else {{ {} }} {}",
                consume(left),
                consume(right),
                consume(3 ^ left)
            ));
            if left == right {
                blazar::compile(&src).unwrap();
            } else {
                rejects(&src, "E-LIN-002");
            }
        }
    }
}
#[test]
fn loops_and_transfers() {
    for body in [
        "loop { a.close(); continue; }",
        "loop { a.close(); }",
        "loop { if flag { a.close(); break; } else { break; } }",
        "loop { let x=Ticket::begin(3); break; } a.close();",
        "let b = if flag { a } else { Ticket::begin(2) }; b.close();",
    ] {
        rejects(&program(body), "E-LIN-002");
    }
    for body in [
        "a.close(); a.close();",
        "let b=a; a.close(); b.close();",
        "std::mem::forget(a);",
        "Box::leak(a);",
        "let _ = a;",
        "let b=a.clone();",
        "unknown(a);",
    ] {
        rejects(&program(body), "E-LIN-004");
    }
    rejects(&program("if flag {return;} a.close();"), "E-LIN-003");
    rejects(
        &format!("{} fn f(x: Ticket) {{}}", program("f(a);")),
        "E-LIN-003",
    );
}

#[test]
fn executable_paths() {
    let a = corpus("A07");
    assert_eq!(a, include_str!("../examples/linear.blz"));
    let mut rust = blazar::compile(&format!("{a}\n{TICKET}\n{EXTRA}")).unwrap();
    assert!(rust.starts_with("#![forbid(unsafe_code)]"));
    assert!(!rust.contains("impl Drop"));
    // Instrument only the otherwise empty fixture method bodies.
    for (method, counter) in [
        ("finish(self, _arg: &str)", "SUCCESS"),
        ("fail(self, _err: &StreamError)", "FAILURE"),
        ("close(self)", "CLOSE"),
    ] {
        let marker = format!("fn {method} {{}}");
        assert!(rust.contains(&marker));
        rust = rust.replace(
            &marker,
            &format!("fn {method} {{ {counter}.fetch_add(1, Ordering::Relaxed); }}"),
        );
    }
    rust.push_str(HARNESS);
    let dir = std::env::temp_dir().join(format!("blazar-linear-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("main.rs"), rust).unwrap();
    let build = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args([
            "--edition=2024",
            "-Dwarnings",
            "-Funsafe-code",
            "main.rs",
            "-o",
            "check",
        ])
        .output()
        .unwrap();
    let result = if build.status.success() {
        Command::new(dir.join("check")).output().unwrap()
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
const EXTRA: &str = r#"
fn choose(flag:bool){
 let g=if flag { Ticket::begin(1) } else { Ticket::begin(2) };
 let h=pass(g);
 if flag { settle(h); return; }
 loop { if flag {continue;} h.close(); break; }
}
fn settle(t:Ticket){t.close();}
fn pass(t:Ticket)->Ticket{t}
"#;
const HARNESS: &str = r#"
use std::sync::atomic::{AtomicUsize,Ordering};
static SUCCESS:AtomicUsize=AtomicUsize::new(0);
static FAILURE:AtomicUsize=AtomicUsize::new(0);
static CLOSE:AtomicUsize=AtomicUsize::new(0);
fn main(){
    assert_eq!(run_sync_turn(1,||Ok("answer".into())).ok().as_deref(),Some("answer"));
    assert_eq!(SUCCESS.load(Ordering::Relaxed),1);
    assert_eq!(FAILURE.load(Ordering::Relaxed),0);
    assert!(run_sync_turn(2,||Err(StreamError{})).is_err());
    assert_eq!(SUCCESS.load(Ordering::Relaxed),1);
    assert_eq!(FAILURE.load(Ordering::Relaxed),1);
    choose(true); choose(false);
    assert_eq!(CLOSE.load(Ordering::Relaxed),2);
}
"#;

#[test]
fn reviewed_edges() {
    let a = corpus("A07");
    rejects(&a.replace("return Err(e);", "Err(e)"), "E-PARSE");
    rejects(&a.replace("StreamGuard", "str"), "E-TYPE");
    for tail in ["if flag { a } a", "loop { a }"] {
        rejects(
            &format!("{TICKET} fn bad(flag:bool)->Ticket {{let a=Ticket::begin(1); {tail}}}"),
            "E-PARSE",
        );
    }
    for escape in ["mem::forget(a);", "let b=if flag { a.clone() } else { a };"] {
        rejects(&program(escape), "E-LIN-004");
    }
    blazar::compile(&format!(
        "{TICKET} fn nested(flag:bool) {{ if flag {{}} let a=Ticket::begin(1); a.close(); }}"
    ))
    .unwrap();
}
