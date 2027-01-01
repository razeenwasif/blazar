use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use blazar::testing::{TestOptions, TestVerdict};
use blazar::toolchain::{
    BuildOptions, build_binary, build_binary_with_enforcement, run_benches, run_tests_with_options,
};

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_dir(prefix: &str) -> PathBuf {
    let n = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "blazar_e4b_{prefix}_{}_{}",
        std::process::id(),
        n
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn refinement_types_full_fast_and_compiled_parity() {
    let dir = temp_dir("refine_parity");
    let src_path = dir.join("main.blz");
    let src = r#"
type Percent = u64 where self <= 100
type TempC = i32 where self >= -273 && self <= 1000
type NonEmptyString = String where self.len() > 0
type NonEmptyBytes = Bytes where !self.is_empty()
type NonEmptyVec = Vec<u64> where self.len() > 0

trait Describe {
    fn score(&self) -> u64;
}

impl Describe for Percent {
    fn score(&self) -> u64 {
        self.get() * 2
    }
}

pub fn add_pct(a: Percent, b: Percent) -> Option<Percent> {
    Percent::check(a.get() + b.get())
}

test "refinement check, const_new, methods, ord, map, and trait impl" {
    let p50: Percent = Percent::const_new(25 + 25);
    assert_eq(p50.get(), 50);
    assert_eq(p50.into_inner(), 50);
    assert_eq(p50.score(), 100);

    let p80: Percent = Percent::const_new(80);
    assert(p50 < p80);
    assert(p80 >= p50);
    assert(p50 != p80);

    match Percent::check(100) {
        Some(v) => { assert_eq(v.get(), 100); }
        None => { assert(false); }
    }
    assert(Percent::check(101).is_none());
    assert(add_pct(p50, p80).is_none());
    match add_pct(p50, Percent::const_new(30)) {
        Some(v) => { assert_eq(v.get(), 80); }
        None => { assert(false); }
    }

    // Signed negative refinement
    let t: TempC = TempC::const_new(-40);
    assert_eq(t.get(), -40);
    assert(TempC::check(-274).is_none());
    assert(TempC::check(-273).is_some());

    // String refinement
    let s: NonEmptyString = NonEmptyString::const_new(String::from("baryon"));
    assert_eq(s.len(), 6);
    assert(!s.is_empty());
    assert_eq(s.as_str(), "baryon");
    assert_eq(s.get(), String::from("baryon"));
    assert_eq(s.into_inner(), String::from("baryon"));
    assert(NonEmptyString::check(String::new()).is_none());

    // Bytes & Vec refinements
    let mut b: Bytes = Bytes::new();
    assert(NonEmptyBytes::check(b).is_none());
    let mut b2: Bytes = Bytes::new();
    b2.extend_str("hi");
    match NonEmptyBytes::check(b2) {
        Some(nb) => {
            assert_eq(nb.len(), 2);
            assert(!nb.is_empty());
        }
        None => { assert(false); }
    }

    let mut v: Vec<u64> = Vec::new();
    v.push(7);
    match NonEmptyVec::check(v) {
        Some(nv) => {
            assert_eq(nv.len(), 1);
            assert_eq(nv.into_inner().len(), 1);
        }
        None => { assert(false); }
    }

    // Ordered refinement as Map key
    let mut m: Map<Percent, u64> = Map::new();
    m.insert(p50, 500);
    assert_eq(m.get(p50).unwrap_or(0), 500);
}
"#;
    fs::write(&src_path, src).unwrap();

    // Verify emitted Rust lowers to zero-unsafe private-field newtype with `const fn const_new`.
    let rs = blazar::compile(src).expect("compile refinement types");
    assert!(rs.contains("struct Percent(u64);"), "expected newtype: {rs}");
    assert!(rs.contains("pub const fn const_new("), "expected const_new: {rs}");
    assert!(!rs.contains("unsafe "), "must remain #![forbid(unsafe_code)]");

    for fast in [true, false] {
        let rep = run_tests_with_options(
            &src_path,
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("run refinement tests");
        assert_eq!(rep.failed, 0, "fast={fast}: {rep:?}");
        assert_eq!(rep.crashed, 0, "fast={fast}: {rep:?}");
        assert_eq!(rep.passed, 1, "fast={fast}: {rep:?}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn refinement_compile_time_diagnostics_e_refine_001_and_002() {
    // 1. Out-of-range integer literal -> E-REFINE-001
    let err = blazar::compile(
        r#"
type Percent = u64 where self <= 100
pub fn main() {
    let _p: Percent = Percent::const_new(101);
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-001", "got: {err}");

    // 2. Folded arithmetic expression failing predicate -> E-REFINE-001
    let err = blazar::compile(
        r#"
type Percent = u64 where self <= 100
pub fn main() {
    let _p: Percent = Percent::const_new(60 + 41);
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-001", "got: {err}");

    // 3. Empty string literal failing NonEmptyString::const_new -> E-REFINE-001
    let err = blazar::compile(
        r#"
type NonEmptyString = String where self.len() > 0
pub fn main() {
    let _s: NonEmptyString = NonEmptyString::const_new(String::from(""));
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-001", "got: {err}");

    // 4. Non-constant runtime variable in const_new -> E-REFINE-001
    let err = blazar::compile(
        r#"
type Percent = u64 where self <= 100
pub fn wrap(x: u64) -> Percent {
    Percent::const_new(x)
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-001", "got: {err}");

    // 5. Direct struct literal construction blocked -> E-REFINE-002
    let err = blazar::compile(
        r#"
type Percent = u64 where self <= 100
pub fn forge() -> Percent {
    Percent { v: 200 }
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-002", "got: {err}");

    // 6. Borrowed &str base type rejected -> E-REFINE-002
    let err = blazar::compile(
        r#"
type BadStr = &str where self.len() > 0
pub fn main() {}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-002", "got: {err}");

    // 7. Non-bool predicate rejected -> E-REFINE-002
    let err = blazar::compile(
        r#"
type BadPred = u64 where self + 1
pub fn main() {}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-002", "got: {err}");

    // 8. Impure capability call in predicate rejected -> E-REFINE-002
    let err = blazar::compile(
        r#"
use std::fs;
type ExistingPath = String where std::fs::exists(self)
pub fn main() {}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-REFINE-002", "got: {err}");
}

#[test]
fn requires_and_ensures_contracts_fast_and_compiled_parity() {
    let dir = temp_dir("contracts");
    let src_path = dir.join("main.blz");
    let src = r#"
pub struct Counter {
    pub val: u64,
}

trait Inc {
    fn add_capped(&mut self, delta: u64) -> u64;
}

impl Inc for Counter {
    fn add_capped(&mut self, delta: u64) -> u64
        requires delta <= 100
        ensures self.val >= delta
        ensures result == self.val
    {
        self.val = self.val + delta;
        self.val
    }
}

pub fn clamp_pct(x: u64, hi: u64) -> u64
    requires hi <= 100
    ensures result <= hi
{
    if x > hi {
        return hi;
    }
    x
}

pub fn broken_post(x: u64, hi: u64) -> u64
    requires hi <= 100
    ensures result <= hi
{
    if x > hi {
        return hi + 1;
    }
    x
}

pub fn consume_and_check(s: String) -> u64
    requires !s.is_empty()
    ensures result == s.len()
{
    let moved: String = s;
    moved.len()
}

test "passing contracts on fn, early return, moved param, and impl mut method" {
    assert_eq(clamp_pct(150, 80), 80);
    assert_eq(clamp_pct(40, 80), 40);
    assert_eq(consume_and_check(String::from("hello")), 5);
    let mut c: Counter = Counter { val: 10 };
    assert_eq(c.add_capped(25), 35);
    assert_eq(c.val, 35);
}

test "precondition failure reports E-CONTRACT-001" {
    let _ = clamp_pct(10, 150);
}

test "postcondition failure on early return reports E-CONTRACT-001" {
    let _ = broken_post(90, 50);
}

test "impl method precondition failure reports E-CONTRACT-001" {
    let mut c: Counter = Counter { val: 0 };
    let _ = c.add_capped(200);
}
"#;
    fs::write(&src_path, src).unwrap();

    for fast in [true, false] {
        let rep = run_tests_with_options(
            &src_path,
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("run contract tests");
        assert_eq!(rep.passed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.failed, 3, "fast={fast}: {rep:?}");
        assert_eq!(rep.crashed, 0, "fast={fast}: {rep:?}");

        for t in &rep.tests {
            if t.name.contains("failure") {
                assert_eq!(t.verdict, TestVerdict::Failed, "fast={fast} test={}", t.name);
                let err = t.error.as_deref().unwrap_or("");
                assert!(
                    err.contains("E-CONTRACT-001"),
                    "expected E-CONTRACT-001 in `{}` (fast={fast}), got: {err}",
                    t.name
                );
            }
        }
    }

    // Static E-CONTRACT-002 checks
    let err = blazar::compile(
        r#"
pub fn bad_param(result: u64) -> u64
    ensures result > 0
{
    result
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-CONTRACT-002", "got: {err}");

    let err = blazar::compile(
        r#"
use std::fs;
pub fn impure_req(p: String) -> bool
    requires std::fs::exists(p)
{
    true
}
"#,
    )
    .unwrap_err();
    assert_eq!(err.code, "E-CONTRACT-002", "got: {err}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn contracts_stripped_in_release_unless_enforce_contracts_passed() {
    let dir = temp_dir("release_contracts");
    let src_path = dir.join("main.blz");
    fs::write(
        &src_path,
        r#"
pub fn guarded(x: u64) -> u64
    requires x < 10
{
    x + 1
}

pub fn main() {
    let v: u64 = guarded(99);
    println(v);
}
"#,
    )
    .unwrap();

    // 1. Plain --release strips contracts (zero overhead, exits 0).
    let rel_bin = dir.join("app_rel");
    let rep = build_binary(&BuildOptions {
        input: src_path.clone(),
        output: Some(rel_bin.clone()),
        target: None,
        release: true,
        fast_codegen: false,
        cache_dir: Some(dir.join("cache")),
    })
    .expect("build release");
    let out = Command::new(&rep.output_path).output().expect("run release");
    assert!(
        out.status.success(),
        "release build should strip contracts by default, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "100");

    // 2. --release + enforce_contracts=true catches the violation with E-CONTRACT-001.
    let enf_bin = dir.join("app_rel_enf");
    let rep2 = build_binary_with_enforcement(
        &BuildOptions {
            input: src_path.clone(),
            output: Some(enf_bin.clone()),
            target: None,
            release: true,
            fast_codegen: false,
            cache_dir: Some(dir.join("cache")),
        },
        true,
        false,
    )
    .expect("build release with enforce_contracts");
    let out2 = Command::new(&rep2.output_path)
        .output()
        .expect("run release enforced");
    assert!(!out2.status.success(), "enforced release build must fail");
    let stderr2 = String::from_utf8_lossy(&out2.stderr);
    assert!(
        stderr2.contains("E-CONTRACT-001"),
        "expected E-CONTRACT-001 in stderr, got: {stderr2}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn runtime_budget_full_fast_and_compiled_parity_and_bench_and_build() {
    let dir = temp_dir("budget_parity");
    let src_path = dir.join("main.blz");
    fs::write(
        &src_path,
        r#"
@budget(max_heap_allocs = 0, max_buffer_copies = 0)
pub fn zero_alloc_scan(b: Bytes) -> Option<u64>
    requires !b.is_empty()
    ensures result.is_some()
{
    b.find_byte(120, 0)
}

@budget(max_heap_allocs = 0)
pub fn exceeds_allocs() -> u64 {
    let mut v: Vec<u64> = Vec::new();
    v.push(1);
    v.push(2);
    if v.len() == 2 {
        return v.len();
    }
    0
}

@budget(max_buffer_copies = 1)
pub fn exceeds_copies() -> u64 {
    let mut s: String = String::new();
    s.push_str("first");
    s.push_str("second");
    s.len()
}

@budget(max_alloc_bytes = 8)
pub fn exceeds_bytes() -> u64 {
    let s: String = String::from("this string definitely exceeds eight bytes of heap allocation");
    s.len()
}

test "zero alloc scan passes even with non-Copy requires/ensures contract" {
    let mut b: Bytes = Bytes::new();
    b.extend_str("abcxdef");
    assert_eq(zero_alloc_scan(b).unwrap_or(99), 3);
}

test "exceeding max_heap_allocs on early return triggers E-BUDGET-001" {
    let _ = exceeds_allocs();
}

test "exceeding max_buffer_copies triggers E-BUDGET-001" {
    let _ = exceeds_copies();
}

test "exceeding max_alloc_bytes triggers E-BUDGET-001" {
    let _ = exceeds_bytes();
}

bench "zero_alloc_bench" {
    let mut b: Bytes = Bytes::new();
    b.extend_str("abcxdef");
    let _ = zero_alloc_scan(b);
}
"#,
    )
    .unwrap();

    for fast in [true, false] {
        let rep = run_tests_with_options(
            &src_path,
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("run budget tests");
        assert_eq!(rep.passed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.failed, 3, "fast={fast}: {rep:?}");
        assert_eq!(rep.crashed, 0, "fast={fast}: {rep:?}");

        for t in &rep.tests {
            if t.name.contains("exceeding") {
                assert_eq!(t.verdict, TestVerdict::Failed, "fast={fast} {}", t.name);
                let err = t.error.as_deref().unwrap_or("");
                assert!(
                    err.contains("E-BUDGET-001"),
                    "expected E-BUDGET-001 in `{}` (fast={fast}), got: {err}",
                    t.name
                );
            }
        }
    }

    // Passing bench runs cleanly in both --fast and --compiled.
    for fast in [true, false] {
        let bs = run_benches(&src_path, fast, Some("zero_alloc_bench"), Some(5))
            .expect("passing budget bench");
        assert_eq!(bs.len(), 1);
    }

    // Failing budget in `blazar bench` fails with E-BUDGET-001 in both modes!
    let bad_bench_path = dir.join("bad_bench.blz");
    fs::write(
        &bad_bench_path,
        r#"
@budget(max_buffer_copies = 0)
pub fn leaky_copy() -> u64 {
    let mut b: Bytes = Bytes::with_capacity(32);
    b.extend_str("boom");
    b.len()
}

bench "bad_budget" {
    let _ = leaky_copy();
}
"#,
    )
    .unwrap();
    for fast in [true, false] {
        let err = run_benches(&bad_bench_path, fast, None, Some(2)).unwrap_err();
        assert!(
            err.contains("E-BUDGET-001"),
            "expected E-BUDGET-001 from bench (fast={fast}), got: {err}"
        );
    }

    // `build --release` strips `@budget`, while `build --release --enforce-budgets` catches it!
    let bin_src = dir.join("budget_bin.blz");
    fs::write(
        &bin_src,
        r#"
@budget(max_buffer_copies = 0)
pub fn copy_once() -> u64 {
    let mut b: Bytes = Bytes::with_capacity(32);
    b.extend_str("hello");
    b.len()
}

pub fn main() {
    println(copy_once());
}
"#,
    )
    .unwrap();
    let rel_rep = build_binary(&BuildOptions {
        input: bin_src.clone(),
        output: Some(dir.join("budget_rel")),
        target: None,
        release: true,
        fast_codegen: false,
        cache_dir: Some(dir.join("cache")),
    })
    .expect("build release without budget enforcement");
    let rel_out = Command::new(&rel_rep.output_path).output().unwrap();
    assert!(rel_out.status.success(), "release should strip @budget");

    let enf_rep = build_binary_with_enforcement(
        &BuildOptions {
            input: bin_src.clone(),
            output: Some(dir.join("budget_enf")),
            target: None,
            release: true,
            fast_codegen: false,
            cache_dir: Some(dir.join("cache")),
        },
        false,
        true,
    )
    .expect("build release with enforce_budgets");
    let enf_out = Command::new(&enf_rep.output_path).output().unwrap();
    assert!(!enf_out.status.success(), "enforce_budgets build must fail");
    assert!(
        String::from_utf8_lossy(&enf_out.stderr).contains("E-BUDGET-001"),
        "stderr={}",
        String::from_utf8_lossy(&enf_out.stderr)
    );

    // Static E-BUDGET-002 diagnostics
    for bad in [
        "@budget()\npub fn f() {}\n",
        "@budget(unknown_key = 1)\npub fn f() {}\n",
        "@budget(max_heap_allocs = 0, max_heap_allocs = 1)\npub fn f() {}\n",
        "@budget(max_heap_allocs = \"zero\")\npub fn f() {}\n",
    ] {
        let err = blazar::compile(bad).unwrap_err();
        assert_eq!(err.code, "E-BUDGET-002", "source={bad:?} got={err}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn multi_module_refinements_query_early_cutoff_and_empty_caps() {
    let dir = temp_dir("mod_query_caps");
    fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"pure_mod\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("domain.blz"),
        r#"
pub type Percent = u64 where self <= 100

fn private_helper(x: u64) -> u64 {
    x + 1
}

@budget(max_heap_allocs = 0, max_buffer_copies = 0)
pub fn clamp(x: u64) -> Percent
    ensures result.get() <= 100
{
    let y: u64 = private_helper(x);
    if y > 100 {
        return Percent::const_new(100);
    }
    Percent::check(y).unwrap_or(Percent::const_new(100))
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("main.blz"),
        r#"
mod domain;
use domain::Percent;
use domain::clamp;

pub fn run_calc(x: u64) -> u64 {
    let p: Percent = clamp(x);
    p.get()
}

test "cross-module refinement and budget under caps = []" {
    assert_eq(run_calc(50), 51);
    assert_eq(run_calc(200), 100);
    let q: Percent = Percent::const_new(99);
    assert_eq(q.get(), 99);
}
"#,
    )
    .unwrap();
    let lock = blazar::generate_lockfile(&dir.join("blazar.toml")).expect("lockfile");
    fs::write(dir.join("blazar.lock"), lock).unwrap();

    // Passes strict caps vet with zero warnings/errors
    let vet_rep = blazar::vet::vet_path_with_options(
        &dir.join("blazar.toml"),
        blazar::vet::VetOptions { strict_caps: true },
    )
    .expect("vet pure_mod");
    assert!(vet_rep.is_empty(), "vet findings: {vet_rep:?}");

    // Passes tests in both --fast and --compiled
    for fast in [true, false] {
        let rep = run_tests_with_options(
            &dir.join("blazar.toml"),
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("multi-module tests");
        assert_eq!(rep.passed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.failed, 0, "fast={fast}: {rep:?}");
    }

    // QueryDb early cutoff: editing `private_helper` body in `domain.blz` does NOT re-check `main.blz`!
    // Remove lockfile first so `check_module` isn't forced to hash raw file bytes for lock verification.
    fs::remove_file(dir.join("blazar.lock")).unwrap();
    let mut db = blazar::query::QueryDb::new();
    let main_p = dir.join("main.blz");
    let dom_p = dir.join("domain.blz");
    assert!(db.check_module(&main_p).is_ok());
    let checks_before = db.stats().check_module_runs;

    let edited_dom = fs::read_to_string(&dom_p)
        .unwrap()
        .replace("x + 1", "x + 2");
    db.set_overlay(&dom_p, edited_dom);
    assert!(db.check_module(&main_p).is_ok());
    assert_eq!(
        db.stats().check_module_runs,
        checks_before,
        "private body edit in module with `pub type` + `@budget` + `ensures` must early-cut-off dependent check_module"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_h1_h3_transitive_purity_and_emit_budget_guard() {
    // H1: AtomicU64::sub / cas and transitive impure helpers (println, std::fs, &mut self trait)
    // must be rejected with E-CONTRACT-002 / E-REFINE-002.
    let bad_sub = r#"
pub fn f(a: AtomicU64) -> u64
    requires a.sub(1) > 0
{
    a.load()
}
"#;
    assert_eq!(blazar::compile(bad_sub).unwrap_err().code, "E-CONTRACT-002");

    let bad_cas = r#"
pub fn f(a: AtomicU64) -> u64
    requires a.cas(0, 1)
{
    a.load()
}
"#;
    assert_eq!(blazar::compile(bad_cas).unwrap_err().code, "E-CONTRACT-002");

    let bad_transitive_println = r#"
fn noisy(x: u64) -> bool {
    println(x);
    x > 0
}

pub fn f(x: u64) -> u64
    requires noisy(x)
{
    x
}
"#;
    assert_eq!(
        blazar::compile(bad_transitive_println).unwrap_err().code,
        "E-CONTRACT-002"
    );

    let bad_transitive_refine = r#"
use std::env;

fn reads_env(x: u64) -> bool {
    let _ = env::get("HOME");
    x > 0
}

pub type EnvPos = u64 where reads_env(self)
"#;
    assert_eq!(
        blazar::compile(bad_transitive_refine).unwrap_err().code,
        "E-REFINE-002"
    );

    let bad_trait_impure = r#"
trait Probe {
    fn check_ok(&self) -> bool;
}

pub struct Boxed {
    pub v: u64,
}

impl Probe for Boxed {
    fn check_ok(&self) -> bool {
        println(self.v);
        self.v > 0
    }
}

pub fn use_box(b: Boxed) -> u64
    requires b.check_ok()
{
    b.v
}
"#;
    assert_eq!(
        blazar::compile(bad_trait_impure).unwrap_err().code,
        "E-CONTRACT-002"
    );

    // Pure helper with local `let mut` computation IS allowed!
    let pure_helper = r#"
fn sum_to(n: u64) -> u64 {
    let mut acc: u64 = 0;
    for i in 0..n {
        acc += i;
    }
    acc
}

pub fn f(n: u64) -> u64
    requires sum_to(n) < 1000
{
    n
}
"#;
    assert!(blazar::compile(pure_helper).is_ok());

    // H3: `blazar emit --enforce-budgets` must error explicitly rather than silently skipping heap limits.
    let dir = temp_dir("emit_budget_err");
    let f = dir.join("m.blz");
    fs::write(&f, "pub fn main() {}\n").unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args(["emit", f.to_str().unwrap(), "--enforce-budgets"])
        .output()
        .expect("spawn blazar");
    assert!(!out.status.success(), "emit --enforce-budgets must fail");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--enforce-budgets"),
        "expected actionable error mentioning --enforce-budgets, got: {stderr}"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_h2_h4_alloc_parity_and_per_thread_budget_isolation() {
    let dir = temp_dir("h2_h4");
    let f = dir.join("parity.blz");
    fs::write(
        &f,
        r#"
@budget(max_heap_allocs = 0, max_buffer_copies = 0, max_alloc_bytes = 0)
pub fn empty_containers() -> u64 {
    let v: Vec<u64> = Vec::new();
    let b: Bytes = Bytes::new();
    let m: Map<u64, u64> = Map::new();
    v.len() + b.len() + m.len()
}

@budget(max_heap_allocs = 1, max_alloc_bytes = 8)
pub fn small_string() -> u64 {
    let s: String = String::from("abc");
    s.len()
}

@budget(max_buffer_copies = 0)
pub fn trim_copies(s: String) -> u64 {
    let t: String = s.trim();
    t.len()
}

@budget(max_heap_allocs = 0, max_buffer_copies = 0, max_alloc_bytes = 0)
pub fn pure_spin(n: u64) -> u64 {
    let mut acc: u64 = 0;
    for i in 0..n {
        acc = acc.wrapping_add(i);
    }
    acc
}

test "H2: empty Vec/Bytes/Map are zero-alloc in both modes" {
    assert_eq(empty_containers(), 0);
}

test "H2: String::from(\"abc\") fits within 8 bytes in both modes" {
    assert_eq(small_string(), 3);
}

test "H2: String::trim counts as a buffer copy in both modes" {
    let _ = trim_copies(String::from("  hi  "));
}

test "H4: parallel allocating worker does not pollute zero-alloc thread budget" {
    let done: AtomicU64 = AtomicU64::new(0);
    scope {
        spawn {
            for k in 0..200 {
                let mut b: Bytes = Bytes::new();
                b.extend_str("worker-heap-allocation-payload-1234567890");
                let _ = b.len() + k;
            }
            done.store(1);
        }
        let mut total: u64 = 0;
        for j in 0..200 {
            total = total.wrapping_add(pure_spin(200)).wrapping_add(j);
        }
        assert(total > 0);
    }
    assert_eq(done.load(), 1);
}
"#,
    )
    .unwrap();

    for fast in [true, false] {
        let rep = run_tests_with_options(
            &f,
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("run H2/H4 tests");
        assert_eq!(rep.passed, 3, "fast={fast}: {rep:?}");
        assert_eq!(rep.failed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.crashed, 0, "fast={fast}: {rep:?}");
        let trim_t = rep
            .tests
            .iter()
            .find(|t| t.name.contains("trim"))
            .expect("trim test");
        assert_eq!(trim_t.verdict, TestVerdict::Failed, "fast={fast}");
        assert!(
            trim_t
                .error
                .as_deref()
                .unwrap_or("")
                .contains("E-BUDGET-001"),
            "fast={fast}: {:?}",
            trim_t.error
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_h5_h6_m1_m2_m3_codegen_shadowing_cloning_and_mutator() {
    let dir = temp_dir("h5_m3");
    let f = dir.join("edge.blz");
    fs::write(
        &f,
        r#"
fn has_items(v: Vec<u64>) -> bool {
    v.len() > 0
}

fn non_empty_str(s: String) -> bool {
    s.len() > 0
}

pub type NonEmptyVec = Vec<u64> where has_items(self)
pub type NonEmptyS = String where non_empty_str(self)

trait Consumer {
    fn take_and_add(self, delta: u64) -> u64;
}

pub struct BoxNum {
    pub val: u64,
}

impl Consumer for BoxNum {
    fn take_and_add(self, delta: u64) -> u64
        ensures result == self.val + delta
    {
        self.val + delta
    }
}

pub fn no_braces(s: String) -> u64
    requires !s.contains("{")
    requires !s.contains("{x}")
{
    s.len()
}

pub fn shadowed_ensures(x: u64) -> Option<u64>
    ensures match result {
        Some(x) => x > 0,
        None => true,
    }
{
    if x == 0 {
        Some(1)
    } else {
        Some(x)
    }
}

pub fn by_val_vec_req(v: Vec<u64>) -> u64
    requires has_items(v)
    ensures result == v.len()
{
    v.len()
}

pub fn brace_contract(x: u64) -> u64
    requires if x > 0 { true } else { false }
{
    if x <= 10 {
        return x + 1;
    }
    x + 2
}

test "H5/H6/M1/M2/M3 compiled & fast parity" {
    // H5: braces in contract string literal
    assert_eq(no_braces(String::from("clean")), 5);

    // H6: consume self in ensures
    let b: BoxNum = BoxNum { val: 40 };
    assert_eq(b.take_and_add(2), 42);

    // M1: match binding `x` shadows param `x = 0` in ensures
    assert_eq(shadowed_ensures(0).unwrap_or(0), 1);

    // M2: by-value Vec/String in requires/ensures/refinement predicate
    let mut v: Vec<u64> = Vec::new();
    v.push(7);
    assert_eq(by_val_vec_req(v), 1);
    let mut v2: Vec<u64> = Vec::new();
    v2.push(9);
    assert(NonEmptyVec::check(v2).is_some());
    assert(NonEmptyS::check(String::from("ok")).is_some());

    // M3: brace-bearing contract
    assert_eq(brace_contract(5), 6);
    assert_eq(brace_contract(10), 11);
    assert_eq(brace_contract(11), 13);
}

test "H5: braces in failing contract message format cleanly" {
    let _ = no_braces(String::from("{bad}"));
}
"#,
    )
    .unwrap();

    for fast in [true, false] {
        let rep = run_tests_with_options(
            &f,
            &TestOptions {
                fast,
                ..TestOptions::default()
            },
        )
        .expect("run H5/H6/M1/M2/M3 tests");
        assert_eq!(rep.passed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.failed, 1, "fast={fast}: {rep:?}");
        assert_eq!(rep.crashed, 0, "fast={fast}: {rep:?}");
        let fail_t = rep
            .tests
            .iter()
            .find(|t| t.name.contains("braces in failing"))
            .unwrap();
        let err = fail_t.error.as_deref().unwrap_or("");
        assert!(err.contains("E-CONTRACT-001"), "fast={fast}: {err}");
        assert!(err.contains("{"), "fast={fast}: {err}");
    }

    // M3: `discover_mutant_sites` must NOT treat `{` inside `requires if ... { ... }` as fn body!
    let src = fs::read_to_string(&f).unwrap();
    let sites = blazar::testing::discover_mutant_sites("edge.blz", &src, 64);
    let brace_fn_line = src
        .lines()
        .position(|l| l.contains("pub fn brace_contract"))
        .unwrap()
        + 1;
    let body_cmp_line = src
        .lines()
        .position(|l| l.contains("if x <= 10"))
        .unwrap()
        + 1;
    assert!(
        sites.iter().all(|s| s.line != brace_fn_line + 1),
        "must not mutate `requires` clause line {}: {sites:?}",
        brace_fn_line + 1
    );
    assert!(
        sites.iter().any(|s| s.line == body_cmp_line && s.original == "<="),
        "expected mutation site inside brace_contract body at line {body_cmp_line}: {sites:?}"
    );

    // M3 + Low: `QueryDb::check_module` parses brace-bearing contract cleanly
    let mut db = blazar::query::QueryDb::new();
    assert!(db.check_module(&f).is_ok());

    let _ = fs::remove_dir_all(&dir);
}

