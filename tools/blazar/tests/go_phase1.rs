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
    let dir = std::env::temp_dir().join(format!("blazar_go_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn concurrency_example_passes_differentially_in_interp_and_compiled_rust() {
    let example = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/go_concurrency.blz");

    let interp_results = blazar::toolchain::run_tests(&example, true, None).expect("interp tests");
    assert_eq!(interp_results.len(), 3);
    for r in &interp_results {
        assert!(r.passed, "interp test `{}` failed: {:?}", r.name, r.error);
    }

    let compiled_results =
        blazar::toolchain::run_tests(&example, false, None).expect("compiled tests");
    assert_eq!(compiled_results.len(), 3);
    for r in &compiled_results {
        assert!(r.passed, "compiled test `{}` failed: {:?}", r.name, r.error);
    }

    let out_fast = Command::new(blazar_bin())
        .args(["run", "--fast"])
        .arg(&example)
        .output()
        .unwrap();
    assert!(
        out_fast.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_fast.stderr)
    );

    let out_compiled = Command::new(blazar_bin())
        .args(["run", "--compiled"])
        .arg(&example)
        .output()
        .unwrap();
    assert!(
        out_compiled.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_compiled.stderr)
    );

    assert_eq!(String::from_utf8_lossy(&out_fast.stdout).trim(), "100");
    assert_eq!(
        String::from_utf8_lossy(&out_fast.stdout),
        String::from_utf8_lossy(&out_compiled.stdout)
    );
}

#[test]
fn concurrency_static_safety_diagnostics_enforced() {
    let cases: &[(&str, &str)] = &[
        ("pub fn bad() { spawn { let _x: u64 = 1; } }", "E-CONC-001"),
        (
            "pub fn bad() { select { default => {} default => {} } }",
            "E-CONC-002",
        ),
        (
            "pub fn bad() { let ch: Chan<u64> = Chan::new(1); select { recv(ch) => {} timeout(10) => {} default => {} } }",
            "E-CONC-003",
        ),
        ("pub fn bad() { select {} }", "E-CONC-004"),
        (
            "pub fn bad() { let x: u64 = 1; select { recv(x) => {} } }",
            "E-CONC-005",
        ),
        (
            "pub fn bad() { let ch: Chan<u64> = Chan::new(1); select { recv(ch) => {} timeout(true) => {} } }",
            "E-CONC-006",
        ),
        (
            "pub fn bad() -> u64 { scope { spawn { return 1; } } return 0; }",
            "E-CONC-007",
        ),
        (
            "pub fn bad() -> u64 { defer { return 1; } return 0; }",
            "E-CONC-009",
        ),
        (
            "pub fn bad() { let mut x: u64 = 0; scope { spawn { x = 1; } } }",
            "E-CONC-010",
        ),
        (
            "pub fn bad() { let _ch: Chan<&str> = Chan::new(2); }",
            "E-TYPE",
        ),
    ];
    for (src, expected_code) in cases {
        let err =
            blazar::compile(src).expect_err(&format!("expected `{expected_code}` for: {src}"));
        assert_eq!(
            err.code, *expected_code,
            "wrong diagnostic for `{src}`: {err}"
        );
    }
}

#[test]
fn defer_runs_lifo_on_early_return_differentially() {
    let src = r#"
pub fn early_return_defer() -> u64 {
    let ch: Chan<u64> = Chan::new(4);
    let _ = helper(ch.clone(), true);
    ch.close();
    let a = ch.recv().unwrap_or(0);
    let b = ch.recv().unwrap_or(0);
    let c = ch.recv().unwrap_or(0);
    return a * 100 + b * 10 + c;
}
fn helper(ch: Chan<u64>, early: bool) -> u64 {
    defer { ch.send(3); }
    defer { ch.send(2); }
    ch.send(1);
    if early { return 99; }
    return 0;
}
pub fn main() { println(early_return_defer()); }
"#;
    let out = blazar::interp::eval_fn(src, "early_return_defer", vec![]).expect("eval");
    assert_eq!(out.return_val, blazar::interp::Value::U64(123));

    let dir = temp_dir("defer_early");
    let file = dir.join("main.blz");
    std::fs::write(&file, src).unwrap();
    let compiled = Command::new(blazar_bin())
        .args(["run", "--compiled"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&compiled.stdout).trim(), "123");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unified_cli_init_test_vet_build_cache_and_run_end_to_end() {
    let dir = temp_dir("cli_e2e");
    let cache = temp_dir("cli_cache");

    let init = Command::new(blazar_bin())
        .args(["init", "--name", "demo_pkg"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        init.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init.stderr)
    );
    assert!(dir.join("blazar.toml").is_file());
    assert!(dir.join("main.blz").is_file());
    assert!(dir.join("blazar.lock").is_file());

    for mode in ["--fast", "--compiled"] {
        let t = Command::new(blazar_bin())
            .args(["test", mode])
            .arg(&dir)
            .env("BLAZAR_CACHE_DIR", &cache)
            .output()
            .unwrap();
        assert!(
            t.status.success(),
            "test {mode} failed: {}",
            String::from_utf8_lossy(&t.stderr)
        );
        let stdout = String::from_utf8_lossy(&t.stdout);
        assert!(
            stdout.contains("PASS (1/1 passed"),
            "unexpected output: {stdout}"
        );
    }

    let vet = Command::new(blazar_bin())
        .arg("vet")
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        vet.status.success(),
        "vet failed: {}",
        String::from_utf8_lossy(&vet.stderr)
    );

    let out_bin = dir.join("demo_bin");
    let b1 = Command::new(blazar_bin())
        .arg("build")
        .arg(&dir)
        .arg("-o")
        .arg(&out_bin)
        .env("BLAZAR_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        b1.status.success(),
        "cold build failed: {}",
        String::from_utf8_lossy(&b1.stderr)
    );
    assert!(
        String::from_utf8_lossy(&b1.stdout).contains("(compiled,"),
        "{}",
        String::from_utf8_lossy(&b1.stdout)
    );

    let b2 = Command::new(blazar_bin())
        .arg("build")
        .arg(&dir)
        .arg("-o")
        .arg(&out_bin)
        .env("BLAZAR_CACHE_DIR", &cache)
        .output()
        .unwrap();
    assert!(
        b2.status.success(),
        "cached build failed: {}",
        String::from_utf8_lossy(&b2.stderr)
    );
    assert!(
        String::from_utf8_lossy(&b2.stdout).contains("(cached,"),
        "{}",
        String::from_utf8_lossy(&b2.stdout)
    );

    let exec = Command::new(&out_bin).output().unwrap();
    assert!(exec.status.success());
    assert!(String::from_utf8_lossy(&exec.stdout).contains("hello, blazar"));

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cache);
}

#[test]
fn cross_compile_target_resolution_and_vet_warnings() {
    use blazar::toolchain::resolve_target;
    let linux = resolve_target(Some("linux/amd64")).unwrap().unwrap();
    assert_eq!(linux.triple, "x86_64-unknown-linux-musl");
    assert!(linux.static_crt);
    assert_eq!(
        resolve_target(Some("windows/amd64"))
            .unwrap()
            .unwrap()
            .exe_ext,
        ".exe"
    );
    assert_eq!(
        resolve_target(Some("darwin/arm64"))
            .unwrap()
            .unwrap()
            .triple,
        "aarch64-apple-darwin"
    );
    assert_eq!(
        resolve_target(Some("wasm/wasi")).unwrap().unwrap().triple,
        "wasm32-wasip1"
    );
    assert!(resolve_target(Some("invalid_target")).is_err());

    let noisy = r#"
fn fallible() -> Result<u64, u64> { return Ok(1); }
pub fn messy(unused_param: u64, used: u64) -> u64 {
    let unused_local: u64 = 99;
    fallible();
    let ch: Chan<u64> = Chan::new(1);
    select { recv(ch) as _v => {} }
    return used;
    let _dead: u64 = 0;
}
"#;
    let warns = blazar::vet::vet_source("noisy.blz", noisy).expect("vet");
    let codes: Vec<&str> = warns.iter().map(|w| w.code).collect();
    for code in [
        "W-VET-001",
        "W-VET-002",
        "W-VET-003",
        "W-VET-004",
        "W-VET-005",
    ] {
        assert!(codes.contains(&code), "missing {code} in {codes:?}");
    }
}

#[test]
fn zero_overhead_on_existing_baryon_policy_emission() {
    let mut policy =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/baryon_policy/blazar.toml");
    if !policy.exists() {
        policy = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/project/blazar.toml");
    }
    let rs = blazar::compile_project(&policy).expect("compile policy/project");
    assert!(!rs.contains("__BlzChan"));
    assert!(!rs.contains("__BlzDefer"));
}
