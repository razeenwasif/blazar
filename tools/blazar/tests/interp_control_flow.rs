//! `return`, `break` and `continue` inside an `if`, `match` or block that is the last thing in its
//! enclosing block. The parser makes that construct the block's tail expression, and the interpreter
//! used to drop the control flow, so `blazar test` disagreed with the compiled program.
#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;

use blazar::interp::{Value, eval_fn};

const SOURCE: &str = r#"
pub fn nested(n: u64, a: bool, b: bool) -> u64 {
    if n >= 30 {
        if a {
            return 1;
        }
        if b {
            return 2;
        }
    }
    if n >= 200 {
        return 4;
    }
    return 0;
}
pub fn deep(n: u64, a: bool, b: bool) -> u64 {
    if n > 0 {
        if a {
            if b {
                return 7;
            } else {
                return 8;
            }
        }
    }
    return 9;
}
pub fn stops(n: u64, a: bool, b: bool) -> u64 {
    let mut i: u64 = 0;
    while i < 1000 {
        i += 1;
        if a {
            if i >= n {
                break;
            }
        }
    }
    return i;
}
pub fn skips(n: u64, a: bool, b: bool) -> u64 {
    let mut i: u64 = 0;
    let mut seen: u64 = 0;
    while i < n {
        i += 1;
        if i > 3 {
            if a {
                continue;
            }
            if b {
                return 100 + i;
            }
            seen += 1;
        }
    }
    return seen;
}
pub fn matched(n: u64, a: bool, b: bool) -> u64 {
    let v: Option<u64> = n.checked_sub(5);
    if a {
        match v {
            Some(x) => {
                if b {
                    return x;
                }
            }
            None => {
                return 50;
            }
        }
    }
    return 60;
}
test "routes to the general language" { assert(true); }
"#;

#[test]
fn control_flow_in_tail_position_matches_compiled_code() {
    let mut cases = Vec::new();
    for name in ["nested", "deep", "stops", "skips", "matched"] {
        for n in [0_u64, 1, 4, 10, 40, 240] {
            for (a, b) in [(false, false), (false, true), (true, false), (true, true)] {
                cases.push((name, n, a, b));
            }
        }
    }
    let calls: String = cases
        .iter()
        .map(|(f, n, a, b)| format!("println!(\"{{}}\", {f}({n}, {a}, {b}));"))
        .collect();
    let dir = std::env::temp_dir().join(format!("blazar_flow_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let (rs, bin) = (dir.join("main.rs"), dir.join("app"));
    let rust = blazar::compile(SOURCE).expect("compile");
    fs::write(&rs, format!("{rust}\nfn main() {{ {calls} }}\n")).expect("write");
    let built = Command::new("rustc")
        .args(["--edition=2024", "-Funsafe-code"])
        .arg(&rs)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("rustc");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = Command::new(&bin).output().expect("run");
    let _ = fs::remove_dir_all(&dir);
    assert!(out.status.success());
    let stdout = String::from_utf8(out.stdout).expect("utf8");
    let compiled: Vec<&str> = stdout.lines().collect();
    assert_eq!(compiled.len(), cases.len());
    for ((name, n, a, b), want) in cases.iter().zip(compiled) {
        let args = vec![Value::U64(*n), Value::Bool(*a), Value::Bool(*b)];
        let got = eval_fn(SOURCE, name, args).expect("interpret");
        assert_eq!(got.return_val.to_string(), want, "{name}({n}, {a}, {b})");
    }
}
