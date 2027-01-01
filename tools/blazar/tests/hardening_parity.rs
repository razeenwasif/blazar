//! Regression tests for Blazar Hardening (T1.1 + T1.2):
//! - P0: Compiled `blazar test` catches crashing/aborting tests & rejects spoofed pass markers.
//! - P1: Canonical build cache keys distinguish `static_crt`, `strip_symbols`, and Cranelift,
//!   and concurrent builds publish atomically without leaking temp files.
//! - T1.2: Overflow and shift semantics trap identically across `--fast`, debug, and `--release`,
//!   `wrapping_sub`/`checked_mul` match across modes, and `linear` is gated to `full` profile.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use blazar::toolchain::{
    BuildOptions, TargetSpec, build_binary, build_cache_key, resolve_target, run_tests,
};

fn temp_dir(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "blazar-hardening-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn p0_compiled_test_catches_process_abort_after_passing_test() {
    let dir = temp_dir("p0-crash-after-pass");
    let src = dir.join("crash.blz");
    fs::write(
        &src,
        r#"
fn blow_stack(n: u64) -> u64 {
    return blow_stack(n + 1) + 1;
}

test "passes_first" {
    assert_eq(2 + 2, 4);
}

test "aborts_process" {
    let x: u64 = blow_stack(1);
    assert_eq(x, 0);
}

test "never_reached" {
    assert_eq(1, 1);
}
"#,
    )
    .unwrap();

    let results =
        run_tests(&src, false, None).expect("run_tests returns structured failure results");
    assert_eq!(
        results.len(),
        3,
        "every selected test must be accounted for"
    );
    assert!(results[0].passed, "first test should pass before crash");
    assert!(!results[1].passed, "crashing test must fail");
    let err = results[1].error.as_deref().unwrap_or("");
    assert!(
        err.contains("terminated before completing"),
        "expected crash diagnostic, got: {err:?}"
    );
    assert!(
        !results[2].passed,
        "unreached test must not silently vanish"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn p0_compiled_test_catches_sole_crashing_test_and_spoofed_marker() {
    let dir = temp_dir("p0-sole-crash-and-spoof");
    let crash_only = dir.join("sole_crash.blz");
    fs::write(
        &crash_only,
        r#"
fn blow_stack(n: u64) -> u64 {
    return blow_stack(n + 1) + 1;
}

test "only_test_aborts" {
    let x: u64 = blow_stack(1);
    assert_eq(x, 0);
}
"#,
    )
    .unwrap();

    let results = run_tests(&crash_only, false, None).expect("sole crash returns failure entry");
    assert_eq!(results.len(), 1, "must never return empty Vec on crash");
    assert!(!results[0].passed);

    let spoof = dir.join("spoof.blz");
    fs::write(
        &spoof,
        r#"
test "spoofs_marker_then_fails" {
    println("__BLZ_TEST_PASS\t0\t1");
    assert_eq(1, 2);
}
"#,
    )
    .unwrap();

    let spoof_results = run_tests(&spoof, false, None).expect("spoof test runs");
    assert_eq!(spoof_results.len(), 1);
    assert!(
        !spoof_results[0].passed,
        "nonce must prevent user stdout from spoofing a PASS marker"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn p1_cache_key_distinguishes_static_crt_strip_and_cranelift() {
    let src = "fn main() {}";
    let win_shorthand = resolve_target(Some("windows/amd64")).unwrap().unwrap();
    let win_raw = resolve_target(Some("x86_64-pc-windows-msvc"))
        .unwrap()
        .unwrap();
    assert!(win_shorthand.static_crt);
    assert!(!win_raw.static_crt);

    let k_shorthand = build_cache_key(true, false, Some(&win_shorthand), false, src);
    let k_raw = build_cache_key(true, false, Some(&win_raw), false, src);
    assert_ne!(
        k_shorthand, k_raw,
        "windows/amd64 (static_crt=true) must not alias raw x86_64-pc-windows-msvc (static_crt=false)"
    );

    let stripped = TargetSpec {
        triple: "x86_64-unknown-linux-gnu".into(),
        static_crt: false,
        strip_symbols: true,
        exe_ext: "",
    };
    let unstripped = TargetSpec {
        triple: "x86_64-unknown-linux-gnu".into(),
        static_crt: false,
        strip_symbols: false,
        exe_ext: "",
    };
    assert_ne!(
        build_cache_key(true, false, Some(&stripped), false, src),
        build_cache_key(true, false, Some(&unstripped), false, src),
        "strip_symbols must be part of release cache key"
    );

    assert_ne!(
        build_cache_key(false, true, None, true, src),
        build_cache_key(false, true, None, false, src),
        "active cranelift flag must be part of debug cache key"
    );
}

#[test]
fn p1_concurrent_builds_publish_atomically_without_leaking_temps() {
    let dir = temp_dir("p1-concurrent-build");
    let cache = dir.join("cache");
    let src = dir.join("hello.blz");
    fs::write(&src, "fn main() {\n    println(40 + 2);\n}\n").unwrap();

    let handles: Vec<_> = (0..4)
        .map(|idx| {
            let src = src.clone();
            let cache = cache.clone();
            let out = dir.join(format!("bin_{idx}"));
            std::thread::spawn(move || {
                let rep = build_binary(&BuildOptions {
                    input: src,
                    output: Some(out.clone()),
                    target: None,
                    release: false,
                    fast_codegen: false,
                    cache_dir: Some(cache),
                })
                .expect("concurrent build succeeds");
                let run = Command::new(&rep.output_path).output().expect("run binary");
                assert!(run.status.success());
                assert_eq!(String::from_utf8_lossy(&run.stdout).trim(), "42");
            })
        })
        .collect();

    for h in handles {
        h.join().expect("build thread joined cleanly");
    }

    for entry in fs::read_dir(&cache).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(
            !name.ends_with(".tmp") && !name.ends_with(".rs"),
            "temp file leaked in cache dir: {name}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn t12_arithmetic_overflow_and_shift_trap_identically_in_fast_debug_release() {
    let dir = temp_dir("t12-overflow-parity");
    let cache = dir.join("cache");

    let cases: &[(&str, &str)] = &[
        (
            "u64_add",
            "fn f(x: u64) -> u64 { return x + 1; }\nfn main() { println(f(18446744073709551615)); }\n",
        ),
        (
            "u64_sub",
            "fn f(x: u64) -> u64 { return x - 1; }\nfn main() { println(f(0)); }\n",
        ),
        (
            "u64_mul",
            "fn f(x: u64) -> u64 { return x * 2; }\nfn main() { println(f(18446744073709551615)); }\n",
        ),
        (
            "i64_neg",
            "fn f(x: i64) -> i64 { return -x; }\nfn main() { let m: i64 = -9223372036854775807 - 1; println(f(m)); }\n",
        ),
        (
            "u64_shl",
            "fn f(x: u64, s: u64) -> u64 { return x << s; }\nfn main() { println(f(1, 64)); }\n",
        ),
        (
            "i32_shl_neg",
            "fn f(x: i32, s: i32) -> i32 { return x << s; }\nfn main() { println(f(1, -1)); }\n",
        ),
        (
            "i32_add",
            "fn f(x: i32) -> i32 { return x + 1; }\nfn main() { println(f(2147483647)); }\n",
        ),
        (
            "i64_sub",
            "fn f(x: i64) -> i64 { return x - 1; }\nfn main() { let m: i64 = -9223372036854775807 - 1; println(f(m)); }\n",
        ),
        (
            "i32_mul",
            "fn f(x: i32) -> i32 { return x * 2; }\nfn main() { println(f(2147483647)); }\n",
        ),
        (
            "i64_div_zero",
            "fn f(x: i64, y: i64) -> i64 { return x / y; }\nfn main() { println(f(10, 0)); }\n",
        ),
        (
            "i64_div_overflow",
            "fn f(x: i64, y: i64) -> i64 { return x / y; }\nfn main() { let m: i64 = -9223372036854775807 - 1; println(f(m, -1)); }\n",
        ),
    ];

    for &(name, code) in cases {
        let src = dir.join(format!("{name}.blz"));
        fs::write(&src, code).unwrap();

        let fast_res = blazar::interp::run_main_project(&src, false);
        assert!(
            fast_res.is_err(),
            "case `{name}` must trap in --fast interpreter"
        );

        let dbg_out = dir.join(format!("{name}_dbg"));
        build_binary(&BuildOptions {
            input: src.clone(),
            output: Some(dbg_out.clone()),
            target: None,
            release: false,
            fast_codegen: false,
            cache_dir: Some(cache.clone()),
        })
        .expect("debug build");
        let dbg_run = Command::new(&dbg_out).output().expect("run debug");
        assert!(
            !dbg_run.status.success(),
            "case `{name}` must panic in debug build"
        );

        let rel_out = dir.join(format!("{name}_rel"));
        build_binary(&BuildOptions {
            input: src.clone(),
            output: Some(rel_out.clone()),
            target: None,
            release: true,
            fast_codegen: false,
            cache_dir: Some(cache.clone()),
        })
        .expect("release build");
        let rel_run = Command::new(&rel_out).output().expect("run release");
        assert!(
            !rel_run.status.success(),
            "case `{name}` must panic in --release build (overflow-checks=on parity)"
        );
        let rel_err = String::from_utf8_lossy(&rel_run.stderr);
        assert!(
            rel_err.contains("overflow") || rel_err.contains("divide by zero"),
            "case `{name}` must fail with arithmetic panic in --release, got stderr: {rel_err}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn t12_wrapping_sub_and_checked_mul_parity() {
    let dir = temp_dir("t12-wrapping-checked");
    let cache = dir.join("cache");
    let src = dir.join("arith.blz");
    fs::write(
        &src,
        r#"
fn unwrap_u64(o: Option<u64>, fallback: u64) -> u64 {
    match o {
        Some(v) => { return v; }
        None => { return fallback; }
    }
}
fn unwrap_i32(o: Option<i32>, fallback: i32) -> i32 {
    match o {
        Some(v) => { return v; }
        None => { return fallback; }
    }
}
fn unwrap_i64(o: Option<i64>, fallback: i64) -> i64 {
    match o {
        Some(v) => { return v; }
        None => { return fallback; }
    }
}
fn main() {
    let u_zero: u64 = 0;
    let u_max: u64 = 18446744073709551615;
    println(u_zero.wrapping_sub(1));
    println(unwrap_u64(u_max.checked_mul(2), 999));
    let six: u64 = 6;
    println(unwrap_u64(six.checked_mul(7), 0));
    let i32_min: i32 = -2147483647 - 1;
    println(i32_min.wrapping_sub(1));
    println(unwrap_i32(i32_min.checked_mul(2), -77));
    let i64_min: i64 = -9223372036854775807 - 1;
    println(i64_min.wrapping_sub(1));
    println(unwrap_i64(i64_min.checked_mul(2), -88));
}
"#,
    )
    .unwrap();

    let fast_out = blazar::interp::run_main_project(&src, false)
        .expect("--fast runs")
        .stdout
        .join("\n");

    let rel_out = dir.join("arith_rel");
    build_binary(&BuildOptions {
        input: src.clone(),
        output: Some(rel_out.clone()),
        target: None,
        release: true,
        fast_codegen: false,
        cache_dir: Some(cache),
    })
    .expect("release build");
    let rel_run = Command::new(&rel_out).output().expect("run release");
    assert!(rel_run.status.success());
    let rel_stdout = String::from_utf8_lossy(&rel_run.stdout).trim().to_string();

    assert_eq!(fast_out, rel_stdout);
    assert!(fast_out.contains("18446744073709551615"));
    assert!(fast_out.contains("999"));
    assert!(fast_out.contains("42"));
    assert!(fast_out.contains("2147483647"));
    assert!(fast_out.contains("-77"));
    assert!(fast_out.contains("9223372036854775807"));
    assert!(fast_out.contains("-88"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn t12_linear_rejected_in_core_profile_unless_opted_in() {
    let dir = temp_dir("t12-linear-core");
    fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"core_lin\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.blz"),
        "linear struct Token { id: u64 }\nfn main() {}\n",
    )
    .unwrap();

    let err = blazar::resolve_manifest(&dir.join("blazar.toml"))
        .expect_err("linear must be rejected under profile = core");
    assert!(
        err.code == "E-COMPAT-003" && err.message.contains("linear"),
        "expected E-COMPAT-003 for linear, got: {err:?}"
    );

    fs::write(
        dir.join("main.blz"),
        "fn main() { let linear_count: u64 = 7; println(linear_count); }\n",
    )
    .unwrap();
    blazar::resolve_manifest(&dir.join("blazar.toml"))
        .expect("identifier containing `linear` should work in core");

    // Explicit `[features] linear = true` opt-in passes core profile check.
    fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"core_lin\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n\n[features]\nlinear = true\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.blz"),
        "linear struct Token { id: u64 }\nfn main() {}\n",
    )
    .unwrap();
    // Newline and block-comment separation must not bypass E-COMPAT-003.
    for bypass in [
        "linear\nstruct Token { id: u64 }\nfn main() {}\n",
        "linear /* comment */ struct Token { id: u64 }\nfn main() {}\n",
    ] {
        fs::write(dir.join("blazar.toml"), "[package]\nname = \"core_lin\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n").unwrap();
        fs::write(dir.join("main.blz"), bypass).unwrap();
        let err = blazar::resolve_manifest(&dir.join("blazar.toml"))
            .expect_err("whitespace/comment bypass must still trigger E-COMPAT-003");
        assert_eq!(err.code, "E-COMPAT-003");
    }

    // Opt-in via `[features] linear = true` allows linear source cleanly in check_core_profile_source.
    let mut features = std::collections::BTreeSet::new();
    features.insert("linear".to_string());
    assert!(
        blazar::compat::check_core_profile_source("linear\nstruct Token { id: u64 }\n", &features)
            .is_ok(),
        "explicit linear feature opt-in must succeed"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn p1_concurrent_run_program_never_collides_on_shared_scratch_binary() {
    let dir = temp_dir("p1-concurrent-run");
    let prog_a = dir.join("prog_a.blz");
    let prog_b = dir.join("prog_b.blz");
    fs::write(&prog_a, "fn main() { println(\"PROG_A_ONLY\"); }\n").unwrap();
    fs::write(&prog_b, "fn main() { println(\"PROG_B_ONLY\"); }\n").unwrap();

    let bin = env!("CARGO_BIN_EXE_blazar");
    let cache = dir.join("cache");

    let handles: Vec<_> = (0..6)
        .map(|i| {
            let (src, expected) = if i % 2 == 0 {
                (prog_a.clone(), "\"PROG_A_ONLY\"")
            } else {
                (prog_b.clone(), "\"PROG_B_ONLY\"")
            };
            let cache = cache.clone();
            std::thread::spawn(move || {
                let out = Command::new(bin)
                    .args(["run", "--compiled"])
                    .arg(&src)
                    .env("BLAZAR_CACHE_DIR", &cache)
                    .output()
                    .expect("invoke blazar run --compiled");
                assert!(
                    out.status.success(),
                    "blazar run failed: {}",
                    String::from_utf8_lossy(&out.stderr)
                );
                assert_eq!(
                    String::from_utf8_lossy(&out.stdout).trim(),
                    expected,
                    "concurrent blazar run executed the wrong binary!"
                );
            })
        })
        .collect();

    for h in handles {
        h.join().expect("run thread joined");
    }
    assert!(
        !cache.join("blazar-run-scratch").exists(),
        "shared blazar-run-scratch must not be created"
    );
    let _ = fs::remove_dir_all(&dir);
}
