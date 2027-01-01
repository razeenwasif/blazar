use std::path::{Path, PathBuf};
use std::process::Command;

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

fn tmp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "blazar-e5a-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_blazar(args: &[&str], cwd: &Path, envs: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(blazar_bin());
    cmd.args(args).current_dir(cwd);
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn blazar")
}

#[test]
fn asm_fn_emits_forbid_unsafe_and_dual_body_dispatch() {
    let src = r#"
@budget(max_heap_allocs = 0)
pub asm fn fast_find(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::find_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { return i; }
        i = i + 1;
    }
    return n;
}

pub asm fn fast_count(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::count_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    let mut c: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { c = c + 1; }
        i = i + 1;
    }
    return c;
}

pub asm fn fast_json_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}

fn mk(s: &str) -> Bytes {
    let mut b = Bytes::new();
    b.extend_str(s);
    return b;
}
fn main() {
    let _ = fast_find(mk("abc"), 98);
    let _ = fast_count(mk("banana"), 97);
    let _ = fast_json_esc(mk("hi\"x"));
}
"#;
    let rust = blazar::compile(src).expect("compile asm fn");
    assert!(rust.contains("#![forbid(unsafe_code)]"));
    assert!(!rust.contains("unsafe {"));
    assert!(!rust.contains("unsafe fn"));
    assert!(rust.contains("::blazar_simd::singularity::kernel_supported(\"bytes.sasm::find_byte\")"));
    assert!(rust.contains("::blazar_simd::singularity::find_byte_u64("));
    assert!(rust.contains("::blazar_simd::singularity::count_byte_u64("));
    assert!(rust.contains("::blazar_simd::singularity::find_json_escape_u64("));
}

#[test]
fn asm_fn_sentinel_proves_native_vs_kill_switch_vs_fast_dispatch() {
    let dir = tmp_dir("sentinel");
    let src = r#"
asm fn probe(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
{
    let _ = buf.len();
    return 777777;
}
fn mk(s: &str) -> Bytes {
    let mut b = Bytes::new();
    b.extend_str(s);
    return b;
}
fn main() { println(probe(mk("hi\"there"))); }
"#;
    std::fs::write(dir.join("sentinel.blz"), src).unwrap();
    let bin = dir.join("sentinel_bin");
    let b = run_blazar(&["build", "sentinel.blz", "-o", bin.to_str().unwrap()], &dir, &[]);
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));

    let s1 = Command::new(&bin).env("BARYON_BLAZAR_ASM", "1").output().unwrap();
    let s0 = Command::new(&bin).env("BARYON_BLAZAR_ASM", "0").output().unwrap();
    let sf = run_blazar(&["run", "--fast", "sentinel.blz"], &dir, &[]);
    assert_eq!(String::from_utf8_lossy(&s1.stdout).trim(), "2");
    assert_eq!(String::from_utf8_lossy(&s0.stdout).trim(), "777777");
    assert_eq!(String::from_utf8_lossy(&sf.stdout).trim(), "777777");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asm_fn_tape_differential_parity_and_bytes_find_json_escape() {
    let dir = tmp_dir("tape-diff");
    let src = r#"
use std::testing;

@budget(max_heap_allocs = 0)
asm fn k_find(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::find_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { return i; }
        i = i + 1;
    }
    return n;
}

@budget(max_heap_allocs = 0)
asm fn k_count(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::count_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    let mut c: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { c = c + 1; }
        i = i + 1;
    }
    return c;
}

@budget(max_heap_allocs = 0)
asm fn k_json_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}

fn ref_find(buf: Bytes, needle: u64) -> u64 {
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { return i; }
        i = i + 1;
    }
    return n;
}

fn ref_count(buf: Bytes, needle: u64) -> u64 {
    let n = buf.len();
    let mut i: u64 = 0;
    let mut c: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { c = c + 1; }
        i = i + 1;
    }
    return c;
}

fn ref_esc(buf: Bytes) -> u64 {
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}

test "tape_bytes_sasm_0_to_129" {
    let n = testing::tape_range(0, 129);
    let mut b1 = Bytes::new();
    let mut b2 = Bytes::new();
    let mut b3 = Bytes::new();
    let mut b4 = Bytes::new();
    let mut b5 = Bytes::new();
    let mut b6 = Bytes::new();
    let mut b = Bytes::new();
    let mut i: u64 = 0;
    while i < n {
        let v = testing::tape_range(0, 255);
        b1.push_byte(v);
        b2.push_byte(v);
        b3.push_byte(v);
        b4.push_byte(v);
        b5.push_byte(v);
        b6.push_byte(v);
        b.push_byte(v);
        i = i + 1;
    }
    let needle = testing::tape_range(0, 255);
    assert_eq(k_find(b1, needle), ref_find(b2, needle));
    assert_eq(k_count(b3, needle), ref_count(b4, needle));
    assert_eq(k_json_esc(b5), ref_esc(b6));
    let from = testing::tape_range(0, n + 2);
        let want_opt = if from >= n {
            999999
        } else {
            let mut k = from;
            let mut ans: u64 = 999999;
            while k < n {
                let x = b.get_byte(k).unwrap_or(0);
                if x < 32 || x == 34 || x == 92 { ans = k; break; }
                k = k + 1;
            }
            ans
        };
    assert_eq(b.find_json_escape(from).unwrap_or(999999), want_opt);
}
"#;
    std::fs::write(dir.join("diff.blz"), src).unwrap();
    for (label, args, envs) in [
        ("fast", vec!["test", "--fast", "--seed", "20270101", "--cases", "48", "diff.blz"], vec![]),
        ("compiled-asm1", vec!["test", "--compiled", "--seed", "20270101", "--cases", "48", "diff.blz"], vec![("BARYON_BLAZAR_ASM", "1")]),
        ("compiled-asm0", vec!["test", "--compiled", "--seed", "20270101", "--cases", "48", "diff.blz"], vec![("BARYON_BLAZAR_ASM", "0")]),
    ] {
        let out = run_blazar(&args, &dir, &envs);
        assert!(out.status.success(), "{label} failed:\n{}\n{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asm_fn_contracts_enforce_on_both_native_and_fallback_paths() {
    let dir = tmp_dir("contracts");
    let req_src = r#"
asm fn k_find(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::find_byte"
    requires needle <= 255
{
    let _ = needle;
    return buf.len();
}
fn mk(s: &str) -> Bytes {
    let mut b = Bytes::new();
    b.extend_str(s);
    return b;
}
fn main() { println(k_find(mk("abc"), 300)); }
"#;
    std::fs::write(dir.join("req.blz"), req_src).unwrap();
    let bin = dir.join("req_bin");
    let b = run_blazar(&["build", "req.blz", "-o", bin.to_str().unwrap()], &dir, &[]);
    assert!(b.status.success(), "{}", String::from_utf8_lossy(&b.stderr));
    for v in ["1", "0"] {
        let r = Command::new(&bin).env("BARYON_BLAZAR_ASM", v).output().unwrap();
        assert!(!r.status.success(), "ASM={v} should fail precondition");
        assert!(String::from_utf8_lossy(&r.stderr).contains("E-CONTRACT-001"));
    }
    let rf = run_blazar(&["run", "--fast", "req.blz"], &dir, &[]);
    assert!(!rf.status.success());
    assert!(String::from_utf8_lossy(&rf.stderr).contains("E-CONTRACT-001"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn asm_fn_diagnostics_e_asm_001_through_005_and_contextual_keywords() {
    let cases = [
        ("missing_kernel", "asm fn f(b: Bytes) -> u64 { return b.len(); }", "E-ASM-001"),
        ("kernel_on_plain_fn", "fn f(b: Bytes) -> u64 kernel \"bytes.sasm::find_byte\" { return b.len(); }", "E-ASM-001"),
        ("path_traversal", "asm fn f(b: Bytes) -> u64 kernel \"../bytes.sasm::find_json_escape\" { return b.len(); }", "E-ASM-001"),
        ("malformed_spec", "asm fn f(b: Bytes) -> u64 kernel \"find_json_escape\" { return b.len(); }", "E-ASM-001"),
        ("unknown_kernel", "asm fn f(b: Bytes) -> u64 kernel \"bytes.sasm::unknown_op\" { return b.len(); }", "E-ASM-002"),
        ("wrong_params", "asm fn f(b: Bytes) -> u64 kernel \"bytes.sasm::find_byte\" { return b.len(); }", "E-ASM-003"),
        ("wrong_ret", "asm fn f(b: Bytes) -> bool kernel \"bytes.sasm::find_json_escape\" { return b.len() == 0; }", "E-ASM-003"),
        ("mut_param", "asm fn f(mut b: Bytes) -> u64 kernel \"bytes.sasm::find_json_escape\" { return b.len(); }", "E-ASM-003"),
        ("generic_asm_fn", "asm fn f<T>(b: Bytes) -> u64 kernel \"bytes.sasm::find_json_escape\" { return b.len(); }", "E-ASM-004"),
        ("empty_fallback", "asm fn f(b: Bytes) -> u64 kernel \"bytes.sasm::find_json_escape\" {}", "E-ASM-005"),
    ];
    for (name, src, want_code) in cases {
        let err = blazar::compile(src).expect_err(&format!("{name} should fail"));
        assert_eq!(err.code, want_code, "{name}: got {} ({})", err.code, err.message);
    }

    // Contextual keywords: `asm` and `kernel` remain valid variable/function names!
    let compat = r#"
fn helper(asm: u64, kernel: u64) -> u64 {
    return asm + kernel;
}
fn main() {
    let asm: u64 = 10;
    let kernel: u64 = 32;
    assert_eq(helper(asm, kernel), 42);
}
"#;
    assert!(blazar::compile(compat).is_ok());
}

#[test]
fn asm_fn_multi_module_caps_zero_query_db_fmt_symbols_and_doc() {
    let dir = tmp_dir("multimod");
    std::fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"asm_mod_demo\"\nversion = \"0.1.0\"\ncaps = []\n",
    )
    .unwrap();
    let scan_src = r#"pub asm fn scan_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 {
            return i;
        }
        i = i + 1;
    }
    return n;
}
"#;
    let main_src = r#"mod scan;
use scan::scan_esc;

fn mk(s: &str) -> Bytes {
    let mut b = Bytes::new();
    b.extend_str(s);
    return b;
}
test "cross_module_asm_fn" {
    assert_eq(scan_esc(mk("hello\\world")), 5);
    assert_eq(scan_esc(mk("clean")), 5);
}
"#;
    std::fs::write(dir.join("scan.blz"), scan_src).unwrap();
    std::fs::write(dir.join("main.blz"), main_src).unwrap();

    // check, vet --strict-caps, test --fast, test --compiled all pass under caps = []
    for args in [
        vec!["check-project", "main.blz"],
        vec!["vet", "--strict-caps"],
        vec!["test", "--fast", "main.blz"],
        vec!["test", "--compiled", "main.blz"],
    ] {
        let r = run_blazar(&args, &dir, &[]);
        assert!(r.status.success(), "{args:?} failed:\n{}\n{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    }

    // QueryDb early cutoff: editing fallback body preserves module_interface fingerprint,
    // while changing kernel spec invalidates it.
    let mut db = blazar::query::QueryDb::new();
    let scan_path = dir.join("scan.blz");
    let (_, fp1) = db.module_interface(&scan_path).unwrap();
    let edited_body = scan_src.replace("let mut i: u64 = 0;", "let mut i: u64 = 0; // comment");
    db.set_overlay(&scan_path, edited_body);
    let (_, fp2) = db.module_interface(&scan_path).unwrap();
    assert_eq!(fp1, fp2, "fallback body edit must preserve QueryDb interface fingerprint");

    let edited_kernel = scan_src.replace("bytes.sasm::find_json_escape", "bytes.sasm::find_byte");
    db.set_overlay(&scan_path, edited_kernel);
    let (_, fp3) = db.module_interface(&scan_path).unwrap();
    assert_ne!(fp1, fp3, "changing kernel spec must invalidate QueryDb interface fingerprint");

    // Formatter idempotence, symbol outline, and doc extraction
    let f1 = blazar::fmt::format_source(scan_src);
    let f2 = blazar::fmt::format_source(&f1);
    assert_eq!(f1, f2, "blazar fmt must be idempotent on pub asm fn");
    let syms = blazar::symbols::document_symbols(scan_src);
    assert!(syms.iter().any(|s| s.name == "scan_esc"), "LSP symbols must include asm fn");
    let doc_out = run_blazar(&["doc", "scan.blz"], &dir, &[]);
    assert!(doc_out.status.success());
    assert!(String::from_utf8_lossy(&doc_out.stdout).contains("scan_esc"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn singularity_bytes_sasm_source_matches_audited_registry() {
    let bytes_sasm_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../singularity/kernels/bytes.sasm");
    let src = std::fs::read_to_string(&bytes_sasm_path).expect("read tools/singularity/kernels/bytes.sasm");
    for expected_header in [
        "kernel find_byte(p: ptr, n: len, needle: byte) -> len reads page",
        "kernel count_byte(p: ptr, n: len, needle: byte) -> len reads page",
        "kernel find_json_escape(p: ptr, n: len) -> len reads page",
    ] {
        assert!(src.contains(expected_header), "bytes.sasm drift: missing `{expected_header}`");
    }
}

#[test]
fn review_h1_compiled_test_enforces_dual_body_parity_e_asm_006() {
    let dir = tmp_dir("h1-parity");
    let buggy = r#"
asm fn broken_fallback(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
{
    let _ = buf.len();
    return 999999;
}
test "catches_divergent_fallback" {
    let mut b = Bytes::new();
    b.extend_str("hi\"x");
    assert_eq(broken_fallback(b), 2);
}
"#;
    std::fs::write(dir.join("buggy.blz"), buggy).unwrap();
    let res = run_blazar(&["test", "--compiled", "buggy.blz"], &dir, &[("BARYON_BLAZAR_ASM", "1")]);
    assert!(!res.status.success(), "compiled test must catch divergent fallback");
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&res.stdout),
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(combined.contains("E-ASM-006"), "expected E-ASM-006, got:\n{combined}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_m1_refinement_without_semicolon_before_private_asm_fn() {
    let dir = tmp_dir("m1-refine");
    std::fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"m1_demo\"\nversion = \"0.1.0\"\ncaps = []\n",
    )
    .unwrap();
    let helper = r#"pub type Pos = u64 where self > 0
asm fn priv_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}
pub fn use_both(p: Pos, buf: Bytes) -> u64 {
    return p.get() + priv_esc(buf);
}
"#;
    let main_src = r#"mod helper;
use helper::{Pos, use_both};

test "m1_cross_module" {
    let mut b = Bytes::new();
    b.extend_str("ab\"c");
    assert_eq(use_both(Pos::const_new(10), b), 12);
}
"#;
    std::fs::write(dir.join("helper.blz"), helper).unwrap();
    std::fs::write(dir.join("main.blz"), main_src).unwrap();

    // QueryDb check_module on main.blz must cleanly extract stub without eating `asm`
    let mut db = blazar::query::QueryDb::new();
    let checked = db.check_module(&dir.join("main.blz"));
    assert!(checked.is_ok(), "QueryDb check_module failed: {:?}", checked.diagnostics);

    let r = run_blazar(&["test", "--compiled", "main.blz"], &dir, &[]);
    assert!(r.status.success(), "{}\n{}", String::from_utf8_lossy(&r.stdout), String::from_utf8_lossy(&r.stderr));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_l3_all_kernel_registries_and_bytes_sasm_in_sync() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let blz_reg = std::fs::read_to_string(root.join("src/singularity.rs")).unwrap();
    let simd_specs = std::fs::read_to_string(root.join("simd/src/specs.rs")).unwrap();
    let simd_kernels = std::fs::read_to_string(root.join("simd/src/kernels.rs")).unwrap();
    let sasm = std::fs::read_to_string(root.join("../singularity/kernels/bytes.sasm")).unwrap();

    for id in [
        "bytes.sasm::find_byte",
        "bytes.sasm::count_byte",
        "bytes.sasm::find_json_escape",
    ] {
        let kname = id.split("::").nth(1).unwrap();
        assert!(blz_reg.contains(id), "src/singularity.rs missing {id}");
        assert!(simd_specs.contains(id), "simd/src/specs.rs missing {id}");
        assert!(simd_kernels.contains(id), "simd/src/kernels.rs missing {id}");
        assert!(sasm.contains(&format!("kernel {kname}(")), "bytes.sasm missing {kname}");
    }
}

#[test]
fn asm_fn_forced_singularity_and_rust_simd_parity_incl_large_buffers() {
    let dir = tmp_dir("forced-singularity");
    let src = r#"
pub asm fn s_find(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::find_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { return i; }
        i = i + 1;
    }
    return n;
}

pub asm fn s_count(buf: Bytes, needle: u64) -> u64
    kernel "bytes.sasm::count_byte"
    requires needle <= 255
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    let mut total: u64 = 0;
    while i < n {
        if buf.get_byte(i).unwrap_or(0) == needle { total = total + 1; }
        i = i + 1;
    }
    return total;
}

pub asm fn s_json_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}

fn make_big() -> Bytes {
    let mut big = Bytes::new();
    let mut i: u64 = 0;
    while i < 20000 {
        if i % 13 == 0 { big.push_byte(44); } else { big.push_byte(97); }
        i = i + 1;
    }
    big.push_byte(34);
    return big;
}
test "forced backends parity across short and 20KB buffers" {
    assert_eq(s_find(make_big(), 34), 20000);
    assert_eq(s_count(make_big(), 44), 1539);
    assert_eq(s_json_esc(make_big()), 20000);
}
"#;
    let blz = dir.join("forced.blz");
    std::fs::write(&blz, src).unwrap();
    for mode in ["singularity", "rust-simd", "0"] {
        let out = Command::new(blazar_bin())
            .args(["test", "--compiled"])
            .arg(&blz)
            .env("BARYON_BLAZAR_ASM", mode)
            .output()
            .expect("run blazar test --compiled");
        assert!(
            out.status.success(),
            "BARYON_BLAZAR_ASM={mode} failed:
stdout:
{}
stderr:
{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
