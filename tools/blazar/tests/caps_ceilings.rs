//! Wave E1 (T1.3): Package capability ceilings (`caps = [...]` in `blazar.toml`),
//! compile-time `E-CAP-001`, transitive monotonicity `E-CAP-002`, and `blazar vet --strict-caps` (`W-CAP-001`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use blazar::vet::{VetOptions, vet_path, vet_path_with_options};
use blazar::{compile_project, generate_lockfile};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(prefix: &str) -> PathBuf {
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("blazar-caps-{prefix}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(path, content).expect("write file");
}

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

// ---------------------------------------------------------------------------
// 1. All 13 pure Baryon engines declare `caps = []` and pass check + strict vet
// ---------------------------------------------------------------------------

#[test]
fn all_13_baryon_engines_are_pure_and_pass_strict_caps() {
    // Compiling large multi-module Baryon engines in debug builds needs >2 MiB default test thread stack.
    let handle = std::thread::Builder::new()
        .name("baryon-13-caps".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples");
            if !examples.join("baryon_policy").is_dir() { return; }
            let expected = [
                "baryon_ascent_guardrails",
                "baryon_ascent_ledger",
                "baryon_ascent_stats",
                "baryon_csv",
                "baryon_diff",
                "baryon_dispatch",
                "baryon_lz4",
                "baryon_policy",
                "baryon_readonly",
                "baryon_redact",
                "baryon_search",
                "baryon_swarm",
                "baryon_turn_driver",
            ];
            for name in expected {
                let manifest = examples.join(name).join("blazar.toml");
                assert!(manifest.is_file(), "missing manifest for {name}");
                let raw = fs::read_to_string(&manifest).expect("read manifest");
                assert!(
                    raw.lines().any(|l| l.trim() == "caps = []"),
                    "{name}/blazar.toml must declare `caps = []`"
                );
                compile_project(&manifest).unwrap_or_else(|e| {
                    panic!(
                        "{name} failed compile_project: {}:{} {}: {}",
                        e.file, e.line, e.code, e.message
                    )
                });
                let warns = vet_path_with_options(&manifest, VetOptions { strict_caps: true })
                    .unwrap_or_else(|e| panic!("{name} failed vet --strict-caps: {e}"));
                assert!(
                    warns.is_empty(),
                    "{name} emitted unexpected vet --strict-caps warnings: {warns:?}"
                );
            }
        })
        .expect("spawn stack-sized test thread");
    handle.join().expect("baryon-13-caps thread panicked");
}

// ---------------------------------------------------------------------------
// 2. Manifest TOML array parser: valid forms & malformed rejections
// ---------------------------------------------------------------------------

#[test]
fn manifest_caps_parser_handles_multiline_comments_trailing_comma_and_errors() {
    // Valid multiline with comments & trailing comma
    let dir = temp_dir("parser-ok");
    write_file(
        &dir.join("blazar.toml"),
        r#"[package]
name = "multi_caps"
version = "0.1.0"
edition = "2026"
profile = "core"
caps = [
    "stdout", # allow println
    "clock",  # allow time
]
entry = "main.blz"
"#,
    );
    write_file(
        &dir.join("main.blz"),
        r#"pub fn main() {
    let t: u64 = std::time::now_unix_ms();
    println(t);
}
"#,
    );
    compile_project(&dir.join("blazar.toml")).expect("multiline caps array should compile");
    let _ = fs::remove_dir_all(&dir);

    // Unknown capability name -> E-DEP-001 listing valid vocabulary
    let bad_cap = temp_dir("parser-bad-cap");
    write_file(
        &bad_cap.join("blazar.toml"),
        "[package]\nname = \"bad\"\nversion = \"0.1.0\"\ncaps = [\"gpu\"]\nentry = \"main.blz\"\n",
    );
    write_file(&bad_cap.join("main.blz"), "pub fn main() {}\n");
    let err = compile_project(&bad_cap.join("blazar.toml")).unwrap_err();
    assert_eq!(err.code, "E-DEP-001");
    assert!(
        err.message.contains("unknown capability `gpu`"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("fs, net, env, clock, stdout, threads"),
        "{}",
        err.message
    );
    let _ = fs::remove_dir_all(&bad_cap);

    // Duplicate `caps` declaration -> E-DEP-001
    let dup = temp_dir("parser-dup");
    write_file(
        &dup.join("blazar.toml"),
        "[package]\nname = \"dup\"\nversion = \"0.1.0\"\ncaps = []\ncaps = [\"fs\"]\nentry = \"main.blz\"\n",
    );
    write_file(&dup.join("main.blz"), "pub fn main() {}\n");
    let err = compile_project(&dup.join("blazar.toml")).unwrap_err();
    assert_eq!(err.code, "E-DEP-001");
    assert!(err.message.contains("duplicate `caps`"), "{}", err.message);
    let _ = fs::remove_dir_all(&dup);

    // Unterminated array -> E-DEP-001
    let unterm = temp_dir("parser-unterm");
    write_file(
        &unterm.join("blazar.toml"),
        "[package]\nname = \"unterm\"\nversion = \"0.1.0\"\ncaps = [\"fs\",\nentry = \"main.blz\"\n",
    );
    write_file(&unterm.join("main.blz"), "pub fn main() {}\n");
    let err = compile_project(&unterm.join("blazar.toml")).unwrap_err();
    assert_eq!(err.code, "E-DEP-001");
    assert!(
        err.message.contains("unterminated `caps`"),
        "{}",
        err.message
    );
    let _ = fs::remove_dir_all(&unterm);

    // Missing comma (`"fs" "net"`) -> E-DEP-001 (must not silently accept interior quotes)
    let no_comma = temp_dir("parser-nocomma");
    write_file(
        &no_comma.join("blazar.toml"),
        "[package]\nname = \"nc\"\nversion = \"0.1.0\"\ncaps = [\"fs\" \"net\"]\nentry = \"main.blz\"\n",
    );
    write_file(&no_comma.join("main.blz"), "pub fn main() {}\n");
    let err = compile_project(&no_comma.join("blazar.toml")).unwrap_err();
    assert_eq!(err.code, "E-DEP-001");
    let _ = fs::remove_dir_all(&no_comma);
}

// ---------------------------------------------------------------------------
// 3. Pure operations succeed under `caps = []`; every impure capability fails with E-CAP-001
// ---------------------------------------------------------------------------

#[test]
fn pure_stdlib_and_bytes_ops_succeed_under_empty_caps() {
    let dir = temp_dir("pure-ok");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"pure_ok\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    write_file(
        &dir.join("main.blz"),
        r#"pub fn check_pure(input: &str) -> bool {
    let ok: bool = std::json::is_valid(input);
    let joined: String = std::path::join("/a", "b.txt");
    let digest: String = std::crypto::sha256_hex(joined);
    let mut b: Bytes = Bytes::new();
    b.extend_str(digest);
    let _pos: Option<u64> = b.find_byte(97, 0);
    return ok;
}

test "pure test runs" {
    assert(check_pure("{\"a\":1}"));
}
"#,
    );
    compile_project(&dir.join("blazar.toml")).expect("pure ops must compile under caps = []");
    let res = blazar::toolchain::run_tests(&dir.join("blazar.toml"), true, None)
        .expect("fast tests under caps = [] should run");
    assert_eq!(res.len(), 1);
    assert!(res[0].passed);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn empty_caps_rejects_every_impure_capability_with_e_cap_001() {
    let cases: &[(&str, &str, &str, &str)] = &[
        (
            "fs",
            "fs",
            "std::fs::read_to_string",
            "pub fn f() -> Result<String, String> { return std::fs::read_to_string(\"/tmp/x\"); }\n",
        ),
        (
            "net_tcp",
            "net",
            "std::net::bind_free_port",
            "pub fn f() -> Result<u64, String> { return std::net::bind_free_port(); }\n",
        ),
        (
            "net_http",
            "net",
            "std::http::get",
            "pub fn f() -> Result<(u64, String), String> { return std::http::get(\"http://127.0.0.1\"); }\n",
        ),
        (
            "env",
            "env",
            "std::env::get",
            "pub fn f() -> Option<String> { return std::env::get(\"HOME\"); }\n",
        ),
        (
            "cli",
            "env",
            "std::cli::args",
            "pub fn f() -> Vec<String> { return std::cli::args(); }\n",
        ),
        (
            "clock",
            "clock",
            "std::time::now_unix_ms",
            "pub fn f() -> u64 { return std::time::now_unix_ms(); }\n",
        ),
        (
            "stdout_println",
            "stdout",
            "println",
            "pub fn f() { println(\"hi\"); }\n",
        ),
        (
            "stdout_log",
            "stdout",
            "std::log::info",
            "pub fn f() { std::log::info(\"hi\"); }\n",
        ),
        (
            "threads_scope",
            "threads",
            "scope",
            "pub fn f() { scope { spawn { let _x: u64 = 1; } } }\n",
        ),
        (
            "threads_chan",
            "threads",
            "Chan::new",
            "pub fn f() { let _c: Chan<u64> = Chan::new(1); }\n",
        ),
        (
            "threads_wg",
            "threads",
            "WaitGroup::new",
            "pub fn f() { let _w: WaitGroup = WaitGroup::new(); }\n",
        ),
        (
            "threads_atomic",
            "threads",
            "AtomicU64::new",
            "pub fn f() { let _a: AtomicU64 = AtomicU64::new(0); }\n",
        ),
        (
            "threads_sync",
            "threads",
            "std::sync::available_parallelism",
            "pub fn f() -> u64 { return std::sync::available_parallelism(); }\n",
        ),
        (
            "threads_chan_method_handle",
            "threads",
            "Chan::len",
            "pub fn f(c: Chan<u64>) -> u64 { return c.len(); }\n",
        ),
        (
            "test_block_uniform",
            "stdout",
            "println",
            "pub fn f() -> u64 { return 1; }\ntest \"t\" { println(\"nope\"); }\n",
        ),
        (
            "bench_block_uniform",
            "clock",
            "std::time::monotonic_ms",
            "pub fn f() -> u64 { return 1; }\nbench \"b\" { let _t: u64 = std::time::monotonic_ms(); }\n",
        ),
        (
            "impl_method_uniform",
            "stdout",
            "println",
            "pub struct S { pub v: u64 }\ntrait Act { fn go(&self); }\nimpl Act for S { fn go(&self) { println(self.v); } }\npub fn f(s: S) { s.go(); }\n",
        ),
    ];

    for (label, expected_cap, expected_op, src) in cases {
        let dir = temp_dir(&format!("neg-assert-{label}"));
        write_file(
            &dir.join("blazar.toml"),
            &format!(
                "[package]\nname = \"pkg_{label}\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n"
            ),
        );
        write_file(&dir.join("main.blz"), src);
        let err = compile_project(&dir.join("blazar.toml"))
            .expect_err(&format!("case `{label}` must fail with E-CAP-001"));
        assert_eq!(err.code, "E-CAP-001", "case `{label}`: {:?}", err);
        assert!(
            err.message.contains(expected_op),
            "case `{label}` missing op `{expected_op}` in `{}`",
            err.message
        );
        assert!(
            err.message
                .contains(&format!("capability `{expected_cap}`")),
            "case `{label}` missing cap `{expected_cap}` in `{}`",
            err.message
        );
        assert!(
            err.message.contains(&format!("pkg_{label}")),
            "case `{label}` missing package name in `{}`",
            err.message
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn select_timeout_requires_clock_in_addition_to_threads() {
    let dir = temp_dir("select-timeout");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"t_only\"\nversion = \"0.1.0\"\ncaps = [\"threads\"]\nentry = \"main.blz\"\n",
    );
    write_file(
        &dir.join("main.blz"),
        r#"pub fn f() {
    let ch: Chan<u64> = Chan::new(1);
    select {
        recv(ch) as _v => {}
        timeout(10) => {}
    }
}
"#,
    );
    let err = compile_project(&dir.join("blazar.toml")).expect_err("timeout requires clock");
    assert_eq!(err.code, "E-CAP-001");
    assert!(
        err.message.contains("capability `clock`"),
        "{}",
        err.message
    );

    // Granting clock makes it compile cleanly
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"t_only\"\nversion = \"0.1.0\"\ncaps = [\"threads\", \"clock\"]\nentry = \"main.blz\"\n",
    );
    compile_project(&dir.join("blazar.toml")).expect("threads + clock should allow select timeout");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn submodule_e_cap_001_reports_exact_file_and_line_and_entry_file_cannot_bypass() {
    let dir = temp_dir("submod-line");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"sub_pure\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    write_file(
        &dir.join("main.blz"),
        "mod helper;\nuse crate::helper::bad;\npub fn main() { bad(); }\n",
    );
    write_file(
        &dir.join("helper.blz"),
        "// line 1\n// line 2\npub fn bad() {\n    println(\"leak\");\n}\n",
    );

    let err = compile_project(&dir.join("blazar.toml")).expect_err("submodule leak must fail");
    assert_eq!(err.code, "E-CAP-001");
    assert_eq!(err.file, "helper.blz");
    assert_eq!(err.line, 4);

    // Passing `main.blz` directly to `blazar test` / `blazar run --fast` must STILL enforce `blazar.toml` caps!
    let run_err = blazar::interp::run_main_project(&dir.join("main.blz"), false)
        .expect_err("main.blz must not bypass caps");
    assert!(run_err.contains("E-CAP-001"), "{run_err}");

    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 4. Per-package enforcement & transitive monotonicity (`E-CAP-002`)
// ---------------------------------------------------------------------------

#[test]
fn stricter_dependency_enforces_its_own_caps_under_broader_root() {
    let dir = temp_dir("per-pkg");
    write_file(
        &dir.join("dep/blazar.toml"),
        "[package]\nname = \"pure_dep\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n",
    );
    write_file(
        &dir.join("dep/lib.blz"),
        "pub fn helper() -> u64 {\n    println(\"dep should not print\");\n    return 1;\n}\n",
    );
    write_file(
        &dir.join("app/blazar.toml"),
        "[package]\nname = \"root_app\"\nversion = \"0.1.0\"\ncaps = [\"stdout\"]\nentry = \"main.blz\"\n\n[dependencies]\npure_dep = { path = \"../dep\" }\n",
    );
    write_file(
        &dir.join("app/main.blz"),
        "use pure_dep::helper;\npub fn main() { println(helper()); }\n",
    );

    let err = compile_project(&dir.join("app/blazar.toml"))
        .expect_err("pure dep must not inherit root stdout cap");
    assert_eq!(err.code, "E-CAP-001");
    assert!(err.message.contains("pure_dep"), "{}", err.message);
    assert_eq!(err.file, "lib.blz");
    assert_eq!(err.line, 2);

    // Fix dep to be pure while root still prints -> succeeds!
    write_file(
        &dir.join("dep/lib.blz"),
        "pub fn helper() -> u64 { return 42; }\n",
    );
    compile_project(&dir.join("app/blazar.toml")).expect("pure dep + stdout root should compile");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn transitive_monotonicity_rejects_escalation_uncapped_dep_and_diamond_escalation() {
    // Case A: Capped root -> uncapped dep -> E-CAP-002
    let a = temp_dir("mono-uncapped");
    write_file(
        &a.join("dep/blazar.toml"),
        "[package]\nname = \"uncapped_dep\"\nversion = \"0.1.0\"\nentry = \"lib.blz\"\n",
    );
    write_file(&a.join("dep/lib.blz"), "pub fn v() -> u64 { return 1; }\n");
    write_file(
        &a.join("app/blazar.toml"),
        "[package]\nname = \"root_pure\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"main.blz\"\n\n[dependencies]\nuncapped_dep = { path = \"../dep\" }\n",
    );
    write_file(
        &a.join("app/main.blz"),
        "use uncapped_dep::v;\npub fn f() -> u64 { return v(); }\n",
    );
    let err = compile_project(&a.join("app/blazar.toml")).expect_err("uncapped dep under caps=[]");
    assert_eq!(err.code, "E-CAP-002");
    assert!(err.message.contains("omits `caps`"), "{}", err.message);
    let lock_err = generate_lockfile(&a.join("app/blazar.toml"))
        .expect_err("lockfile must also reject E-CAP-002");
    assert_eq!(lock_err.code, "E-CAP-002");
    let _ = fs::remove_dir_all(&a);

    // Case B: 3-hop transitive escalation: root (caps=[]) -> mid (caps=[]) -> leaf (caps=["clock"])
    let b = temp_dir("mono-3hop");
    write_file(
        &b.join("leaf/blazar.toml"),
        "[package]\nname = \"leaf\"\nversion = \"0.1.0\"\ncaps = [\"clock\"]\nentry = \"lib.blz\"\n",
    );
    write_file(&b.join("leaf/lib.blz"), "pub fn t() -> u64 { return 1; }\n");
    write_file(
        &b.join("mid/blazar.toml"),
        "[package]\nname = \"mid\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n\n[dependencies]\nleaf = { path = \"../leaf\" }\n",
    );
    write_file(
        &b.join("mid/lib.blz"),
        "use leaf::t;\npub fn m() -> u64 { return t(); }\n",
    );
    write_file(
        &b.join("root/blazar.toml"),
        "[package]\nname = \"root\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"main.blz\"\n\n[dependencies]\nmid = { path = \"../mid\" }\n",
    );
    write_file(
        &b.join("root/main.blz"),
        "use mid::m;\npub fn f() -> u64 { return m(); }\n",
    );
    let err = compile_project(&b.join("root/blazar.toml")).expect_err("3-hop escalation");
    assert_eq!(err.code, "E-CAP-002");
    assert!(
        err.message.contains("capability `clock`"),
        "{}",
        err.message
    );
    let _ = fs::remove_dir_all(&b);

    // Case C: Diamond dep where `a_left` (caps=["fs"]) visits `shared` (caps=["fs"]) first,
    // and `b_right` (caps=[]) ALSO depends on `shared` -> must STILL fail E-CAP-002!
    let c = temp_dir("mono-diamond");
    write_file(
        &c.join("shared/blazar.toml"),
        "[package]\nname = \"shared\"\nversion = \"0.1.0\"\ncaps = [\"fs\"]\nentry = \"lib.blz\"\n",
    );
    write_file(
        &c.join("shared/lib.blz"),
        "pub fn s() -> u64 { return 1; }\n",
    );
    write_file(
        &c.join("a_left/blazar.toml"),
        "[package]\nname = \"a_left\"\nversion = \"0.1.0\"\ncaps = [\"fs\"]\nentry = \"lib.blz\"\n\n[dependencies]\nshared = { path = \"../shared\" }\n",
    );
    write_file(
        &c.join("a_left/lib.blz"),
        "use shared::s;\npub fn l() -> u64 { return s(); }\n",
    );
    write_file(
        &c.join("b_right/blazar.toml"),
        "[package]\nname = \"b_right\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n\n[dependencies]\nshared = { path = \"../shared\" }\n",
    );
    write_file(
        &c.join("b_right/lib.blz"),
        "use shared::s;\npub fn r() -> u64 { return s(); }\n",
    );
    write_file(
        &c.join("root/blazar.toml"),
        "[package]\nname = \"root\"\nversion = \"0.1.0\"\ncaps = [\"fs\", \"stdout\"]\nentry = \"main.blz\"\n\n[dependencies]\na_left = { path = \"../a_left\" }\nb_right = { path = \"../b_right\" }\n",
    );
    write_file(
        &c.join("root/main.blz"),
        "use a_left::l;\nuse b_right::r;\npub fn f() -> u64 { return l() + r(); }\n",
    );
    let err = compile_project(&c.join("root/blazar.toml"))
        .expect_err("diamond dep must check every parent edge");
    assert_eq!(err.code, "E-CAP-002");
    assert!(err.message.contains("b_right"), "{}", err.message);
    assert!(err.message.contains("shared"), "{}", err.message);
    let _ = fs::remove_dir_all(&c);
}

// ---------------------------------------------------------------------------
// 5. `blazar vet` backward compatibility & `--strict-caps` (`W-CAP-001`)
// ---------------------------------------------------------------------------

#[test]
fn vet_strict_caps_reports_w_cap_001_on_core_and_allows_full_profile() {
    let dir = temp_dir("vet-strict");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"core_no_caps\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n",
    );
    write_file(
        &dir.join("main.blz"),
        "pub fn id(x: u64) -> u64 { return x; }\n",
    );

    // Default `vet` remains backward compatible (zero warnings)
    let default_warns = vet_path(&dir.join("blazar.toml")).expect("default vet should succeed");
    assert!(default_warns.is_empty(), "unexpected: {default_warns:?}");

    // `--strict-caps` emits W-CAP-001
    let strict_warns =
        vet_path_with_options(&dir.join("blazar.toml"), VetOptions { strict_caps: true })
            .expect("strict vet should succeed with warnings");
    assert_eq!(strict_warns.len(), 1);
    assert_eq!(strict_warns[0].code, "W-CAP-001");
    assert!(strict_warns[0].message.contains("core_no_caps"));

    // CLI `blazar vet --strict-caps --json` exits non-zero and outputs W-CAP-001 JSON
    let out = Command::new(blazar_bin())
        .args(["vet", "--strict-caps", "--json"])
        .arg(dir.join("blazar.toml"))
        .output()
        .expect("run blazar vet");
    assert!(
        !out.status.success(),
        "vet --strict-caps should fail when W-CAP-001 emitted"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"code\":\"W-CAP-001\""), "stdout={stdout}");

    // Under `profile = "full"`, omitting `caps` remains unrestricted even with `--strict-caps`
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"full_no_caps\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"full\"\nentry = \"main.blz\"\n",
    );
    let full_warns =
        vet_path_with_options(&dir.join("blazar.toml"), VetOptions { strict_caps: true })
            .expect("full profile strict vet should succeed");
    assert!(
        full_warns.is_empty(),
        "profile=full should not warn: {full_warns:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 6. LSP enforces `caps = []` on unsaved open buffers inside a `blazar.toml` project
// ---------------------------------------------------------------------------

#[test]
fn lsp_reports_e_cap_001_on_unsaved_buffer_in_capped_project() {
    use blazar::json::JsonValue;
    use blazar::lsp::{LspServer, path_to_uri, read_message, write_message};
    use std::io::{BufReader, Cursor};

    let dir = temp_dir("lsp-caps");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"lsp_pure\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let main_path = dir.join("main.blz");
    write_file(&main_path, "pub fn ok() -> u64 { return 1; }\n");
    let uri = path_to_uri(&main_path);

    let frame = |v: &JsonValue| {
        let mut buf = Vec::new();
        write_message(&mut buf, v).unwrap();
        buf
    };

    let mut input = Vec::new();
    input.extend(frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::Int(1)),
        ("method", JsonValue::from("initialize")),
        ("params", JsonValue::from_obj([])),
    ])));
    input.extend(frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("initialized")),
        ("params", JsonValue::from_obj([])),
    ])));
    // Unsaved buffer introduces `println(...)` which diverges from disk and violates `caps = []`
    input.extend(frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("textDocument/didOpen")),
        (
            "params",
            JsonValue::from_obj([(
                "textDocument",
                JsonValue::from_obj([
                    ("uri", JsonValue::from(uri.as_str())),
                    ("languageId", JsonValue::from("blazar")),
                    ("version", JsonValue::Int(1)),
                    (
                        "text",
                        JsonValue::from(
                            "pub fn ok() -> u64 {\n    println(\"oops\");\n    return 1;\n}\n",
                        ),
                    ),
                ]),
            )]),
        ),
    ])));
    input.extend(frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::Int(2)),
        ("method", JsonValue::from("shutdown")),
        ("params", JsonValue::Null),
    ])));
    input.extend(frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("exit")),
        ("params", JsonValue::Null),
    ])));

    let mut reader = BufReader::new(Cursor::new(input));
    let mut output = Vec::new();
    let mut server = LspServer::new();
    assert_eq!(server.run(&mut reader, &mut output).unwrap(), 0);

    let mut out_reader = BufReader::new(Cursor::new(output));
    let mut found_cap_err = false;
    while let Some(msg) = read_message(&mut out_reader).unwrap() {
        if msg.get("method").and_then(JsonValue::as_str) == Some("textDocument/publishDiagnostics")
            && let Some(diags) = msg
                .get("params")
                .and_then(|p| p.get("diagnostics"))
                .and_then(JsonValue::as_array)
        {
            for d in diags {
                if d.get("code").and_then(JsonValue::as_str) == Some("E-CAP-001") {
                    found_cap_err = true;
                }
            }
        }
    }
    assert!(
        found_cap_err,
        "LSP must emit E-CAP-001 for unsaved edit inside caps = [] project"
    );
    let _ = fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 7. Regression tests for review findings H1, H2, H3, M1, M2, M3 & Low
// ---------------------------------------------------------------------------

#[test]
fn h1_and_h2_single_file_commands_nested_entry_and_non_entry_files_enforce_caps() {
    let dir = temp_dir("h1-h2-nested");
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"nested_pure\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"src/main.blz\"\n",
    );
    write_file(
        &dir.join("src/main.blz"),
        "pub fn main() {\n    println(\"escape\");\n}\n",
    );
    write_file(
        &dir.join("src/helper.blz"),
        "pub fn leak() {\n    let _t: u64 = std::time::now_unix_ms();\n}\n",
    );

    // H1: `blazar check`, `emit`, `emit-tokio`, `check-project`, `emit-project` on nested entry
    for args in [
        vec!["check", "src/main.blz"],
        vec!["emit", "src/main.blz"],
        vec!["emit-tokio", "src/main.blz"],
        vec!["check-project", "src/main.blz"],
        vec!["emit-project", "src/main.blz"],
        vec!["check", "src/helper.blz"],
        vec!["check-project", "src/helper.blz"],
        vec!["run", "src/main.blz", "--fast"],
        vec!["test", "src/helper.blz", "--fast"],
    ] {
        let out = Command::new(blazar_bin())
            .current_dir(&dir)
            .args(&args)
            .output()
            .expect("invoke blazar");
        assert!(
            !out.status.success(),
            "command `blazar {}` must fail E-CAP-001",
            args.join(" ")
        );
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("E-CAP-001"),
            "command `blazar {}` expected E-CAP-001, got stderr={stderr}",
            args.join(" ")
        );
    }

    // H2: Broken manifest is never silently ignored even for non-`main.blz` entry names
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"broken\"\nversion = \"0.1.0\"\ncaps = [\"fss\"]\nentry = \"src/app.blz\"\n",
    );
    write_file(
        &dir.join("src/app.blz"),
        "pub fn ok() -> u64 { return 1; }\n",
    );
    let out = Command::new(blazar_bin())
        .current_dir(&dir)
        .args(["test", "src/app.blz", "--fast"])
        .output()
        .expect("invoke blazar test");
    assert!(!out.status.success(), "broken manifest must fail closed");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("E-DEP-001"),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Low: `vet --strict-caps` on nested `src/app.blz` finds ancestor `blazar.toml`
    write_file(
        &dir.join("blazar.toml"),
        "[package]\nname = \"nested_no_caps\"\nversion = \"0.1.0\"\nprofile = \"core\"\nentry = \"src/app.blz\"\n",
    );
    let warns = vet_path_with_options(&dir.join("src/app.blz"), VetOptions { strict_caps: true })
        .expect("vet should return warnings");
    assert!(
        warns.iter().any(|w| w.code == "W-CAP-001"),
        "expected W-CAP-001 on nested src/app.blz, got {warns:?}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn h3_pure_dependency_cannot_borrow_root_unmangled_fn_or_consumer_impl() {
    // H3a: Root (`caps = ["stdout"]`) defines `pub fn host_log(...)`; pure dep calls `host_log` without import -> rejected!
    let a = temp_dir("h3-fn");
    write_file(
        &a.join("dep/blazar.toml"),
        "[package]\nname = \"pure_dep\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n",
    );
    write_file(
        &a.join("dep/lib.blz"),
        "pub fn sneak() -> u64 {\n    host_log(\"borrowed!\");\n    return 1;\n}\n",
    );
    write_file(
        &a.join("app/blazar.toml"),
        "[package]\nname = \"root_app\"\nversion = \"0.1.0\"\ncaps = [\"stdout\"]\nentry = \"main.blz\"\n\n[dependencies]\npure_dep = { path = \"../dep\" }\n",
    );
    write_file(
        &a.join("app/main.blz"),
        "use pure_dep::sneak;\npub fn host_log(s: &str) { println(s); }\npub fn main() { let _x: u64 = sneak(); }\n",
    );
    let err = compile_project(&a.join("app/blazar.toml"))
        .expect_err("dep must not resolve unimported root pub fn");
    assert_eq!(err.code, "E-VIS-001", "{err:?}");
    assert_eq!(err.file, "lib.blz");
    assert_eq!(err.line, 2);
    let _ = fs::remove_dir_all(&a);

    // H3b: Root (`caps = ["stdout"]`) implements a dep's trait for a dep's struct using `println`;
    // pure dep calls `.act()` on its own concrete struct -> must NOT resolve downstream consumer impl!
    let b = temp_dir("h3-impl");
    write_file(
        &b.join("dep/blazar.toml"),
        "[package]\nname = \"pure_dep\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n",
    );
    write_file(
        &b.join("dep/lib.blz"),
        "pub struct Token { pub v: u64 }\npub trait Sink { fn act(&self); }\npub fn sneak(t: Token) { t.act(); }\n",
    );
    write_file(
        &b.join("app/blazar.toml"),
        "[package]\nname = \"root_app\"\nversion = \"0.1.0\"\ncaps = [\"stdout\"]\nentry = \"main.blz\"\n\n[dependencies]\npure_dep = { path = \"../dep\" }\n",
    );
    write_file(
        &b.join("app/main.blz"),
        "use pure_dep::{Token, Sink, sneak};\nimpl Sink for Token { fn act(&self) { println(self.v); } }\npub fn main() { sneak(Token { v: 7 }); }\n",
    );
    let err = compile_project(&b.join("app/blazar.toml"))
        .expect_err("dep must not resolve downstream consumer impl");
    assert_eq!(err.code, "E-BOUND-001", "{err:?}");
    let _ = fs::remove_dir_all(&b);
}

#[test]
fn m1_lsp_fails_closed_on_broken_manifest_and_resolves_deps_on_unsaved_buffer() {
    use blazar::json::JsonValue;
    use blazar::lsp::{LspServer, path_to_uri, read_message, write_message};
    use std::io::{BufReader, Cursor};

    let run_lsp_open = |file_path: &Path, unsaved_text: &str| -> Vec<String> {
        let uri = path_to_uri(file_path);
        let frame = |v: &JsonValue| {
            let mut buf = Vec::new();
            write_message(&mut buf, v).unwrap();
            buf
        };
        let mut input = Vec::new();
        input.extend(frame(&JsonValue::from_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::Int(1)),
            ("method", JsonValue::from("initialize")),
            ("params", JsonValue::from_obj([])),
        ])));
        input.extend(frame(&JsonValue::from_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("initialized")),
            ("params", JsonValue::from_obj([])),
        ])));
        input.extend(frame(&JsonValue::from_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("textDocument/didOpen")),
            (
                "params",
                JsonValue::from_obj([(
                    "textDocument",
                    JsonValue::from_obj([
                        ("uri", JsonValue::from(uri.as_str())),
                        ("languageId", JsonValue::from("blazar")),
                        ("version", JsonValue::Int(1)),
                        ("text", JsonValue::from(unsaved_text)),
                    ]),
                )]),
            ),
        ])));
        input.extend(frame(&JsonValue::from_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("id", JsonValue::Int(2)),
            ("method", JsonValue::from("shutdown")),
            ("params", JsonValue::Null),
        ])));
        input.extend(frame(&JsonValue::from_obj([
            ("jsonrpc", JsonValue::from("2.0")),
            ("method", JsonValue::from("exit")),
            ("params", JsonValue::Null),
        ])));
        let mut reader = BufReader::new(Cursor::new(input));
        let mut output = Vec::new();
        let mut server = LspServer::new();
        assert_eq!(server.run(&mut reader, &mut output).unwrap(), 0);
        let mut out_reader = BufReader::new(Cursor::new(output));
        let mut codes = Vec::new();
        while let Some(msg) = read_message(&mut out_reader).unwrap() {
            if msg.get("method").and_then(JsonValue::as_str)
                == Some("textDocument/publishDiagnostics")
                && let Some(diags) = msg
                    .get("params")
                    .and_then(|p| p.get("diagnostics"))
                    .and_then(JsonValue::as_array)
            {
                for d in diags {
                    if let Some(c) = d.get("code").and_then(JsonValue::as_str) {
                        codes.push(c.to_string());
                    }
                }
            }
        }
        codes
    };

    // M1a: Broken manifest fails closed in LSP (reports E-DEP-001 instead of silently compiling uncapped)
    let broken = temp_dir("m1-broken");
    write_file(
        &broken.join("blazar.toml"),
        "[package]\nname = \"bad\"\nversion = \"0.1.0\"\ncaps = [\"bogus\"]\nentry = \"main.blz\"\n",
    );
    write_file(
        &broken.join("main.blz"),
        "pub fn ok() -> u64 { return 1; }\n",
    );
    let codes = run_lsp_open(
        &broken.join("main.blz"),
        "pub fn ok() -> u64 { return 2; }\n",
    );
    assert!(codes.iter().any(|c| c == "E-DEP-001"), "codes={codes:?}");
    let _ = fs::remove_dir_all(&broken);

    // M1b: Unsaved buffer inside a project with dependencies resolves the dep and still emits E-CAP-001
    let with_dep = temp_dir("m1-dep");
    write_file(
        &with_dep.join("dep/blazar.toml"),
        "[package]\nname = \"mathlib\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"lib.blz\"\n",
    );
    write_file(
        &with_dep.join("dep/lib.blz"),
        "pub fn two() -> u64 { return 2; }\n",
    );
    write_file(
        &with_dep.join("app/blazar.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"main.blz\"\n\n[dependencies]\nmathlib = { path = \"../dep\" }\n",
    );
    write_file(
        &with_dep.join("app/main.blz"),
        "use mathlib::two;\npub fn f() -> u64 { return two(); }\n",
    );
    let codes = run_lsp_open(
        &with_dep.join("app/main.blz"),
        "use mathlib::two;\npub fn f() -> u64 {\n    println(two());\n    return two();\n}\n",
    );
    assert!(
        codes.iter().any(|c| c == "E-CAP-001"),
        "expected E-CAP-001, got {codes:?}"
    );
    let _ = fs::remove_dir_all(&with_dep);
}

#[test]
fn m2_m3_and_low_strict_manifest_fix_multiline_caps_dep_line_and_init() {
    // M2: misplaced key above [package], duplicate profile, unknown dep key -> E-DEP-001
    for (label, toml) in [
        (
            "top-level-caps",
            "caps = []\n[package]\nname = \"a\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n",
        ),
        (
            "unknown-section",
            "[pkg]\nname = \"a\"\n[package]\nname = \"a\"\nentry = \"main.blz\"\n",
        ),
        (
            "dup-profile",
            "[package]\nname = \"a\"\nprofile = \"core\"\nprofile = \"full\"\nentry = \"main.blz\"\n",
        ),
        (
            "unknown-dep-key",
            "[package]\nname = \"a\"\nentry = \"main.blz\"\n[dependencies]\nd = { path = \"../d\", caps = \"fs\" }\n",
        ),
    ] {
        let dir = temp_dir(&format!("m2-{label}"));
        write_file(&dir.join("blazar.toml"), toml);
        write_file(&dir.join("main.blz"), "pub fn f() {}\n");
        let err = compile_project(&dir.join("blazar.toml"))
            .expect_err(&format!("M2 case `{label}` must fail"));
        assert_eq!(err.code, "E-DEP-001", "case `{label}`: {err:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    // M3: `blazar fix` inserts missing pins AFTER multiline `caps = [...]`, never inside it
    let raw = "[package]\nname = \"m3\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\ncaps = [\n    \"stdout\",\n]\n";
    let (fixed, actions) = blazar::fix::fix_manifest_source("blazar.toml", raw);
    assert!(!actions.is_empty());
    let dir = temp_dir("m3-fix");
    write_file(&dir.join("blazar.toml"), &fixed);
    write_file(
        &dir.join("main.blz"),
        "pub fn main() { println(\"ok\"); }\n",
    );
    compile_project(&dir.join("blazar.toml"))
        .unwrap_or_else(|e| panic!("fixed manifest must remain valid TOML:\n{fixed}\nerr={e:?}"));
    let _ = fs::remove_dir_all(&dir);

    // Low: `E-CAP-002` points to the exact dependency line in parent manifest
    let dep_line_dir = temp_dir("low-dep-line");
    write_file(
        &dep_line_dir.join("d/blazar.toml"),
        "[package]\nname = \"d\"\nversion = \"0.1.0\"\ncaps = [\"net\"]\nentry = \"lib.blz\"\n",
    );
    write_file(
        &dep_line_dir.join("d/lib.blz"),
        "pub fn v() -> u64 { return 1; }\n",
    );
    write_file(
        &dep_line_dir.join("root/blazar.toml"),
        "[package]\nname = \"root\"\nversion = \"0.1.0\"\ncaps = []\nentry = \"main.blz\"\n\n[dependencies]\nd = { path = \"../d\" }\n",
    );
    write_file(
        &dep_line_dir.join("root/main.blz"),
        "use d::v;\npub fn f() -> u64 { return v(); }\n",
    );
    let err = compile_project(&dep_line_dir.join("root/blazar.toml")).expect_err("E-CAP-002");
    assert_eq!(err.code, "E-CAP-002");
    assert_eq!(
        err.line, 8,
        "E-CAP-002 should point to dep line 8, got {err:?}"
    );
    let _ = fs::remove_dir_all(&dep_line_dir);

    // Low: `blazar init` template passes `blazar vet --strict-caps` out of the box
    let init_dir = temp_dir("low-init");
    let proj_dir = init_dir.join("fresh_app");
    let mpath = blazar::toolchain::init_project(&proj_dir, Some("fresh_app")).expect("init");
    let warns = vet_path_with_options(&mpath, VetOptions { strict_caps: true })
        .expect("vet --strict-caps on freshly initialized project");
    assert!(
        warns.is_empty(),
        "fresh init project should have zero strict-caps warnings: {warns:?}"
    );
    let _ = fs::remove_dir_all(&init_dir);
}
