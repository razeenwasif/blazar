#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blazar_4a_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn run_debug_and_opt(name: &str, blazar_src: &str, rust_main: &str) -> String {
    let unopt = blazar::compile_unoptimized(blazar_src).expect("compile unoptimized");
    let opt_rs = blazar::compile(blazar_src).expect("compile optimized");
    assert!(unopt.starts_with("#![forbid(unsafe_code)]"));
    assert!(opt_rs.starts_with("#![forbid(unsafe_code)]"));

    let out_unopt_dbg = compile_and_run(&format!("{name}_unopt_dbg"), &unopt, rust_main, false);
    let out_unopt_rel = compile_and_run(&format!("{name}_unopt_rel"), &unopt, rust_main, true);
    let out_opt_dbg = compile_and_run(&format!("{name}_opt_dbg"), &opt_rs, rust_main, false);
    let out_opt_rel = compile_and_run(&format!("{name}_opt_rel"), &opt_rs, rust_main, true);

    assert_eq!(
        out_unopt_dbg, out_unopt_rel,
        "unoptimized debug vs -O mismatch for {name}"
    );
    assert_eq!(
        out_unopt_dbg, out_opt_dbg,
        "unoptimized vs optimized debug output mismatch for {name}"
    );
    assert_eq!(
        out_opt_dbg, out_opt_rel,
        "optimized debug vs -O release output mismatch for {name}"
    );
    out_opt_rel
}

fn compile_and_run(tag: &str, emitted: &str, rust_main: &str, opt: bool) -> String {
    let dir = temp_dir(tag);
    let rs = dir.join("main.rs");
    let bin = dir.join("app");
    let full = format!("{emitted}\n{rust_main}\n");
    fs::write(&rs, &full).expect("write rs");

    let mut cmd = Command::new("rustc");
    cmd.arg("--edition=2024");
    if opt {
        cmd.arg("-O");
    }
    cmd.arg(&rs).arg("-o").arg(&bin);
    let out = cmd.output().expect("rustc");
    assert!(
        out.status.success(),
        "rustc failed ({tag}):\n{}\n--- code ---\n{full}",
        String::from_utf8_lossy(&out.stderr)
    );

    let run = Command::new(&bin).output().expect("run binary");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "binary failed ({tag}):\n{}",
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).expect("utf8 stdout")
}

#[test]
fn logical_short_circuit_and_precedence_parity() {
    let src = r#"
pub struct Counter {
    pub hits: u64,
}

trait Bump {
    fn bump(&mut self, val: bool) -> bool;
}

impl Bump for Counter {
    fn bump(&mut self, val: bool) -> bool {
        self.hits += 1;
        return val;
    }
}

pub fn test_short_circuit() -> (bool, bool, bool, u64) {
    let mut c: Counter = Counter { hits: 0 };
    let a: bool = false && c.bump(true);
    let b: bool = true || c.bump(false);
    let prec: bool = true || false && c.bump(false);
    let d: bool = false || (true && c.bump(true));
    return (a, b, prec && d, c.hits);
}
"#;
    let main = r#"
fn main() {
    let (a, b, cd, hits) = test_short_circuit();
    assert!(!a);
    assert!(b);
    assert!(cd);
    assert_eq!(hits, 1);
    println!("SC_OK:{hits}");
}
"#;
    let out = run_debug_and_opt("short_circuit", src, main);
    assert_eq!(out.trim(), "SC_OK:1");
}

#[test]
fn while_break_continue_and_empty_while_pruning() {
    let src = r#"
pub fn sum_odd_until(limit: u64, stop_at: u64) -> u64 {
    let mut i: u64 = 0;
    let mut acc: u64 = 0;
    while i < limit {
        i += 1;
        if i == 2 || i == 4 || i == 6 {
            continue;
        }
        if i > stop_at {
            break;
        }
        acc += i;
    }
    while false {
        acc += 9999;
    }
    return acc;
}
"#;
    let (_, stats) = blazar::compile_with_opt_report(src).expect("compile with opt report");
    assert!(
        stats.empty_loops_pruned >= 1,
        "expected `while false` to be pruned, got {stats:?}"
    );
    let main = r#"
fn main() {
    // 1 + 3 + 5 + 7 = 16 (skips 2, 4, 6; breaks at 8 > 7)
    let r = sum_odd_until(20, 7);
    assert_eq!(r, 16);
    println!("WHILE_OK:{r}");
}
"#;
    let out = run_debug_and_opt("while_loop", src, main);
    assert_eq!(out.trim(), "WHILE_OK:16");
}

#[test]
fn full_adts_generics_and_exhaustive_match_parity() {
    let src = r#"
pub enum Color {
    Red,
    Green,
    Blue,
}

pub enum Shape {
    Unit,
    Circle(i32),
    Rect { w: i32, h: i32 },
}

pub enum Either<L, R> {
    Left(L),
    Right(R),
}

trait Score {
    fn score(&self) -> i32;
}

impl Score for Color {
    fn score(&self) -> i32 {
        return match *self {
            Color::Red => 10,
            Color::Green => 20,
            Color::Blue => 30,
        };
    }
}

pub fn eval_shape(s: Shape) -> i32 {
    return match s {
        Shape::Unit => 0,
        Shape::Circle(r) => r * r * 3,
        Shape::Rect { w, h } => w * h,
    };
}

pub fn eval_either(e: Either<i32, String>) -> i32 {
    return match e {
        Either::Left(n) => n,
        Either::Right(s) => s.len() as i32,
    };
}

pub fn eval_option_nested(opt: Option<bool>) -> i32 {
    return match opt {
        Some(true) => 1,
        Some(false) => -1,
        None => 0,
    };
}

pub fn eval_result_and_int(r: Result<i32, i32>) -> i32 {
    return match r {
        Ok(v) => match v {
            0 => 100,
            -1 => -100,
            other => other,
        },
        Err(e) => -e,
    };
}

pub fn run_adt_suite() -> (i32, i32, i32, i32, i32) {
    let s1: i32 = eval_shape(Shape::Circle(4));
    let s2: i32 = eval_shape(Shape::Rect { w: 6, h: 7 });
    let e1: i32 = eval_either(Either::<i32, String>::Left(-5));
    let e2: i32 = eval_either(Either::<i32, String>::Right(String::from("blazar")));
    let n1: i32 = eval_option_nested(Some(false)) + eval_result_and_int(Ok(-1));
    return (s1, s2, e1, e2, n1);
}
"#;
    // Notice `*self` is not a Blazar unary op; `self` inside `&self` method auto-derefs in emit!
    let src = src.replace("match *self", "match self");
    let main = r#"
fn main() {
    let (s1, s2, e1, e2, n1) = run_adt_suite();
    assert_eq!(s1, 48);
    assert_eq!(s2, 42);
    assert_eq!(e1, -5);
    assert_eq!(e2, 6);
    assert_eq!(n1, -101);
    assert_eq!(<Color as Score>::score(&Color::Blue), 30);
    println!("ADT_OK:{s1}:{s2}:{e1}:{e2}:{n1}");
}
"#;
    let out = run_debug_and_opt("adt_suite", &src, main);
    assert_eq!(out.trim(), "ADT_OK:48:42:-5:6:-101");
}

#[test]
fn signed_integers_extremes_saturating_checked_and_casts_parity() {
    let src = r#"
pub fn signed_ops() -> (i32, i32, i64, i32, bool, u64) {
    let min32: i32 = -2147483648;
    let max32: i32 = 2147483647;
    let sat_low: i32 = min32.saturating_sub(10);
    let sat_high: i32 = max32.saturating_add(10);
    let min64: i64 = -9223372036854775808;
    let neg_x: i32 = -42;
    let pos_x: i32 = -neg_x;
    let ovf_none: bool = max32.checked_add(1).is_none();
    let narrowed: i32 = (1234_i64_placeholder as i32);
    let mut sum: i32 = 0;
    let lo: i32 = -3;
    for k in lo..4 {
        sum += k;
    }
    let converted: u64 = match pos_x.try_to_u64() {
        Some(v) => v,
        None => 0,
    };
    return (sat_low, sat_high, min64, pos_x + sum + narrowed, ovf_none, converted);
}
"#
    .replace("1234_i64_placeholder", "(100 as i64)");
    let main = r#"
fn main() {
    let (sat_low, sat_high, min64, sum_val, ovf_none, converted) = signed_ops();
    assert_eq!(sat_low, i32::MIN);
    assert_eq!(sat_high, i32::MAX);
    assert_eq!(min64, i64::MIN);
    assert_eq!(sum_val, 142);
    assert!(ovf_none);
    assert_eq!(converted, 42);
    println!("INT_OK:{sum_val}:{converted}");
}
"#;
    let out = run_debug_and_opt("signed_ints", &src, main);
    assert_eq!(out.trim(), "INT_OK:142:42");
}

#[test]
fn string_str_and_bytes_stdlib_methods_parity() {
    let src = r#"
pub fn string_suite(raw: String, prefix: &str) -> (bool, bool, bool, bool, u64, String) {
    let trimmed: String = raw.trim();
    let lower: String = trimmed.to_ascii_lowercase();
    let has_blz: bool = lower.contains("blazar");
    let starts: bool = lower.starts_with(prefix);
    let ends: bool = lower.ends_with(".blz");
    let ci_eq: bool = trimmed.eq_ignore_ascii_case("MAIN_BLAZAR.BLZ");
    let mut out: String = prefix.to_string();
    out.push_str("_");
    out.push_str(lower);
    let raw_bytes: Bytes = lower.as_bytes();
    let pat_bytes: Bytes = "blazar".as_bytes();
    let b_ok: bool = raw_bytes.contains(pat_bytes) && raw_bytes.ends_with(".blz".as_bytes());
    let b_len: u64 = if b_ok { raw_bytes.len() } else { 0 };
    return (has_blz, starts, ends, ci_eq, b_len, out);
}
"#;
    let main = r#"
fn main() {
    let (h, s, e, ci, blen, out) = string_suite("  Main_Blazar.BLZ \n".to_string(), "main");
    assert!(h && s && e && ci);
    assert_eq!(blen, 15);
    assert_eq!(out, "main_main_blazar.blz");
    println!("STR_OK:{blen}:{out}");
}
"#;
    let out = run_debug_and_opt("string_stdlib", src, main);
    assert_eq!(out.trim(), "STR_OK:15:main_main_blazar.blz");
}

#[test]
fn diagnostics_reject_non_exhaustive_unreachable_overflow_and_bad_control_flow() {
    // E-MATCH-001: missing enum variant
    let missing_variant = r#"
enum Mode { Fast, Safe, Strict }
pub fn f(m: Mode) -> u64 {
    return match m {
        Mode::Fast => 1,
        Mode::Safe => 2,
    };
}
"#;
    let err = blazar::compile(missing_variant).unwrap_err();
    assert_eq!(err.code, "E-MATCH-001");

    // E-MATCH-001: refutable nested Some(true) does NOT exhaust Option<bool>
    let refutable_opt = r#"
pub fn f(x: Option<bool>) -> u64 {
    return match x {
        Some(true) => 1,
        None => 0,
    };
}
"#;
    let err = blazar::compile(refutable_opt).unwrap_err();
    assert_eq!(err.code, "E-MATCH-001");

    // E-MATCH-001: integer match without wildcard
    let non_exhaustive_int = r#"
pub fn f(x: i32) -> i32 {
    return match x {
        0 => 1,
        -1 => 2,
    };
}
"#;
    let err = blazar::compile(non_exhaustive_int).unwrap_err();
    assert_eq!(err.code, "E-MATCH-001");

    // E-MATCH-002: unreachable arm after wildcard
    let unreachable_arm = r#"
enum Flag { A, B }
pub fn f(x: Flag) -> u64 {
    return match x {
        _ => 1,
        Flag::A => 2,
    };
}
"#;
    let err = blazar::compile(unreachable_arm).unwrap_err();
    assert_eq!(err.code, "E-MATCH-002");

    // E-MATCH-002: duplicate variant arm
    let dup_variant = r#"
enum Flag { A, B }
pub fn f(x: Flag) -> u64 {
    return match x {
        Flag::A => 1,
        Flag::A => 2,
        Flag::B => 3,
    };
}
"#;
    let err = blazar::compile(dup_variant).unwrap_err();
    assert_eq!(err.code, "E-MATCH-002");

    // E-MONO-001: recursive infinite-size enum
    let recursive_enum = r#"
enum Loop { Wrap(Loop), End }
pub fn f() -> u64 { return 0; }
"#;
    let err = blazar::compile(recursive_enum).unwrap_err();
    assert_eq!(err.code, "E-MONO-001");

    // E-TYPE: break outside loop
    let bad_break = r#"
pub fn f() -> u64 {
    break;
    return 0;
}
"#;
    let err = blazar::compile(bad_break).unwrap_err();
    assert_eq!(err.code, "E-TYPE");

    // E-TYPE: out-of-range i32 literal
    let bad_i32 = r#"
pub fn f() -> i32 {
    return 2147483648;
}
"#;
    let err = blazar::compile(bad_i32).unwrap_err();
    assert_eq!(err.code, "E-TYPE");

    // E-TYPE: unary `-` on u64
    let bad_neg_u64 = r#"
pub fn f(x: u64) -> u64 {
    return -x;
}
"#;
    let err = blazar::compile(bad_neg_u64).unwrap_err();
    assert_eq!(err.code, "E-TYPE");

    // E-CAPTURE-001: push_str on immutable String
    let bad_mut = r#"
pub fn f(s: String) -> u64 {
    s.push_str("x");
    return s.len();
}
"#;
    let err = blazar::compile(bad_mut).unwrap_err();
    assert_eq!(err.code, "E-CAPTURE-001");
}

#[test]
fn multi_module_enum_reexport_and_variant_hygiene() {
    let mut files = BTreeMap::new();
    files.insert(
        "main.blz".to_string(),
        r#"
mod inner;
pub use inner::Kind;
use inner::classify;

pub fn check(k: Kind) -> i32 {
    return classify(k);
}
"#
        .to_string(),
    );
    files.insert(
        "inner.blz".to_string(),
        r#"
pub enum Kind {
    Alpha,
    Beta(i32),
}

// Helper sharing a name with a variant? Test hygienic `::` rewriting!
fn Alpha() -> i32 {
    return 99;
}

pub fn classify(k: Kind) -> i32 {
    return match k {
        Kind::Alpha => Alpha(),
        Kind::Beta(n) => n,
    };
}
"#
        .to_string(),
    );

    let rust = blazar::compile_modules("main.blz", &files).expect("compile modules with enum");
    assert!(rust.contains("as Kind;"));
    let main = r#"
fn main() {
    assert_eq!(check(Kind::Alpha), 99);
    assert_eq!(check(Kind::Beta(-7)), -7);
    println!("MOD_ENUM_OK");
}
"#;
    let out = compile_and_run("mod_enum", &rust, main, true);
    assert_eq!(out.trim(), "MOD_ENUM_OK");
}

#[test]
fn formatter_symbols_and_editor_wiring_for_phase4a() {
    let src = "\
pub enum Verdict {
    Go,
    Hold(i32),
}

pub fn decide(v: Verdict, ok: bool) -> i32 {
    let mut n: i32 = -1;
    while n < 0 && ok {
        n += 1;
        break;
    }
    return match v {
        Verdict::Go => n,
        Verdict::Hold(x) => x as i32,
    };
}
";
    let once = blazar::fmt::format_source(src);
    let twice = blazar::fmt::format_source(&once);
    assert_eq!(
        once, twice,
        "formatter must be idempotent on Phase 4a syntax"
    );

    let idx = blazar::symbols::parse_document(&once);
    let enum_sym = idx
        .symbols
        .iter()
        .find(|s| s.name == "Verdict")
        .expect("Verdict enum indexed");
    assert_eq!(enum_sym.kind, blazar::symbols::SymbolKind::Enum);
    assert_eq!(enum_sym.kind.lsp_kind(), 10);
    assert_eq!(enum_sym.children.len(), 2);
    assert_eq!(
        enum_sym.children[0].kind,
        blazar::symbols::SymbolKind::EnumMember
    );
    assert_eq!(enum_sym.children[0].kind.lsp_kind(), 22);

    // Verify editor extension scaffolding files exist
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for rel in [
        "editors/vscode/package.json",
        "editors/vscode/language-configuration.json",
        "editors/vscode/syntaxes/blazar.tmLanguage.json",
        "editors/vscode/src/extension.js",
        "editors/vscode/icons/blazar-logo.svg",
        "editors/zed/languages/blazar/config.toml",
        "editors/zed/README.md",
    ] {
        assert!(root.join(rel).is_file(), "missing editor file: {rel}");
    }

    // Single-line enum variant indexing (Council Astra L1)
    let inline_idx = blazar::symbols::parse_document("pub enum Color { Red, Green, Blue }\n");
    let color_sym = inline_idx
        .symbols
        .iter()
        .find(|s| s.name == "Color")
        .expect("Color enum indexed");
    let vnames: Vec<&str> = color_sym.children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(vnames, vec!["Red", "Green", "Blue"]);

    // Verify `blazar fmt --stdin` CLI path
    let mut child = Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args(["fmt", "--stdin"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn blazar fmt --stdin");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"pub enum E{A,B}\npub fn f(x:i32)->i32{return x;}\n")
            .expect("write stdin");
    }
    let fmt_out = child.wait_with_output().expect("wait blazar fmt --stdin");
    assert!(
        fmt_out.status.success(),
        "blazar fmt --stdin failed: {}",
        String::from_utf8_lossy(&fmt_out.stderr)
    );
    let formatted_cli = String::from_utf8(fmt_out.stdout).expect("utf8");
    assert_eq!(formatted_cli, blazar::fmt::format_source(&formatted_cli));
}

#[test]
fn council_regressions_u64_suffix_indirect_recursion_shadowed_bytes_and_diagnostics() {
    // 1. Opus H1 / Astra H2: untyped Int emits `_u64`, preventing silent i32 overflow/truncation
    // 2. Opus M4 / Astra M5: heap-indirected recursive enum via `Vec<Tree>` works
    // 3. Astra H4: shadowed `Bytes` binding observing `.capacity()` must NOT fuse across shadowing
    // 4. Astra M2: nested `bool` variant exhaustiveness `Flag::Val(true)` + `Flag::Val(false)`
    // 5. Opus Low: `for i in 0..n {}` parses cleanly
    let src = r#"
pub enum Tree {
    Leaf(i32),
    Node(Vec<Tree>),
}

pub enum Flag {
    Val(bool),
}

pub fn sum_tree(t: Tree) -> i32 {
    return match t {
        Tree::Leaf(v) => v,
        Tree::Node(children) => {
            let mut total: i32 = 0;
            let n: u64 = children.len();
            let mut i: u64 = 0;
            while i < n {
                total += match children.get(i) {
                    Some(c) => sum_tree(c),
                    None => 0,
                };
                i += 1;
            }
            total
        }
    };
}

pub fn check_flag(f: Flag) -> i32 {
    return match f {
        Flag::Val(true) => 1,
        Flag::Val(false) => -1,
    };
}

pub fn run_regressions(n: u64) -> (i64, i64, u64, u64, i32, i32) {
    let mut acc = 0;
    acc += 3000000000;
    let big: i64 = 4294967296 as i64;

    // Shadowed Bytes: first `b` observes `.capacity()`, second shadowing `b` does not.
    let mut b: Bytes = Bytes::new();
    b.extend_str("ab");
    b.extend_str("cd");
    let first_cap: u64 = b.capacity();
    let mut b: Bytes = Bytes::new();
    b.extend_str("xy");
    b.extend_str("zw");
    let second_len: u64 = b.len();

    let mut range_sum: u64 = 0;
    for i in 0..n {
        range_sum += i;
    }

    let mut kids: Vec<Tree> = Vec::new();
    kids.push(Tree::Leaf(10));
    kids.push(Tree::Leaf(25));
    let tree_sum: i32 = sum_tree(Tree::Node(kids));
    let flag_sum: i32 = check_flag(Flag::Val(true)) + check_flag(Flag::Val(false)) + (range_sum as i32);

    return (acc as i64, big, first_cap, second_len, tree_sum, flag_sum);
}
"#;
    let main = r#"
fn main() {
    let (acc, big, first_cap, second_len, tree_sum, flag_sum) = run_regressions(5);
    assert_eq!(acc, 3_000_000_000);
    assert_eq!(big, 4_294_967_296);
    assert_eq!(second_len, 4);
    assert_eq!(tree_sum, 35);
    assert_eq!(flag_sum, 10);
    println!("REG_OK:{acc}:{big}:{first_cap}:{second_len}:{tree_sum}:{flag_sum}");
}
"#;
    let out = run_debug_and_opt("council_reg", src, main);
    assert!(
        out.starts_with("REG_OK:3000000000:4294967296:"),
        "got {out}"
    );

    // Astra H3: reserved `__blz_` compiler prefix rejected in bindings & params
    for bad_blz in [
        "pub fn f(__blz_h: Bytes) -> u64 { return __blz_h.len(); }",
        "pub fn f() -> i32 { let __blz_n: i32 = 1; return __blz_n; }",
        "pub fn f() -> i32 { let lo: i32 = 0; for __blz_i in lo..2 {} return 0; }",
        "pub fn f(x: Option<u64>) -> u64 { return match x { Some(__blz_v) => __blz_v, None => 0 }; }",
        "struct S { v: i32 } trait T { fn m(&self, x: i32) -> i32; } impl T for S { fn m(&self, __blz_x: i32) -> i32 { return __blz_x; } } pub fn f() -> i32 { return 0; }",
    ] {
        let err = blazar::compile(bad_blz).expect_err("expected __blz_ rejection");
        assert_eq!(err.code, "E-GEN-001", "for `{bad_blz}`, got {err:?}");
    }

    // Opus M5: matching `self` by value on a non-Copy enum in `&self` rejected with E-CAPTURE-001
    let bad_ref_match = r#"
enum Holder { Text(String), Empty }
trait Show { fn show(&self) -> u64; }
impl Show for Holder {
    fn show(&self) -> u64 {
        return match self {
            Holder::Text(s) => s.len(),
            Holder::Empty => 0,
        };
    }
}
pub fn f() -> u64 { return 0; }
"#;
    let err = blazar::compile(bad_ref_match).expect_err("non-Copy match self must fail");
    assert_eq!(err.code, "E-CAPTURE-001");

    // Astra M1: duplicate binding in same pattern rejected with E-TYPE
    let dup_pat_bind = r#"
enum Pair { Both(i32, i32) }
pub fn f(p: Pair) -> i32 {
    return match p {
        Pair::Both(x, x) => x,
    };
}
"#;
    let err = blazar::compile(dup_pat_bind).expect_err("duplicate pattern binding must fail");
    assert_eq!(err.code, "E-TYPE");

    // Astra M2: duplicate nested bool variant arm rejected with E-MATCH-002; missing rejected with E-MATCH-001
    let dup_nested_bool = r#"
enum Flag { Val(bool) }
pub fn f(x: Flag) -> i32 {
    return match x {
        Flag::Val(true) => 1,
        Flag::Val(true) => 2,
        Flag::Val(false) => 0,
    };
}
"#;
    assert_eq!(
        blazar::compile(dup_nested_bool).unwrap_err().code,
        "E-MATCH-002"
    );

    let missing_nested_bool = r#"
enum Flag { Val(bool) }
pub fn f(x: Flag) -> i32 {
    return match x {
        Flag::Val(true) => 1,
    };
}
"#;
    assert_eq!(
        blazar::compile(missing_nested_bool).unwrap_err().code,
        "E-MATCH-001"
    );

    // Opus Low: unknown Vec::<T>::bogus fails with E-PARSE, reserved primitive name fails with E-GEN-001
    let bad_vec_assoc = "pub fn f() -> u64 { let _v = Vec::<u64>::bogus(1); return 0; }";
    assert_eq!(blazar::compile(bad_vec_assoc).unwrap_err().code, "E-PARSE");

    let reserved_prim = "struct i32 { x: u64 } pub fn f() -> u64 { return 0; }";
    assert_eq!(
        blazar::compile(reserved_prim).unwrap_err().code,
        "E-GEN-001"
    );
}

#[test]
fn multi_module_enum_tuple_imported_second_field_and_generic_reexport() {
    // Opus M3 / Astra M6: imported type in 2nd tuple-variant slot must be renamed hygienically,
    // and `pub use` of a generic type must not emit a broken unmonomorphized `pub use`.
    let mut files = BTreeMap::new();
    files.insert(
        "main.blz".to_string(),
        r#"
mod types;
pub use types::Payload;
pub use types::Wrapper;
pub use types::Msg;

pub fn make_and_read(v: i32) -> i32 {
    let w: Wrapper<i32> = Wrapper { item: v };
    let m: Msg = Msg::Pair(10, Payload { val: w.item });
    return match m {
        Msg::Pair(tag, p) => (tag as i32) + p.val,
        Msg::Empty => 0,
    };
}
"#
        .to_string(),
    );
    files.insert(
        "types.blz".to_string(),
        r#"
pub struct Payload {
    pub val: i32,
}

pub struct Wrapper<T> {
    pub item: T,
}

pub enum Msg {
    Pair(u64, Payload),
    Empty,
}
"#
        .to_string(),
    );

    let unopt = blazar::compile_modules_unoptimized("main.blz", &files).expect("unopt");
    let opt_rs = blazar::compile_modules("main.blz", &files).expect("opt");
    let main = r#"
fn main() {
    assert_eq!(make_and_read(32), 42);
    println!("TUPLE_MOD_OK");
}
"#;
    assert_eq!(
        compile_and_run("tmod_u_d", &unopt, main, false).trim(),
        "TUPLE_MOD_OK"
    );
    assert_eq!(
        compile_and_run("tmod_u_r", &unopt, main, true).trim(),
        "TUPLE_MOD_OK"
    );
    assert_eq!(
        compile_and_run("tmod_o_d", &opt_rs, main, false).trim(),
        "TUPLE_MOD_OK"
    );
    assert_eq!(
        compile_and_run("tmod_o_r", &opt_rs, main, true).trim(),
        "TUPLE_MOD_OK"
    );
}
