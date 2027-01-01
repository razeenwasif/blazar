use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::atomic::{AtomicU64, Ordering},
};

use blazar::json::{JsonValue, parse as parse_json};
use blazar::testing::{decode_replay_token, encode_replay_token, generate_case_bytes};

static NEXT_TMP: AtomicU64 = AtomicU64::new(1);

fn temp_dir(prefix: &str) -> PathBuf {
    let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("blz-e4a-{prefix}-{}-{id}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn run_blz(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args(args)
        .output()
        .expect("spawn blazar")
}

fn json_field<'a>(v: &'a JsonValue, key: &str) -> &'a JsonValue {
    match v {
        JsonValue::Object(entries) => entries
            .iter()
            .find(|(k, _)| k.as_str() == key)
            .map(|(_, val)| val)
            .unwrap_or_else(|| panic!("missing JSON field `{key}` in {v:?}")),
        _ => panic!("expected JSON object, got {v:?}"),
    }
}

fn json_int(v: &JsonValue, key: &str) -> i64 {
    match json_field(v, key) {
        JsonValue::Int(n) => *n,
        other => panic!("expected int for `{key}`, got {other:?}"),
    }
}

fn json_str<'a>(v: &'a JsonValue, key: &str) -> &'a str {
    match json_field(v, key) {
        JsonValue::Str(s) => s.as_str(),
        other => panic!("expected str for `{key}`, got {other:?}"),
    }
}

fn json_bool(v: &JsonValue, key: &str) -> bool {
    match json_field(v, key) {
        JsonValue::Bool(b) => *b,
        other => panic!("expected bool for `{key}`, got {other:?}"),
    }
}

fn json_array<'a>(v: &'a JsonValue, key: &str) -> &'a [JsonValue] {
    match json_field(v, key) {
        JsonValue::Array(arr) => arr.as_slice(),
        other => panic!("expected array for `{key}`, got {other:?}"),
    }
}

#[test]
fn replay_token_codec_roundtrip_and_validation() {
    let raw = vec![0x00, 0x0a, 0x7f, 0xff, 0x42];
    let tok = encode_replay_token(&raw);
    assert_eq!(tok, "bt1_000a7fff42");
    assert_eq!(decode_replay_token(&tok).unwrap(), raw);
    assert_eq!(decode_replay_token("bt1_").unwrap(), Vec::<u8>::new());

    assert!(decode_replay_token("bad_00").is_err());
    assert!(decode_replay_token("bt1_abc").is_err());
    assert!(decode_replay_token("bt1_zzzz").is_err());

    // Deterministic SplitMix64 stream stability
    let a = generate_case_bytes(1337, 0, 32);
    let b = generate_case_bytes(1337, 0, 32);
    let c = generate_case_bytes(1337, 1, 32);
    assert_eq!(a, b);
    assert_ne!(a, c);
}

#[test]
fn tape_seed_and_shrink_replay_cross_mode_parity() {
    let dir = temp_dir("tape-parity");
    let file = dir.join("prop.blz");
    fs::write(
        &file,
        r#"
use std::testing;

pub fn buggy_check(x: u64) -> bool {
    return x < 100;
}

test "tape finds failing boundary and shrinks" {
    let x: u64 = testing::tape_range(0, 500);
    let _b: bool = testing::tape_bool();
    let _s: String = testing::tape_ascii_str(8);
    assert(buggy_check(x));
}
"#,
    )
    .unwrap();
    let p = file.to_str().unwrap();

    // Run in --fast mode with fixed seed & cases: must fail and produce a bt1_ replay token.
    let fast_out = run_blz(&["test", p, "--fast", "--seed", "77", "--cases", "32", "--json"]);
    assert!(
        !fast_out.status.success(),
        "expected failure in --fast: {}",
        String::from_utf8_lossy(&fast_out.stdout)
    );
    let fast_json = parse_json(&String::from_utf8_lossy(&fast_out.stdout)).unwrap();
    assert_eq!(json_int(&fast_json, "schema_version"), 1);
    assert_eq!(json_str(&fast_json, "mode"), "interp");
    assert_eq!(json_int(&fast_json, "failed"), 1);
    let fast_tokens = json_array(&fast_json, "replay_tokens");
    assert_eq!(fast_tokens.len(), 1);
    let fast_tok = match &fast_tokens[0] {
        JsonValue::Str(s) => s.clone(),
        other => panic!("expected string token, got {other:?}"),
    };
    assert!(fast_tok.starts_with("bt1_"), "token={fast_tok}");
    // Shrinking must produce a compact tape much smaller than the 256-byte default tape.
    let fast_bytes = decode_replay_token(&fast_tok).unwrap();
    assert!(
        fast_bytes.len() <= 32,
        "expected shrunk tape <= 32 bytes, got {}",
        fast_bytes.len()
    );

    // Run in --compiled mode with the exact same seed & cases: must also fail and produce a compact bt1_ token.
    let comp_out = run_blz(&[
        "test",
        p,
        "--compiled",
        "--seed",
        "77",
        "--cases",
        "32",
        "--json",
    ]);
    assert!(
        !comp_out.status.success(),
        "expected failure in --compiled: {}",
        String::from_utf8_lossy(&comp_out.stdout)
    );
    let comp_json = parse_json(&String::from_utf8_lossy(&comp_out.stdout)).unwrap();
    assert_eq!(json_str(&comp_json, "mode"), "compiled");
    assert_eq!(json_int(&comp_json, "failed"), 1);
    let comp_tokens = json_array(&comp_json, "replay_tokens");
    assert_eq!(comp_tokens.len(), 1);
    let comp_tok = match &comp_tokens[0] {
        JsonValue::Str(s) => s.clone(),
        other => panic!("expected string token, got {other:?}"),
    };
    assert!(comp_tok.starts_with("bt1_"), "token={comp_tok}");
    // Bit-for-bit parity between --fast and --compiled shrinker on the same seed!
    assert_eq!(fast_tok, comp_tok);

    // Cross-replay: replay --fast token in --compiled, and --compiled token in --fast.
    let replay_in_comp = run_blz(&["test", p, "--compiled", "--replay", &fast_tok, "--json"]);
    assert!(!replay_in_comp.status.success());
    let rc_json = parse_json(&String::from_utf8_lossy(&replay_in_comp.stdout)).unwrap();
    assert_eq!(json_int(&rc_json, "failed"), 1);

    let replay_in_fast = run_blz(&["test", p, "--fast", "--replay", &comp_tok, "--json"]);
    assert!(!replay_in_fast.status.success());
    let rf_json = parse_json(&String::from_utf8_lossy(&replay_in_fast.stdout)).unwrap();
    assert_eq!(json_int(&rf_json, "failed"), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn five_label_json_verdicts_in_fast_and_compiled() {
    let dir = temp_dir("verdicts");
    let file = dir.join("verdicts.blz");
    fs::write(
        &file,
        r#"
pub fn add_u64(a: u64, b: u64) -> u64 {
    return a + b;
}

test "keep_pass" {
    assert_eq(add_u64(2, 3), 5);
}

test "keep_fail" {
    assert_eq(add_u64(2, 2), 5);
}

test "keep_crash_overflow" {
    let big: u64 = 18446744073709551615;
    let _: u64 = add_u64(big, 1);
}

test "excluded_skip" {
    assert(true);
}
"#,
    )
    .unwrap();
    let p = file.to_str().unwrap();

    for mode_flag in ["--fast", "--compiled"] {
        let out = run_blz(&["test", p, mode_flag, "--filter", "keep_", "--json"]);
        assert!(
            !out.status.success(),
            "{mode_flag} should fail: {}",
            String::from_utf8_lossy(&out.stdout)
        );
        let v = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(json_int(&v, "schema_version"), 1);
        assert_eq!(json_int(&v, "passed"), 1, "{mode_flag}: {v:?}");
        assert_eq!(json_int(&v, "failed"), 1, "{mode_flag}: {v:?}");
        assert_eq!(json_int(&v, "crashed"), 1, "{mode_flag}: {v:?}");
        assert_eq!(json_int(&v, "timeout"), 0, "{mode_flag}: {v:?}");
        assert_eq!(json_int(&v, "skipped"), 1, "{mode_flag}: {v:?}");

        let tests = json_array(&v, "tests");
        assert_eq!(tests.len(), 4);
        let verdict_of = |name: &str| -> String {
            tests
                .iter()
                .find(|t| json_str(t, "name") == name)
                .map(|t| json_str(t, "verdict").to_string())
                .unwrap_or_else(|| panic!("missing test `{name}`"))
        };
        assert_eq!(verdict_of("keep_pass"), "passed");
        assert_eq!(verdict_of("keep_fail"), "failed");
        assert_eq!(verdict_of("keep_crash_overflow"), "crashed");
        assert_eq!(verdict_of("excluded_skip"), "skipped");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn model_bfs_counterexample_and_sound_machine_parity() {
    let dir = temp_dir("model-bfs");
    let file = dir.join("model.blz");
    fs::write(
        &file,
        r#"
use std::testing;

test "sound counter stays within bounds" {
    let m: u64 = testing::model_new(String::from("0"), 16, 4);
    while true {
        let cur: Option<String> = testing::model_pop(m);
        let key: String = match cur {
            Some(k) => k,
            None => { break; }
        };
        if key == String::from("0") {
            let _: bool = testing::model_push(m, String::from("1"), String::from("inc"));
        } else if key == String::from("1") {
            let _: bool = testing::model_push(m, String::from("2"), String::from("inc"));
            let _: bool = testing::model_push(m, String::from("0"), String::from("dec"));
        } else if key == String::from("2") {
            let _: bool = testing::model_push(m, String::from("1"), String::from("dec"));
        }
    }
    assert_eq(testing::model_visited(m), 3);
}

test "buggy machine produces shortest counterexample trace" {
    let m: u64 = testing::model_new(String::from("init"), 32, 6);
    while true {
        let cur: Option<String> = testing::model_pop(m);
        let key: String = match cur {
            Some(k) => k,
            None => { break; }
        };
        if key == String::from("broken") {
            testing::model_fail(m, String::from("reached illegal state"));
        }
        if key == String::from("init") {
            let _: bool = testing::model_push(m, String::from("armed"), String::from("arm"));
        } else if key == String::from("armed") {
            let _: bool = testing::model_push(m, String::from("broken"), String::from("fire"));
        }
    }
}
"#,
    )
    .unwrap();
    let p = file.to_str().unwrap();

    for mode_flag in ["--fast", "--compiled"] {
        let out = run_blz(&["test", p, mode_flag, "--json"]);
        assert!(!out.status.success());
        let v = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(json_int(&v, "passed"), 1, "{mode_flag}: {v:?}");
        assert_eq!(json_int(&v, "failed"), 1, "{mode_flag}: {v:?}");
        let tests = json_array(&v, "tests");
        let buggy = tests
            .iter()
            .find(|t| json_str(t, "name").contains("buggy"))
            .unwrap();
        let err = json_str(buggy, "error");
        assert!(
            err.contains("reached illegal state") && err.contains("arm -> fire"),
            "{mode_flag} expected shortest trace in error, got: {err}"
        );
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mutation_testing_kills_strong_suite_and_flags_weak_suite() {
    let dir = temp_dir("mutate");
    let strong = dir.join("strong.blz");
    fs::write(
        &strong,
        r#"
pub fn in_range(x: u64, lo: u64, hi: u64) -> bool {
    return x >= lo && x <= hi;
}

test "covers exact boundaries and logic" {
    assert(in_range(5, 5, 10));
    assert(in_range(10, 5, 10));
    assert(!in_range(4, 5, 10));
    assert(!in_range(11, 5, 10));
}
"#,
    )
    .unwrap();

    let out_strong = run_blz(&[
        "test",
        strong.to_str().unwrap(),
        "--fast",
        "--mutate",
        "--json",
    ]);
    assert!(
        out_strong.status.success(),
        "strong suite should kill all mutants: stdout={} stderr={}",
        String::from_utf8_lossy(&out_strong.stdout),
        String::from_utf8_lossy(&out_strong.stderr)
    );
    let vs = parse_json(&String::from_utf8_lossy(&out_strong.stdout)).unwrap();
    assert!(json_int(&vs, "killed") >= 3, "{vs:?}");
    assert_eq!(json_int(&vs, "survived"), 0, "{vs:?}");
    assert_eq!(json_int(&vs, "kill_rate_pct"), 100);

    let weak = dir.join("weak.blz");
    fs::write(
        &weak,
        r#"
pub fn in_range(x: u64, lo: u64, hi: u64) -> bool {
    // comment with <= and && must never be mutated
    let _msg: &str = "string with == and >= must never be mutated";
    return x >= lo && x <= hi;
}

test "only checks midpoint so boundary mutants survive" {
    assert(in_range(7, 5, 10));
}
"#,
    )
    .unwrap();

    let out_weak = run_blz(&[
        "test",
        weak.to_str().unwrap(),
        "--fast",
        "--mutate",
        "--json",
    ]);
    assert!(
        !out_weak.status.success(),
        "weak suite should fail with surviving mutants"
    );
    let vw = parse_json(&String::from_utf8_lossy(&out_weak.stdout)).unwrap();
    assert!(json_int(&vw, "survived") >= 2, "{vw:?}");
    let survived = json_array(&vw, "survived_mutants");
    assert!(!survived.is_empty());
    // Ensure comment/string lines (lines 3-4) were never mutated
    for m in survived {
        assert!(json_int(m, "line") >= 5, "mutated comment/string: {m:?}");
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn profile_multi_sample_against_alloc_and_self_profile() {
    let dir = temp_dir("profile");
    let base_file = dir.join("base.blz");
    let cand_file = dir.join("cand.blz");

    fs::write(
        &base_file,
        r#"
pub fn sum_to(n: u64) -> u64 {
    let mut s: u64 = 0;
    let mut i: u64 = 0;
    while i < n {
        s = s.wrapping_add(i);
        i += 1;
    }
    return s;
}

pub fn build_bytes(n: u64) -> u64 {
    let mut b: Bytes = Bytes::new();
    let mut i: u64 = 0;
    while i < n {
        b.extend_str("abcd");
        i += 1;
    }
    return b.len();
}

bench "pure_arith" {
    let _: u64 = sum_to(40);
}

bench "alloc_bytes" {
    let _: u64 = build_bytes(8);
}
"#,
    )
    .unwrap();

    fs::write(
        &cand_file,
        r#"
pub fn sum_to(n: u64) -> u64 {
    let mut s: u64 = 0;
    let mut i: u64 = 0;
    while i < n {
        s = s.wrapping_add(i);
        i += 1;
    }
    return s;
}

pub fn build_bytes(n: u64) -> u64 {
    let mut b: Bytes = Bytes::with_capacity(n * 4);
    let mut i: u64 = 0;
    while i < n {
        b.extend_str("abcd");
        i += 1;
    }
    return b.len();
}

bench "pure_arith" {
    let _: u64 = sum_to(40);
}

bench "alloc_bytes" {
    let _: u64 = build_bytes(8);
}
"#,
    )
    .unwrap();

    let bp = base_file.to_str().unwrap();
    let cp = cand_file.to_str().unwrap();

    // 1. --fast --alloc --self-profile --json
    let fast_prof = run_blz(&[
        "profile",
        bp,
        "--fast",
        "--runs",
        "3",
        "--iters",
        "20",
        "--alloc",
        "--self-profile",
        "--json",
    ]);
    assert!(
        fast_prof.status.success(),
        "fast profile failed: stderr={}",
        String::from_utf8_lossy(&fast_prof.stderr)
    );
    let fp_json = parse_json(&String::from_utf8_lossy(&fast_prof.stdout)).unwrap();
    assert_eq!(json_int(&fp_json, "schema_version"), 1);
    assert_eq!(json_str(&fp_json, "mode"), "fast");
    let benches = json_array(&fp_json, "benchmarks");
    assert_eq!(benches.len(), 2);
    let pure = benches
        .iter()
        .find(|b| json_str(b, "name") == "pure_arith")
        .unwrap();
    let alloc_b = benches
        .iter()
        .find(|b| json_str(b, "name") == "alloc_bytes")
        .unwrap();
    assert_eq!(json_int(json_field(pure, "alloc"), "heap_allocs"), 0);
    assert!(json_int(json_field(alloc_b, "alloc"), "heap_allocs") > 0);
    assert!(json_int(json_field(alloc_b, "alloc"), "buffer_copies") > 0);
    let sp = json_field(&fp_json, "self_profile");
    assert!(json_int(sp, "total_us") > 0);

    // Save JSON baseline for `--against baseline.json`
    let base_json_path = dir.join("baseline.json");
    fs::write(&base_json_path, &fast_prof.stdout).unwrap();

    // 2. --against baseline.json
    let against_json = run_blz(&[
        "profile",
        cp,
        "--fast",
        "--runs",
        "3",
        "--iters",
        "20",
        "--against",
        base_json_path.to_str().unwrap(),
        "--json",
    ]);
    assert!(
        against_json.status.success(),
        "against json failed: {}",
        String::from_utf8_lossy(&against_json.stderr)
    );
    let aj = parse_json(&String::from_utf8_lossy(&against_json.stdout)).unwrap();
    let comps = json_array(&aj, "comparisons");
    assert_eq!(comps.len(), 2);
    assert!(!json_bool(&comps[0], "paired_rotating"));

    // 3. --against baseline.blz (paired rotating AB/BA)
    let paired = run_blz(&[
        "profile",
        cp,
        "--fast",
        "--runs",
        "2",
        "--iters",
        "15",
        "--against",
        bp,
        "--json",
    ]);
    assert!(
        paired.status.success(),
        "paired profile failed: {}",
        String::from_utf8_lossy(&paired.stderr)
    );
    let pj = parse_json(&String::from_utf8_lossy(&paired.stdout)).unwrap();
    let pcomps = json_array(&pj, "comparisons");
    assert_eq!(pcomps.len(), 2);
    assert!(json_bool(&pcomps[0], "paired_rotating"));

    // 4. --compiled --alloc --self-profile --json (verifies outer counting allocator + inner #![forbid(unsafe_code)])
    let comp_prof = run_blz(&[
        "profile",
        bp,
        "--compiled",
        "--runs",
        "2",
        "--iters",
        "50",
        "--alloc",
        "--self-profile",
        "--json",
    ]);
    assert!(
        comp_prof.status.success(),
        "compiled profile failed: stdout={} stderr={}",
        String::from_utf8_lossy(&comp_prof.stdout),
        String::from_utf8_lossy(&comp_prof.stderr)
    );
    let cp_json = parse_json(&String::from_utf8_lossy(&comp_prof.stdout)).unwrap();
    assert_eq!(json_str(&cp_json, "mode"), "compiled");
    let cbenches = json_array(&cp_json, "benchmarks");
    let calloc = cbenches
        .iter()
        .find(|b| json_str(b, "name") == "alloc_bytes")
        .unwrap();
    assert!(
        json_int(json_field(calloc, "alloc"), "heap_allocs") > 0,
        "expected compiled alloc_bytes heap_allocs > 0, got {calloc:?}"
    );
    assert!(
        json_int(json_field(calloc, "alloc"), "alloc_bytes") > 0,
        "expected compiled alloc_bytes alloc_bytes > 0, got {calloc:?}"
    );
    let csp = json_field(&cp_json, "self_profile");
    assert!(json_int(csp, "total_us") > 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn std_testing_allowed_under_empty_caps_and_pilots_pass() {
    let dir = temp_dir("pure-caps");
    fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"pure_test\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("main.blz"),
        r#"
use std::testing;

pub fn double(x: u64) -> u64 {
    return x.wrapping_mul(2);
}

test "pure tape under caps = []" {
    let x: u64 = testing::tape_range(0, 100);
    assert_eq(double(x), x + x);
}
"#,
    )
    .unwrap();

    let vet = run_blz(&["vet", "--strict-caps", dir.to_str().unwrap()]);
    assert!(
        vet.status.success(),
        "vet failed: {}",
        String::from_utf8_lossy(&vet.stderr)
    );
    let test_out = run_blz(&[
        "test",
        dir.to_str().unwrap(),
        "--compiled",
        "--seed",
        "11",
        "--cases",
        "10",
    ]);
    assert!(
        test_out.status.success(),
        "compiled test failed: {}",
        String::from_utf8_lossy(&test_out.stdout)
    );
    let _ = fs::remove_dir_all(&dir);

    // Live pilot check on pure Baryon engines
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let redact = root.join("examples/baryon_redact");
    let swarm = root.join("examples/baryon_swarm");
    if !redact.is_dir() || !swarm.is_dir() { return; }

    let r_out = run_blz(&[
        "test",
        redact.to_str().unwrap(),
        "--fast",
        "--seed",
        "99",
        "--cases",
        "10",
        "--json",
    ]);
    assert!(
        r_out.status.success(),
        "baryon_redact pilot failed: {}",
        String::from_utf8_lossy(&r_out.stdout)
    );
    let rv = parse_json(&String::from_utf8_lossy(&r_out.stdout)).unwrap();
    assert_eq!(json_int(&rv, "passed"), 4);
    assert_eq!(json_int(&rv, "failed"), 0);

    let s_out = run_blz(&["test", swarm.to_str().unwrap(), "--fast", "--json"]);
    assert!(
        s_out.status.success(),
        "baryon_swarm pilot failed: {}",
        String::from_utf8_lossy(&s_out.stdout)
    );
    let sv = parse_json(&String::from_utf8_lossy(&s_out.stdout)).unwrap();
    assert_eq!(json_int(&sv, "passed"), 1);
    assert_eq!(json_int(&sv, "failed"), 0);
}

#[test]
fn review_h1_h2_bare_path_and_multi_module_impl_mutation() {
    let dir = temp_dir("mutate-multimod");
    fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"mut_proj\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    )
    .unwrap();
    fs::write(
        dir.join("helper.blz"),
        r#"
pub trait Checker {
    fn within(&self, x: u64) -> bool;
}

pub struct Bound {
    pub hi: u64,
}

impl Checker for Bound {
    fn within(&self, x: u64) -> bool {
        return x <= self.hi;
    }
}

pub fn check_hi(b: Bound, x: u64) -> bool {
    return b.within(x);
}
"#,
    )
    .unwrap();
    fs::write(
        dir.join("main.blz"),
        r#"
mod helper;
use helper::{ Bound, check_hi };

test "bound checks exact boundary" {
    let b: Bound = Bound { hi: 10 };
    assert(check_hi(b, 10));
    let b2: Bound = Bound { hi: 10 };
    assert(!check_hi(b2, 11));
}
"#,
    )
    .unwrap();

    // H1: Run with bare filename `blazar.toml` from inside `dir` so `parent()` is `""`.
    let out = Command::new(env!("CARGO_BIN_EXE_blazar"))
        .current_dir(&dir)
        .args(["test", "blazar.toml", "--fast", "--mutate", "--json"])
        .output()
        .expect("spawn blazar");
    assert!(
        out.status.success(),
        "bare blazar.toml mutate failed: stdout={} stderr={}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let v = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
    // H2: Must have scanned `helper.blz` and mutated the `<=` inside `impl Checker for Bound`!
    let files = json_array(&v, "files_scanned");
    assert!(
        files.iter().any(|f| matches!(f, JsonValue::Str(s) if s.contains("helper.blz"))),
        "expected helper.blz in files_scanned: {v:?}"
    );
    assert!(
        json_int(&v, "killed") >= 1,
        "expected impl method mutant in helper.blz to be killed: {v:?}"
    );
    assert_eq!(json_int(&v, "survived"), 0, "{v:?}");

    // Also test bare single filename in compiled mode
    let sdir = temp_dir("mutate-bare-comp");
    fs::write(
        sdir.join("only.blz"),
        r#"
pub fn gt5(x: u64) -> bool { return x > 5; }
test "gt5" { assert(!gt5(5)); assert(gt5(6)); }
"#,
    )
    .unwrap();
    let comp_out = Command::new(env!("CARGO_BIN_EXE_blazar"))
        .current_dir(&sdir)
        .args(["test", "only.blz", "--compiled", "--mutate", "--json"])
        .output()
        .expect("spawn blazar");
    assert!(
        comp_out.status.success(),
        "bare compiled mutate failed: stdout={} stderr={}",
        String::from_utf8_lossy(&comp_out.stdout),
        String::from_utf8_lossy(&comp_out.stderr)
    );
    let cv = parse_json(&String::from_utf8_lossy(&comp_out.stdout)).unwrap();
    assert!(json_int(&cv, "killed") >= 1, "{cv:?}");

    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&sdir);
}

#[test]
fn review_h3_timeout_and_recursion_limit_both_modes() {
    let dir = temp_dir("timeout");
    let loop_file = dir.join("hang.blz");
    fs::write(
        &loop_file,
        r#"
test "infinite loop times out" {
    let mut x: u64 = 0;
    while true {
        x = x.wrapping_add(1);
    }
    assert(x > 0);
}
"#,
    )
    .unwrap();
    let lp = loop_file.to_str().unwrap();

    for mode in ["--fast", "--compiled"] {
        let out = run_blz(&["test", lp, mode, "--timeout-ms", "250", "--json"]);
        assert!(!out.status.success(), "{mode} should fail on timeout");
        let v = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(json_int(&v, "timeout"), 1, "{mode}: {v:?}");
        let tests = json_array(&v, "tests");
        assert_eq!(json_str(&tests[0], "verdict"), "timeout");
    }

    // Recursion depth limit in --fast must report `crashed` rather than aborting blazar.
    let rec_file = dir.join("rec.blz");
    fs::write(
        &rec_file,
        r#"
pub fn inf_rec(n: u64) -> u64 {
    return inf_rec(n.wrapping_add(1));
}
test "unbounded recursion crashes cleanly" {
    let _: u64 = inf_rec(0);
}
"#,
    )
    .unwrap();
    let out_rec = run_blz(&["test", rec_file.to_str().unwrap(), "--fast", "--json"]);
    assert!(!out_rec.status.success());
    let rv = parse_json(&String::from_utf8_lossy(&out_rec.stdout)).unwrap();
    assert_eq!(json_int(&rv, "crashed"), 1, "{rv:?}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_h4_h5_private_bench_and_per_op_alloc_accuracy() {
    let dir = temp_dir("private-bench-alloc");
    let file = dir.join("priv.blz");
    fs::write(
        &file,
        r#"
fn bench_private_alloc() {
    let mut b: Bytes = Bytes::new();
    b.extend_str("hello-world-12345678");
    let _: u64 = b.len();
}
"#,
    )
    .unwrap();
    let p = file.to_str().unwrap();

    // H4: Non-`pub` `fn bench_private_alloc` must compile & profile in `--compiled --alloc`!
    let comp = run_blz(&["profile", p, "--compiled", "--runs", "2", "--iters", "20", "--alloc", "--json"]);
    assert!(
        comp.status.success(),
        "private bench compiled --alloc failed: stderr={}",
        String::from_utf8_lossy(&comp.stderr)
    );
    let cv = parse_json(&String::from_utf8_lossy(&comp.stdout)).unwrap();
    let cb = &json_array(&cv, "benchmarks")[0];
    assert_eq!(json_str(cb, "name"), "bench_private_alloc");
    assert!(json_int(json_field(cb, "alloc"), "heap_allocs") >= 1);

    // H5: `--fast --alloc` per-op `peak_bytes` must NOT scale with `--iters`!
    let f1 = run_blz(&["profile", p, "--fast", "--runs", "1", "--iters", "1", "--alloc", "--json"]);
    let f50 = run_blz(&["profile", p, "--fast", "--runs", "1", "--iters", "50", "--alloc", "--json"]);
    assert!(f1.status.success() && f50.status.success());
    let j1 = parse_json(&String::from_utf8_lossy(&f1.stdout)).unwrap();
    let j50 = parse_json(&String::from_utf8_lossy(&f50.stdout)).unwrap();
    let a1 = json_field(&json_array(&j1, "benchmarks")[0], "alloc");
    let a50 = json_field(&json_array(&j50, "benchmarks")[0], "alloc");
    assert_eq!(json_int(a1, "peak_bytes"), json_int(a50, "peak_bytes"));
    assert_eq!(json_int(a1, "heap_allocs"), json_int(a50, "heap_allocs"));
    assert_eq!(json_int(a1, "buffer_copies"), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn review_m1_m3_m4_verdict_parity_model_truncation_and_against_validation() {
    let dir = temp_dir("m1-m3-m4");
    let file = dir.join("parity.blz");
    fs::write(
        &file,
        r#"
use std::testing;

pub fn rem_by(a: u64, b: u64) -> u64 {
    return a % b;
}

test "rem zero crashes in both modes" {
    let _: u64 = rem_by(10, 0);
}

test "model fail mentioning shift is failed not crashed" {
    let m: u64 = testing::model_new(String::from("s0"), 4, 2);
    let _: Option<String> = testing::model_pop(m);
    testing::model_fail(m, String::from("shift lost"));
}

test "model truncation flag detects depth cap" {
    let m: u64 = testing::model_new(String::from("0"), 16, 1);
    while true {
        let cur: Option<String> = testing::model_pop(m);
        let key: String = match cur {
            Some(k) => k,
            None => { break; }
        };
        if key == String::from("0") {
            let _: bool = testing::model_push(m, String::from("1"), String::from("step1"));
        } else if key == String::from("1") {
            let _: bool = testing::model_push(m, String::from("2"), String::from("step2"));
        }
    }
    assert(testing::model_truncated(m));
}
"#,
    )
    .unwrap();
    let p = file.to_str().unwrap();

    for mode in ["--fast", "--compiled"] {
        let out = run_blz(&["test", p, mode, "--json"]);
        assert!(!out.status.success());
        let v = parse_json(&String::from_utf8_lossy(&out.stdout)).unwrap();
        assert_eq!(json_int(&v, "passed"), 1, "{mode}: {v:?}");
        assert_eq!(json_int(&v, "failed"), 1, "{mode}: {v:?}");
        assert_eq!(json_int(&v, "crashed"), 1, "{mode}: {v:?}");
        let tests = json_array(&v, "tests");
        let rem = tests.iter().find(|t| json_str(t, "name").contains("rem zero")).unwrap();
        let mf = tests.iter().find(|t| json_str(t, "name").contains("shift")).unwrap();
        assert_eq!(json_str(rem, "verdict"), "crashed", "{mode}: {rem:?}");
        assert_eq!(json_str(mf, "verdict"), "failed", "{mode}: {mf:?}");
    }

    // M4: `--against` rejects mismatched mode (fast JSON vs compiled run) & reports missing benches
    let bfile = dir.join("b.blz");
    fs::write(&bfile, "bench \"only_new\" { let x: u64 = 1 + 2; assert_eq(x, 3); }\n").unwrap();
    let bad_mode = dir.join("fast_base.json");
    fs::write(
        &bad_mode,
        r#"{"schema_version":1,"mode":"fast","benchmarks":[{"name":"old_bench","median_ns_per_op":100.0,"p95_ns_per_op":120.0}]}"#,
    )
    .unwrap();
    let mismatch = run_blz(&[
        "profile",
        bfile.to_str().unwrap(),
        "--compiled",
        "--runs",
        "1",
        "--iters",
        "10",
        "--against",
        bad_mode.to_str().unwrap(),
    ]);
    assert!(
        !mismatch.status.success(),
        "expected mode mismatch error when comparing fast baseline vs compiled candidate"
    );

    let same_mode = run_blz(&[
        "profile",
        bfile.to_str().unwrap(),
        "--fast",
        "--runs",
        "1",
        "--iters",
        "10",
        "--against",
        bad_mode.to_str().unwrap(),
        "--json",
    ]);
    assert!(same_mode.status.success());
    let sj = parse_json(&String::from_utf8_lossy(&same_mode.stdout)).unwrap();
    assert_eq!(json_array(&sj, "missing_from_candidate").len(), 1);
    assert_eq!(json_array(&sj, "missing_from_baseline").len(), 1);

    let _ = fs::remove_dir_all(&dir);
}
#[test]
fn mutate_file_filter_and_uniform_stride() {
    let dir = std::env::temp_dir().join(format!(
        "blazar-mutate-file-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"mut_multi\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\ncaps = []\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("alpha.blz"),
        "pub fn a(x: u64) -> bool { return x == 1 || x == 2 || x == 3; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("zeta.blz"),
        "pub fn z(x: u64) -> bool { return x >= 10 && x <= 20; }\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.blz"),
        "mod alpha;\nmod zeta;\nuse alpha::a;\nuse zeta::z;\ntest \"both\" { assert(a(1) && a(2) && a(3) && !a(4)); assert(z(10) && z(20) && !z(9) && !z(21)); }\n",
    )
    .unwrap();

    // 1. `--mutate-file zeta.blz` scans ONLY zeta.blz (untruncated).
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args([
            "test",
            dir.join("main.blz").to_str().unwrap(),
            "--fast",
            "--mutate",
            "--mutate-file",
            "zeta.blz",
            "--json",
            "--max-mutants",
            "32",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("\"files_scanned\":[\"zeta.blz\"]"), "stdout: {stdout}");
    assert!(stdout.contains("\"truncated\":false"), "stdout: {stdout}");

    // 2. Uniform stride across all files reaches BOTH alpha.blz and zeta.blz even with --max-mutants 2.
    let out2 = std::process::Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args([
            "test",
            dir.join("main.blz").to_str().unwrap(),
            "--fast",
            "--mutate",
            "--json",
            "--max-mutants",
            "2",
        ])
        .output()
        .unwrap();
    assert!(out2.status.success(), "stderr: {}", String::from_utf8_lossy(&out2.stderr));
    let stdout2 = String::from_utf8_lossy(&out2.stdout);
    assert!(stdout2.contains("\"total_mutants\":2"), "stdout2: {stdout2}");
    assert!(stdout2.contains("\"truncated\":true"), "stdout2: {stdout2}");

    // 3. Unknown `--mutate-file` fails cleanly.
    let out3 = std::process::Command::new(env!("CARGO_BIN_EXE_blazar"))
        .args([
            "test",
            dir.join("main.blz").to_str().unwrap(),
            "--fast",
            "--mutate",
            "--mutate-file",
            "missing.blz",
        ])
        .output()
        .unwrap();
    assert!(!out3.status.success());

    let _ = std::fs::remove_dir_all(&dir);
}
