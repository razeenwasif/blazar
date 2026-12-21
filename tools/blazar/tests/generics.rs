//! Phase 3b: Generics, trait constraints, `where` clauses, generic structs,
//! `impl Trait for Type`, turbofish, call-site type inference, and explicit
//! Blazar monomorphization with differential debug / `-O` execution.

use std::{
    fs,
    path::Path,
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn rustc() -> std::ffi::OsString {
    std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())
}

fn build_and_run(dir: &Path, rust: &str, optimized: bool) -> String {
    let tag = if optimized { "opt" } else { "dbg" };
    let src = dir.join(format!("{tag}.rs"));
    let bin = dir.join(format!("{tag}-bin"));
    fs::write(&src, rust).unwrap();
    let mut cmd = Command::new(rustc());
    cmd.current_dir(dir);
    if optimized {
        cmd.arg("-O");
    }
    let build = cmd
        .args(["--edition=2024", "-Funsafe-code", "-Dwarnings"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "rustc ({tag}) failed:\n{}\n--- source ---\n{rust}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary ({tag}) failed: {:?}\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

fn differential(rust: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "blazar-gen-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let debug = std::panic::catch_unwind(|| build_and_run(&dir, rust, false));
    let opt = std::panic::catch_unwind(|| build_and_run(&dir, rust, true));
    fs::remove_dir_all(&dir).unwrap();
    let unwrap =
        |r: std::thread::Result<String>| r.unwrap_or_else(|e| std::panic::resume_unwind(e));
    let (debug, opt) = (unwrap(debug), unwrap(opt));
    assert_eq!(debug, opt, "debug and -O stdout diverge");
    debug
}

fn assert_safe_monomorphized(rust: &str) {
    assert!(rust.starts_with("#![forbid(unsafe_code)]"), "{rust}");
    let body = rust.replacen("#![forbid(unsafe_code)]", "", 1);
    for forbidden in ["unsafe", "Box<", "Box::", "dyn ", "Rc<", "Arc<"] {
        assert!(!body.contains(forbidden), "`{forbidden}` in:\n{rust}");
    }
    // Verify Blazar explicitly monomorphized all generic items (no Rust-level generic defs)
    for line in body.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("fn ")
            || trimmed.starts_with("pub fn ")
            || trimmed.starts_with("struct ")
            || trimmed.starts_with("pub struct ")
            || trimmed.starts_with("impl<")
        {
            assert!(
                !trimmed.contains('<'),
                "expected fully monomorphized Rust item, got: {trimmed}"
            );
        }
    }
}

fn run(src: &str, main_body: &str) -> String {
    let rust = blazar::compile(src).unwrap_or_else(|e| panic!("{e:?}\n{src}"));
    assert_safe_monomorphized(&rust);
    differential(&format!("{rust}\nfn main() {{\n{main_body}\n}}\n"))
}

fn rejects(src: &str, code: &str) {
    let e = blazar::compile(src).expect_err(&format!("unexpected acceptance:\n{src}"));
    assert_eq!(e.code, code, "{e:?}\n{src}");
}

// ------------------------------------------------- 1. Parity & Monomorphization

#[test]
fn example_generics_blz_monomorphizes_and_runs_differentially() {
    let src = include_str!("../examples/generics.blz");
    let rust = blazar::compile(src).unwrap();
    assert_safe_monomorphized(&rust);
    assert!(rust.contains("struct Boxed__1__u64__end"), "{rust}");
    assert!(
        rust.contains("struct Pair__2__Boxed__1__u64__end__u64__end"),
        "{rust}"
    );
    assert!(
        rust.contains("fn boost_and_score__1__Boxed__1__u64__end__end"),
        "{rust}"
    );
    assert!(
        rust.contains("fn sum_two__2__Boxed__1__u64__end__u64__end"),
        "{rust}"
    );

    let out = run(src, r#"println!("{:?}", run_generics_demo());"#);
    assert_eq!(out, "(42, 15, 7)\n");
}

#[test]
fn generic_identity_swap_and_turbofish() {
    let src = r#"
pub struct Pair<A, B> {
    pub first: A,
    pub second: B,
}

fn id<T>(x: T) -> T {
    return x;
}

fn swap<A, B>(p: Pair<A, B>) -> Pair<B, A> {
    return Pair { first: p.second, second: p.first };
}

pub fn run_test() -> (u64, bool, u64) {
    let a = id(7);
    let b = id::<bool>(true);
    let p = Pair::<u64, bool> { first: a, second: b };
    let q = swap(p);
    let c = id(q.second) + 3;
    return (a, q.first, c);
}
"#;
    let out = run(src, r#"println!("{:?}", run_test());"#);
    assert_eq!(out, "(7, true, 10)\n");
}

#[test]
fn nested_generic_impls_and_forwarding_bounds() {
    let src = r#"
trait Weight {
    fn weight(&self) -> u64;
}

struct Wrap<T> {
    inner: T,
}

impl Weight for u64 {
    fn weight(&self) -> u64 { return self; }
}

impl<T: Weight> Weight for Wrap<T> {
    fn weight(&self) -> u64 { return self.inner.weight() * 2; }
}

fn double_weight<T: Weight>(x: T) -> u64 {
    return x.weight() + x.weight();
}

fn forward<U: Weight>(v: U) -> u64 {
    return double_weight(v);
}

pub fn run_nested() -> u64 {
    let w = Wrap { inner: Wrap { inner: 5 } };
    return forward(w);
}
"#;
    let out = run(src, r#"println!("{}", run_nested());"#);
    assert_eq!(out, "40\n");
}

// ------------------------------------------------- 2. Bound Violations (E-BOUND-001)

#[test]
fn rejects_unsatisfied_bounds_in_generic_body_and_call_sites() {
    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
fn bad<T>(x: T) -> u64 {
    return x.score();
}
"#,
        "E-BOUND-001",
    );

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
fn need_score<T: Score>(x: T) -> u64 { return x.score(); }
fn bad_forward<U>(u: U) -> u64 { return need_score(u); }
"#,
        "E-BOUND-001",
    );

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
impl Score for u64 { fn score(&self) -> u64 { return self; } }
fn need_score<T: Score>(x: T) -> u64 { return x.score(); }
pub fn main_bad() -> u64 { return need_score(true); }
"#,
        "E-BOUND-001",
    );

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
struct Boxed<T> { value: T }
impl Score for u64 { fn score(&self) -> u64 { return self; } }
impl<T: Score> Score for Boxed<T> { fn score(&self) -> u64 { return self.value.score(); } }
fn need_score<T: Score>(x: T) -> u64 { return x.score(); }
pub fn main_bad() -> u64 { return need_score(Boxed { value: true }); }
"#,
        "E-BOUND-001",
    );
}

// ------------------------------------------------- 3. Coherence, Arity, Inference & Recursion Guard

#[test]
fn rejects_coherence_violations() {
    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
impl Score for u64 { fn score(&self) -> u64 { return self; } }
impl Score for u64 { fn score(&self) -> u64 { return self + 1; } }
"#,
        "E-COH-001",
    );

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
struct Boxed<T> { value: T }
impl<T: Score> Score for Boxed<T> { fn score(&self) -> u64 { return self.value.score(); } }
impl Score for Boxed<u64> { fn score(&self) -> u64 { return self.value; } }
"#,
        "E-COH-001",
    );
}

#[test]
fn rejects_type_param_arity_inference_and_signature_errors() {
    rejects("struct Bad<T, T> { a: T }", "E-GEN-001");

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
fn bad<T>(x: T) -> u64 where U: Score { return 0; }
"#,
        "E-GEN-001",
    );

    rejects(
        r#"
fn id<T>(x: T) -> T { return x; }
pub fn bad() -> u64 { return id::<u64, bool>(1); }
"#,
        "E-GEN-002",
    );

    rejects(
        r#"
fn phantom<T>() -> u64 { return 1; }
pub fn bad() -> u64 { return phantom(); }
"#,
        "E-GEN-002",
    );

    rejects(
        r#"
fn first<T>(a: T, _b: T) -> T { return a; }
pub fn bad() -> u64 { return first(1, true); }
"#,
        "E-TYPE",
    );

    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
struct Item { val: u64 }
impl Score for Item {
    fn score(&self) -> u64 {
        self.val += 1;
        return self.val;
    }
}
"#,
        "E-CAPTURE-001",
    );
}

#[test]
fn rejects_infinite_monomorphization_recursion_and_cyclic_structs() {
    // 1. Infinite generic fn recursion -> E-MONO-001
    rejects(
        r#"
struct Wrap<T> { inner: T }
fn bomb<T>(x: T) -> u64 {
    return bomb(Wrap { inner: x });
}
pub fn trigger() -> u64 {
    return bomb(1);
}
"#,
        "E-MONO-001",
    );

    // 2. Unbounded recursive generic struct expansion -> E-MONO-001
    rejects(
        r#"
struct Grow<T> { next: Grow<(T, T)> }
fn use_grow(g: Grow<u64>) -> u64 { return 0; }
"#,
        "E-MONO-001",
    );

    // 3. Direct cyclic struct layout -> E-MONO-001
    rejects(
        r#"
trait Dummy { fn d(&self) -> u64; }
struct Loop { next: Loop }
impl Dummy for Loop { fn d(&self) -> u64 { return 0; } }
"#,
        "E-MONO-001",
    );
}

// ------------------------------------------------- 4. Council Hardening Regressions

#[test]
fn council_qualified_trait_dispatch_branch_locals_and_string_len() {
    // 1. Concrete type implements BOTH A::val and B::val; generic callers resolve via declared bound!
    let src = r#"
trait A { fn val(&self) -> u64; }
trait B { fn val(&self) -> u64; }
trait FlagLen { fn len(&self) -> bool; }

impl A for u64 { fn val(&self) -> u64 { return self + 10; } }
impl B for u64 { fn val(&self) -> u64 { return self + 100; } }
impl FlagLen for u64 { fn len(&self) -> bool { return self > 0; } }

fn via_a<T: A>(x: T) -> u64 { return x.val(); }
fn via_b<T: B>(x: T) -> u64 { return x.val(); }
fn id<T>(x: T) -> T { return x; }
fn check_flag<T: FlagLen>(x: T) -> bool { return x.len(); }

pub fn run_council() -> (u64, u64, u64, bool, bool) {
    let a = via_a(5);
    let b = via_b(5);
    let c = id(if true { let x: u64 = 7; x } else { 9 });
    let s = String::from("hi");
    let short = s.len() < 5;
    let fl = check_flag(1);
    return (a, b, c, short, fl);
}
"#;
    let out = run(src, r#"println!("{:?}", run_council());"#);
    assert_eq!(out, "(15, 105, 7, true, true)\n");
}

#[test]
fn council_rejects_mangling_collision_struct_bounds_unconstrained_impl_and_str_fields() {
    // 1. Reserved `__` separator in user function name -> E-GEN-001
    rejects(
        r#"
fn id<T>(x: T) -> T { return x; }
fn id__u64(x: u64) -> u64 { return x + 1; }
"#,
        "E-GEN-001",
    );

    // 2. Struct type-parameter bound violation -> E-BOUND-001
    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
struct Scored<T: Score> { value: T }
pub fn bad() -> u64 {
    let _s = Scored { value: true };
    return 0;
}
"#,
        "E-BOUND-001",
    );

    // 3. Unconstrained type parameter on `impl<T> Trait for u64` -> E-GEN-001
    rejects(
        r#"
trait Score { fn score(&self) -> u64; }
impl<T: Score> Score for u64 { fn score(&self) -> u64 { return self; } }
"#,
        "E-GEN-001",
    );

    // 4. Borrowed `&str` in struct field -> E-TYPE
    rejects(
        r#"
struct Boxed<T> { value: T }
pub fn bad() -> u64 {
    let _b = Boxed { value: "hi" };
    return 0;
}
"#,
        "E-TYPE",
    );

    // 5. Unknown turbofish type argument -> E-TYPE
    rejects(
        r#"
fn phantom<T>() -> u64 { return 1; }
pub fn bad() -> u64 { return phantom::<Missing>(); }
"#,
        "E-TYPE",
    );
}
