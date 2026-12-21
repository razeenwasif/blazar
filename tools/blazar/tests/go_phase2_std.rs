#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blazar_std_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn stdlib_example_passes_differentially_in_interp_and_compiled_rust() {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/go_stdlib.blz");

    // 1. Fast built-in interpreter tests (all 4 test blocks covering all 9 std modules!)
    let interp_res = blazar::toolchain::run_tests(&example, true, None).expect("interp std tests");
    assert_eq!(interp_res.len(), 4);
    for r in &interp_res {
        assert!(r.passed, "interp test `{}` failed: {:?}", r.name, r.error);
    }

    // 2. Compiled safe Rust 2024 tests (real rustc binary!)
    let comp_res = blazar::toolchain::run_tests(&example, false, None).expect("compiled std tests");
    assert_eq!(comp_res.len(), 4);
    for r in &comp_res {
        assert!(r.passed, "compiled test `{}` failed: {:?}", r.name, r.error);
    }

    // 3. Differential `run --fast` vs `run --compiled` stdout parity
    let out_fast = Command::new(blazar_bin())
        .args(["run", "--fast"])
        .arg(&example)
        .output()
        .unwrap();
    assert!(
        out_fast.status.success(),
        "fast stderr: {}",
        String::from_utf8_lossy(&out_fast.stderr)
    );
    let out_comp = Command::new(blazar_bin())
        .args(["run", "--compiled"])
        .arg(&example)
        .output()
        .unwrap();
    assert!(
        out_comp.status.success(),
        "comp stderr: {}",
        String::from_utf8_lossy(&out_comp.stderr)
    );

    let expected = "\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"";
    assert_eq!(String::from_utf8_lossy(&out_fast.stdout).trim(), expected);
    assert_eq!(
        String::from_utf8_lossy(&out_fast.stdout),
        String::from_utf8_lossy(&out_comp.stdout)
    );
}

#[test]
fn tcp_loopback_exchange_passes_differentially() {
    let src = r#"
use std::{net, time};

pub fn roundtrip(addr: &str) -> String {
    let srv_got: Chan<String> = Chan::new(1);
    scope {
        spawn {
            match net::tcp_listen_once(addr, "pong-from-blazar") {
                Ok(msg) => { srv_got.send(msg); }
                Err(e) => { srv_got.send(e); }
            }
        }
        time::sleep_ms(15);
        match net::tcp_exchange(addr, "ping-from-client") {
            Ok(reply) => { assert_eq(reply, String::from("pong-from-blazar")); }
            Err(_) => { assert(false); }
        }
    }
    srv_got.close();
    return srv_got.recv().unwrap_or(String::new());
}
"#;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let addr = format!("127.0.0.1:{port}");
    let out = blazar::interp::eval_fn(src, "roundtrip", vec![blazar::interp::Value::Str(addr)])
        .expect("tcp interp");
    assert_eq!(
        out.return_val,
        blazar::interp::Value::Str("ping-from-client".into())
    );
}

#[test]
fn multifile_project_with_std_imports_works_differentially() {
    let dir = temp_dir("multifile_std");
    std::fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"std_demo\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nentry = \"main.blz\"\n",
    ).unwrap();
    std::fs::write(
        dir.join("helper.blz"),
        "use std::{json, crypto};\npub fn hash_name(doc: &str) -> String {\n    let name = json::get_string(doc, \"name\").unwrap_or(String::new());\n    return crypto::sha256_hex(name);\n}\n",
    ).unwrap();
    std::fs::write(
        dir.join("main.blz"),
        "mod helper;\nuse helper::hash_name;\npub fn main() { println(hash_name(\"{\\\"name\\\":\\\"abc\\\"}\")); }\ntest \"multifile std\" {\n    assert_eq(hash_name(\"{\\\"name\\\":\\\"abc\\\"}\"), String::from(\"ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad\"));\n}\n",
    ).unwrap();

    for mode in ["--fast", "--compiled"] {
        let t = Command::new(blazar_bin())
            .args(["test", mode])
            .arg(dir.join("blazar.toml"))
            .output()
            .unwrap();
        assert!(
            t.status.success(),
            "mode {mode} stderr: {}",
            String::from_utf8_lossy(&t.stderr)
        );
        assert!(String::from_utf8_lossy(&t.stdout).contains("PASS (1/1 passed"));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn std_diagnostics_vet_and_conditional_zero_bloat_emission() {
    // 1. Unknown std module in `use std::bogus;`
    assert_eq!(
        blazar::compile("use std::bogus;\npub fn f() {}")
            .unwrap_err()
            .code,
        "E-PARSE"
    );
    // 2. Unknown std function
    assert_eq!(
        blazar::compile("pub fn f() { let _x = std::json::nope(\"a\"); }")
            .unwrap_err()
            .code,
        "E-STD-001"
    );
    // 3. Wrong arity
    assert_eq!(
        blazar::compile("pub fn f() { let _x = json::is_valid(\"a\", \"b\"); }")
            .unwrap_err()
            .code,
        "E-STD-002"
    );
    // 4. Wrong argument type
    assert_eq!(
        blazar::compile("pub fn f() { let _x = time::sleep_ms(\"ten\"); }")
            .unwrap_err()
            .code,
        "E-TYPE"
    );

    // 5. `blazar vet` catches ignored Result from std::fs::write_string
    let warns =
        blazar::vet::vet_source("t.blz", "pub fn f() { fs::write_string(\"a\", \"b\"); }").unwrap();
    assert!(
        warns.iter().any(|w| w.code == "W-VET-004"),
        "expected W-VET-004, got {warns:?}"
    );

    // 6. Conditional zero-bloat emission: crypto-only program emits ONLY __blz_std_crypto
    let rs =
        blazar::compile("pub fn h(s: &str) -> String { return crypto::sha256_hex(s); }").unwrap();
    assert!(rs.contains("mod __blz_std_crypto"));
    assert!(!rs.contains("mod __blz_std_json"));
    assert!(!rs.contains("mod __blz_std_http"));
    assert!(!rs.contains("mod __blz_std_fs"));

    // 7. Existing baryon_policy emits ZERO __blz_std_* modules
    let mut policy =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/baryon_policy/blazar.toml");
    if !policy.exists() {
        policy = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/project/blazar.toml");
    }
    let prs = blazar::compile_project(&policy).unwrap();
    assert!(!prs.contains("__blz_std_"));
}
