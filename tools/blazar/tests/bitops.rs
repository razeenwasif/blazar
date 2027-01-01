//! `^`, `<<`, `>>`, `wrapping_add` and `wrapping_mul`, checked against Rust itself and against
//! the published SplitMix64 output that Ascent's `stats` module depends on.
#![forbid(unsafe_code)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

use blazar::interp::{Value, eval_fn};

fn run(tag: &str, emitted: &str, main: &str, optimized: bool) -> Output {
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "blazar_bit_{tag}_{optimized}_{}",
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

macro_rules! matrix {
    ($name:ident, $ty:ident, $variant:ident) => {
        #[test]
        fn $name() {
            let ty = stringify!($ty);
            let source = format!(
                "pub fn xor(a: {ty}, b: {ty}) -> {ty} {{ a ^ b }}\n\
                 pub fn shl(a: {ty}, b: {ty}) -> {ty} {{ a << b }}\n\
                 pub fn shr(a: {ty}, b: {ty}) -> {ty} {{ a >> b }}\n\
                 pub fn wadd(a: {ty}, b: {ty}) -> {ty} {{ a.wrapping_add(b) }}\n\
                 pub fn wmul(a: {ty}, b: {ty}) -> {ty} {{ a.wrapping_mul(b) }}\n\
                 test \"routes to the general language\" {{ assert(true); }}\n"
            );
            let top = $ty::BITS as $ty;
            let values = [
                $ty::MIN,
                $ty::MIN + 1,
                $ty::MAX / 3,
                $ty::MAX - 1,
                $ty::MAX,
                0,
                1,
                2,
                31,
                top - 1,
                top,
                (0 as $ty).wrapping_sub(1),
                (0 as $ty).wrapping_sub(7),
            ];
            let (mut expected, mut main) = (String::new(), String::from("fn main() {\n"));
            for a in values {
                for b in values {
                    let amount = u32::try_from(b).ok();
                    for (name, want) in [
                        ("xor", Some(a ^ b)),
                        ("shl", amount.and_then(|n| a.checked_shl(n))),
                        ("shr", amount.and_then(|n| a.checked_shr(n))),
                        ("wadd", Some(a.wrapping_add(b))),
                        ("wmul", Some(a.wrapping_mul(b))),
                    ] {
                        let args = vec![Value::$variant(a), Value::$variant(b)];
                        let got = eval_fn(&source, name, args).map(|o| o.return_val);
                        match want {
                            Some(v) => {
                                assert_eq!(got.unwrap(), Value::$variant(v), "{name} {a} {b}");
                                main += &format!(
                                    "println!(\"{{}}\", {name}(({a}_{ty}), ({b}_{ty})));\n"
                                );
                                expected += &format!("{v}\n");
                            }
                            None => assert!(
                                got.unwrap_err().contains("shift amount out of range"),
                                "{name} {a} {b}"
                            ),
                        }
                    }
                }
            }
            main += "}\n";
            assert_eq!(all_modes(stringify!($name), &source, &main), expected);
        }
    };
}

matrix!(u64_matrix_matches_rust, u64, U64);
matrix!(i32_matrix_matches_rust, i32, I32);
matrix!(i64_matrix_matches_rust, i64, I64);

#[test]
fn precedence_matches_rust_and_nested_types_still_close() {
    let source = r#"
pub fn mixed(a: u64, b: u64) -> Vec<Vec<u64>> {
    let mut out: Vec<Vec<u64>> = Vec::new();
    let mut row: Vec<u64> = Vec::new();
    row.push(a ^ b >> 1);
    row.push(a + b << 2);
    row.push(a << 2 + 1);
    row.push(a >> 1 >> 1);
    row.push(a << 3 >> 1);
    row.push(a ^ b * 3 ^ 5);
    row.push(a as u64 << 1);
    row.push(a<<1^b>>2);
    if a ^ b > 3 && a >> 1 < b { row.push(1); } else { row.push(0); }
    if a > b { row.push(2); }
    out.push(row);
    out
}
pub fn nested(m: Map<u64, Vec<u64>>) -> Option<Vec<Vec<u64>>> { None }
"#;
    let (a, b) = (100_u64, 77_u64);
    #[allow(clippy::precedence)]
    let want = vec![vec![
        a ^ b >> 1,
        a + b << 2,
        a << 2 + 1,
        a >> 1 >> 1,
        a << 3 >> 1,
        a ^ b * 3 ^ 5,
        a << 1,
        a << 1 ^ b >> 2,
        u64::from(a ^ b > 3 && a >> 1 < b),
        2,
    ]];
    let main = "fn main() { println!(\"{:?}\", mixed(100, 77)); }";
    assert_eq!(all_modes("precedence", source, main), format!("{want:?}\n"));
    let got = eval_fn(source, "mixed", vec![Value::U64(a), Value::U64(b)]).unwrap();
    let rows = want.into_iter();
    let rows = rows.map(|r| Value::Vec(r.into_iter().map(Value::U64).collect()));
    assert_eq!(got.return_val, Value::Vec(rows.collect()));
}

#[test]
fn bad_shift_amounts_and_types_are_rejected() {
    let code = |src: &str| blazar::compile(src).expect_err(src).code;
    for (ty, bad) in [
        ("i64", "a << 64"),
        ("i64", "a >> 64"),
        ("i32", "a << 32"),
        ("i32", "a >> -1"),
    ] {
        let src = format!("pub fn f(a: {ty}) -> {ty} {{ {bad} }}");
        assert_eq!(code(&src), "E-ARITH-002", "{ty} {bad}");
    }
    for good in ["a << 63", "a >> 0", "a >> -0"] {
        blazar::compile(&format!("pub fn f(a: i64) -> i64 {{ {good} }}")).expect(good);
    }
    for bad in [
        "pub fn f(a: i64, b: i32) -> i64 { a >> b }",
        "pub fn f(a: bool, b: i64) -> bool { a ^ a }",
        "pub fn f(a: i64, b: i32) -> i64 { a.wrapping_mul(b) }",
    ] {
        assert_eq!(code(bad), "E-TYPE", "{bad}");
    }
    // Angles that do not touch are not a shift.
    for bad in ["a > > 1", "a < < 1", "a >>= 1", "a ^", "^ a"] {
        let src = format!("pub fn f(a: i64) -> i64 {{ {bad} }}");
        assert_eq!(code(&src), "E-PARSE", "{bad}");
    }
}

#[test]
fn closures_and_async_functions_support_xor_and_shifts() {
    let closures = r#"
pub fn mix(n: u64) -> impl Fn(u64) -> u64 { return move |x| x ^ x >> 3 ^ n << 2; }
"#;
    let rust = blazar::compile(closures).expect("compile closures");
    let main = "fn main() { println!(\"{}\", mix(9)(1000)); }";
    let out = run("closure", &rust, main, true);
    let want = 1000_u64 ^ (1000 >> 3) ^ (9 << 2);
    assert_eq!(String::from_utf8_lossy(&out.stdout), format!("{want}\n"));
    let bad = closures.replace(">> 3", ">> 64");
    assert_eq!(blazar::compile(&bad).unwrap_err().code, "E-ARITH-002");

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples/async_gen.blz");
    let sample = fs::read_to_string(path).expect("async sample");
    let shifted = sample.replace("return waited + 10;", "return waited << 2 ^ waited >> 1;");
    assert_ne!(sample, shifted, "the async sample changed");
    let rust = blazar::compile(&shifted).expect("compile async");
    assert!(rust.contains("((waited << 2) ^ (waited >> 1))"), "{rust}");
    let bad = shifted.replace("<< 2", "<< 64");
    assert_eq!(blazar::compile(&bad).unwrap_err().code, "E-ARITH-002");
}

#[test]
fn splitmix64_matches_the_reference_stream() {
    let source = r#"
pub fn mix(seed: u64) -> u64 {
    let a: u64 = (seed ^ seed >> 30).wrapping_mul(13787848793156543929);
    let b: u64 = (a ^ a >> 27).wrapping_mul(10723151780598845931);
    b ^ b >> 31
}
pub fn stream(seed: u64, count: u64) -> Vec<u64> {
    let mut out: Vec<u64> = Vec::new();
    let mut state: u64 = seed;
    for i in 0..count {
        state = state.wrapping_add(11400714819323198485);
        out.push(mix(state));
    }
    out
}
"#;
    // First outputs of the reference C implementation (Vigna) for seed 1234567.
    let want: [u64; 5] = [
        6457827717110365317,
        3203168211198807973,
        9817491932198370423,
        4593380528125082431,
        16408922859458223821,
    ];
    let got = eval_fn(source, "stream", vec![Value::U64(1234567), Value::U64(5)]).unwrap();
    assert_eq!(got.return_val, Value::Vec(want.map(Value::U64).to_vec()));
    let main = "fn main() { println!(\"{:?}\", stream(1234567, 5)); }";
    assert_eq!(all_modes("splitmix", source, main), format!("{want:?}\n"));
}
