//! Integer `/` and `%`: the generated Rust, the interpreter and Rust itself must agree on
//! every boundary value, on faults, and with the optimizer on or off.
#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use blazar::interp::{Value, eval_fn};

const U64S: [u64; 8] = [0, 1, 2, 3, 7, 255, u64::MAX - 1, u64::MAX];
const I32S: [i32; 10] = [i32::MIN, i32::MIN + 1, -7, -2, -1, 0, 1, 2, 7, i32::MAX];
const I64S: [i64; 10] = [i64::MIN, i64::MIN + 1, -7, -2, -1, 0, 1, 2, 7, i64::MAX];

fn run(tag: &str, emitted: &str, main: &str, optimized: bool) -> Output {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "blazar_div_{tag}_{optimized}_{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let (rs, bin) = (dir.join("main.rs"), dir.join("app"));
    fs::write(&rs, format!("{emitted}\n{main}\n")).expect("write");
    let mut cmd = Command::new("rustc");
    cmd.args(["--edition=2024", "-Funsafe-code"]);
    if optimized {
        cmd.arg("-O");
    }
    let built = cmd.arg(&rs).arg("-o").arg(&bin).output().expect("rustc");
    assert!(
        built.status.success(),
        "rustc failed ({tag}):\n{}\n{emitted}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = Command::new(&bin).output().expect("run");
    let _ = fs::remove_dir_all(&dir);
    out
}

/// Runs optimized and unoptimized output in debug and `-O`, and returns the one shared stdout.
fn all_modes(tag: &str, source: &str, main: &str) -> String {
    let plain = blazar::compile_unoptimized(source).expect("compile unoptimized");
    let opt = blazar::compile(source).expect("compile");
    let mut seen: Vec<String> = Vec::new();
    for (name, rust) in [("plain", &plain), ("opt", &opt)] {
        for optimized in [false, true] {
            let out = run(&format!("{tag}_{name}"), rust, main, optimized);
            assert!(
                out.status.success(),
                "{tag}/{name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            seen.push(String::from_utf8(out.stdout).expect("utf8"));
        }
    }
    assert!(seen.windows(2).all(|w| w[0] == w[1]), "{tag}: {seen:?}");
    seen.remove(0)
}

fn matrix_source(ty: &str) -> String {
    format!(
        "pub fn quot(a: {ty}, b: {ty}) -> {ty} {{ a / b }}\n\
         pub fn rem(a: {ty}, b: {ty}) -> {ty} {{ a % b }}\n\
         pub fn cquot(a: {ty}, b: {ty}) -> Option<{ty}> {{ a.checked_div(b) }}\n\
         pub fn crem(a: {ty}, b: {ty}) -> Option<{ty}> {{ a.checked_rem(b) }}\n"
    )
}

macro_rules! matrix {
    ($name:ident, $ty:ident, $variant:ident, $values:expr) => {
        #[test]
        fn $name() {
            let source = matrix_source(stringify!($ty));
            let (mut expected, mut main) = (String::new(), String::from("fn main() {\n"));
            for a in $values {
                for b in $values {
                    let args = || vec![Value::$variant(a), Value::$variant(b)];
                    let call = |f: &str| eval_fn(&source, f, args()).map(|o| o.return_val);
                    let lit = |v: $ty| format!("({v}_{})", stringify!($ty));
                    for (plain, checked, want) in [
                        ("quot", "cquot", a.checked_div(b)),
                        ("rem", "crem", a.checked_rem(b)),
                    ] {
                        // The interpreter agrees with Rust, faults included.
                        let boxed = want.map(|v| Box::new(Value::$variant(v)));
                        assert_eq!(call(checked).unwrap(), Value::Option(boxed), "{a} {b}");
                        match want {
                            Some(v) => {
                                assert_eq!(call(plain).unwrap(), Value::$variant(v), "{a} {b}");
                                main += &format!(
                                    "println!(\"{{}}\", {plain}({}, {}));\n",
                                    lit(a),
                                    lit(b)
                                );
                                expected += &format!("{v}\n");
                            }
                            None => {
                                let reason = if b == 0 {
                                    "division by zero"
                                } else {
                                    "division overflow"
                                };
                                assert!(call(plain).unwrap_err().contains(reason), "{a} {b}");
                            }
                        }
                        main +=
                            &format!("println!(\"{{:?}}\", {checked}({}, {}));\n", lit(a), lit(b));
                        expected += &format!("{want:?}\n");
                    }
                }
            }
            main += "}\n";
            assert_eq!(all_modes(stringify!($name), &source, &main), expected);
        }
    };
}

matrix!(u64_matrix_matches_rust, u64, U64, U64S);
matrix!(i32_matrix_matches_rust, i32, I32, I32S);
matrix!(i64_matrix_matches_rust, i64, I64, I64S);

#[test]
fn precedence_associativity_and_comments() {
    let source = r#"
pub fn mixed(a: u64, b: u64, c: u64) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    out.push(a / b / c);
    out.push(a / (b / c));
    out.push(a / b * c);
    out.push(a * b % c);
    out.push(a % b * c);
    out.push(a + b / c);
    out.push(a - b % c);
    out.push((a + b) / c);
    out.push(a/b); // a trailing comment is still a comment
    out.push(a /* so is / this % one */ / /* nested /* too */ */ b);
    out.push(a as u64 / c);
    if a % b == 4 && a / b > 2 { out.push(1); } else { out.push(0); }
    out
}
pub fn signed(a: i64) -> i64 { -a / 2 + -7 % 4 }
"#;
    let (a, b, c) = (100_u64, 12_u64, 5_u64);
    let want = vec![
        a / b / c,
        a / (b / c),
        a / b * c,
        a * b % c,
        a % b * c,
        a + b / c,
        a - b % c,
        (a + b) / c,
        a / b,
        a / b,
        a / c,
        1,
    ];
    let signed = -9_i64 / 2 + -7 % 4;
    let main = "fn main() { println!(\"{:?} {}\", mixed(100, 12, 5), signed(9)); }";
    assert_eq!(
        all_modes("precedence", source, main),
        format!("{want:?} {signed}\n")
    );
    let args = vec![Value::U64(a), Value::U64(b), Value::U64(c)];
    assert_eq!(
        eval_fn(source, "mixed", args).unwrap().return_val,
        Value::Vec(want.into_iter().map(Value::U64).collect())
    );
    assert_eq!(
        eval_fn(source, "signed", vec![Value::I64(9)])
            .unwrap()
            .return_val,
        Value::I64(signed)
    );
}

#[test]
fn constants_fold_without_changing_results_or_hiding_faults() {
    let source = r#"
pub fn folded(v: Vec<u64>) -> u64 { 17 / 5 * 10 + 17 % 5 + v.len() }
pub fn folded_i32() -> i32 { let v: Vec<u64> = Vec::new(); if v.len() == 0 { return -17 / 5; } 0 }
pub fn by_one(a: u64) -> u64 { let v: Vec<u64> = Vec::new(); a / 1 + v.len() }
"#;
    let (rust, stats) = blazar::compile_with_opt_report(source).expect("compile");
    assert!(stats.const_folds >= 5, "{stats:?}\n{rust}");
    assert!(!rust.contains(" / ") && !rust.contains(" % "), "{rust}");
    let main = "fn main() { println!(\"{} {} {}\", folded(Vec::new()), folded_i32(), by_one(9)); }";
    assert_eq!(all_modes("fold", source, main), "32 -3 9\n");

    // A fault must survive `* 0`, an unused result, and a loop that ignores it.
    let faults = r#"
pub fn times_zero(a: u64, b: u64) -> u64 { let v: Vec<u64> = Vec::new(); (a / b) * 0 + v.len() }
pub fn unused(a: u64, b: u64) -> u64 { let v: Vec<u64> = Vec::new(); let _dead: u64 = a % b; v.len() }
pub fn over_one(a: u64, b: u64) -> u64 { let v: Vec<u64> = Vec::new(); (a / b) / 1 + v.len() }
pub fn looped(a: u64, b: u64) -> u64 {
    let v: Vec<u64> = Vec::new();
    for i in 0..3 { let _dead: u64 = (a + i) / b; }
    v.len()
}
"#;
    let plain = blazar::compile_unoptimized(faults).expect("compile");
    let opt = blazar::compile(faults).expect("compile");
    for name in ["times_zero", "unused", "over_one", "looped"] {
        let args = vec![Value::U64(1), Value::U64(0)];
        let err = eval_fn(faults, name, args).unwrap_err();
        assert!(err.contains("division by zero"), "{name}: {err}");
        // The zero is a runtime value, so rustc cannot reject it at compile time.
        let main = format!(
            "fn main() {{ let z = std::env::args().count() as u64 - 1; println!(\"{{}}\", {name}(1, z)); }}"
        );
        for (tag, rust) in [("plain", &plain), ("opt", &opt)] {
            for optimized in [false, true] {
                let out = run(&format!("fault_{name}_{tag}"), rust, &main, optimized);
                assert!(!out.status.success(), "{name}/{tag} hid the fault");
            }
        }
    }
}

#[test]
fn literal_zero_and_wrong_types_are_rejected() {
    let code = |src: &str| blazar::compile(src).expect_err(src).code;
    for bad in ["a / 0", "a % 0", "1 + a / 0"] {
        let src =
            format!("pub fn f(a: u64) -> u64 {{ let v: Vec<u64> = Vec::new(); {bad} + v.len() }}");
        assert_eq!(code(&src), "E-ARITH-001", "{bad}");
    }
    assert_eq!(code("pub fn f(a: i32) -> i32 { a / -0 }"), "E-ARITH-001");
    for bad in [
        "pub fn f(a: i32, b: i64) -> i64 { a / b }",
        "pub fn f(a: bool, b: i64) -> bool { a % a }",
        "pub fn f(a: &str, b: i64) -> i64 { a / b }",
        "pub fn f(a: i64, b: i32) -> Option<i64> { a.checked_div(b) }",
    ] {
        assert_eq!(code(bad), "E-TYPE", "{bad}");
    }
    for bad in ["a /", "/ a", "a % % a", "a /= a"] {
        let src = format!("pub fn f(a: i64) -> i64 {{ {bad} }}");
        assert_eq!(code(&src), "E-PARSE", "{bad}");
    }
}

#[test]
fn closures_and_async_functions_support_both_operators() {
    let closures = r#"
pub fn halves(n: u64) -> impl Fn(u64) -> u64 { return move |x| x / n + x % n; }
"#;
    let rust = blazar::compile(closures).expect("compile closures");
    let main = "fn main() { println!(\"{}\", halves(4)(23)); }";
    let out = run("closure", &rust, main, true);
    assert_eq!(String::from_utf8_lossy(&out.stdout), "8\n");
    let bad = closures.replace("x % n", "x % 0");
    assert_eq!(blazar::compile(&bad).unwrap_err().code, "E-ARITH-001");

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/async_gen.blz");
    let sample = fs::read_to_string(path).expect("async sample");
    let divided = sample.replace("return waited + 10;", "return waited / 3 + waited % 10;");
    assert_ne!(sample, divided, "the async sample changed");
    let rust = blazar::compile(&divided).expect("compile async");
    assert!(rust.contains("((waited / 3) + (waited % 10))"), "{rust}");
    let bad = divided.replace("waited / 3", "waited / 0");
    assert_eq!(blazar::compile(&bad).unwrap_err().code, "E-ARITH-001");
}

/// The byte framing the Ascent ledger needs, which was not expressible before.
#[test]
fn little_endian_bytes_round_trip() {
    let source = r#"
pub fn to_le(n: u64) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    let mut rest: u64 = n;
    for i in 0..8 { out.push(rest % 256); rest = rest / 256; }
    out
}
"#;
    for n in U64S.into_iter().chain([0x0123_4567_89ab_cdef]) {
        let want = n.to_le_bytes().map(|b| Value::U64(u64::from(b)));
        assert_eq!(
            eval_fn(source, "to_le", vec![Value::U64(n)])
                .unwrap()
                .return_val,
            Value::Vec(want.to_vec())
        );
    }
    let main = "fn main() { println!(\"{:?}\", to_le(0x0123456789abcdef)); }";
    assert_eq!(
        all_modes("bytes", source, main),
        format!("{:?}\n", 0x0123_4567_89ab_cdef_u64.to_le_bytes())
    );
}
