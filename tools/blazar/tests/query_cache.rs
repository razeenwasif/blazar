//! Wave E3 (`T1.4`) regression suite:
//! - Unified canonical `cache::CacheKeyBuilder` domain separation & length-prefix injectivity
//! - Atomic cache publishing (`cache::atomic_publish_file`)
//! - Stable `blzm_<hash8>_` module-path prefixes & reserved-prefix rejection
//! - `query::QueryDb` absence tracking (`file_exists` negative lookup invalidation)
//! - `query::QueryDb` early-cutoff boundary (`module_interface` digest stability)
//! - Generic body dependency tracking in `module_interface`
//! - `mono_plan` & `emit_rust` parity with `compile_project`
//! - End-to-end `LspServer` warm-edit early cutoff & disk absence invalidation

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufReader, Cursor};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use blazar::cache::{
    CacheDomain, CacheKeyBuilder, atomic_publish_file, bench_cache_key, build_cache_key,
    simd_rlib_cache_key, test_cache_key,
};
use blazar::json::JsonValue;
use blazar::lsp::{LspServer, path_to_uri, read_message, write_message};
use blazar::query::QueryDb;
use blazar::{compile_modules, compile_project};

static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempProject(PathBuf);

impl TempProject {
    fn new(tag: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "blazar-e3-{tag}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&p, content).expect("write file");
        p
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn lsp_frame(v: &JsonValue) -> Vec<u8> {
    let mut buf = Vec::new();
    write_message(&mut buf, v).unwrap();
    buf
}

fn lsp_init_frames() -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend(lsp_frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::Int(1)),
        ("method", JsonValue::from("initialize")),
        ("params", JsonValue::from_obj([])),
    ])));
    buf.extend(lsp_frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("initialized")),
        ("params", JsonValue::from_obj([])),
    ])));
    buf
}

fn lsp_did_open(path: &Path, text: &str, version: i64) -> Vec<u8> {
    let uri = path_to_uri(path);
    lsp_frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("textDocument/didOpen")),
        (
            "params",
            JsonValue::from_obj([(
                "textDocument",
                JsonValue::from_obj([
                    ("uri", JsonValue::from(uri)),
                    ("languageId", JsonValue::from("blazar")),
                    ("version", JsonValue::Int(version)),
                    ("text", JsonValue::from(text)),
                ]),
            )]),
        ),
    ]))
}

fn lsp_did_change(path: &Path, text: &str, version: i64) -> Vec<u8> {
    let uri = path_to_uri(path);
    lsp_frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("textDocument/didChange")),
        (
            "params",
            JsonValue::from_obj([
                (
                    "textDocument",
                    JsonValue::from_obj([
                        ("uri", JsonValue::from(uri)),
                        ("version", JsonValue::Int(version)),
                    ]),
                ),
                (
                    "contentChanges",
                    JsonValue::Array(vec![JsonValue::from_obj([("text", JsonValue::from(text))])]),
                ),
            ]),
        ),
    ]))
}

fn lsp_did_save(path: &Path) -> Vec<u8> {
    let uri = path_to_uri(path);
    lsp_frame(&JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from("textDocument/didSave")),
        (
            "params",
            JsonValue::from_obj([(
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(uri))]),
            )]),
        ),
    ]))
}

// ---------------------------------------------------------------------------
// 1. Canonical CacheKeyBuilder: domain separation & length-prefix injectivity
// ---------------------------------------------------------------------------

#[test]
fn cache_key_builder_domain_separation_and_length_prefix_injectivity() {
    let domains = [
        CacheDomain::BinV2,
        CacheDomain::TestV2,
        CacheDomain::BenchV2,
        CacheDomain::SimdRlibV2,
        CacheDomain::ModulePrefixV1,
        CacheDomain::QueryModuleV1,
        CacheDomain::QueryInterfaceV1,
        CacheDomain::QueryMonoPlanV1,
        CacheDomain::QueryEmitV1,
    ];
    let mut seen = std::collections::HashSet::new();
    for d in domains {
        let mut kb = CacheKeyBuilder::new(d);
        kb.field("payload", "same");
        assert!(
            seen.insert(kb.finish()),
            "domain {d:?} collided with another domain"
        );
    }

    // Length-prefix injectivity: boundary shifts and embedded newlines must never collide.
    let mut k1 = CacheKeyBuilder::new(CacheDomain::BinV2);
    k1.field("a", "bc").field("d", "e");
    let mut k2 = CacheKeyBuilder::new(CacheDomain::BinV2);
    k2.field("a", "b").field("cd", "e");
    let mut k3 = CacheKeyBuilder::new(CacheDomain::BinV2);
    k3.field("a", "bc\nd=e");
    assert_ne!(k1.finish(), k2.finish());
    assert_ne!(k1.finish(), k3.finish());
    assert_ne!(k2.finish(), k3.finish());

    // Canonical helpers stay deterministic and distinct across build/test/bench/simd domains.
    let src = "fn main() {}";
    let bin_k = build_cache_key(false, true, None, false, src, None);
    let test_k = test_cache_key(src, None);
    let bench_k = bench_cache_key(src, None);
    let simd_k = simd_rlib_cache_key(None, true, src);
    assert_eq!(bin_k.len(), 64);
    assert_ne!(bin_k, test_k);
    assert_ne!(test_k, bench_k);
    assert_ne!(bench_k, simd_k);
}

#[test]
fn atomic_publish_file_replaces_atomically_and_tolerates_existing_target() {
    let tmp = TempProject::new("atomic-pub");
    let staging = tmp.write("bin.tmp-1", "payload-v1");
    let final_path = tmp.path("bin-final");
    atomic_publish_file(&staging, &final_path).expect("publish first");
    assert!(!staging.exists(), "temp file must be moved away");
    assert_eq!(fs::read_to_string(&final_path).unwrap(), "payload-v1");

    // Second concurrent publisher targeting same content-addressed file succeeds cleanly.
    let staging2 = tmp.write("bin.tmp-2", "payload-v1");
    atomic_publish_file(&staging2, &final_path).expect("publish concurrent");
    assert!(!staging2.exists());
    assert_eq!(fs::read_to_string(&final_path).unwrap(), "payload-v1");
}

// ---------------------------------------------------------------------------
// 2. Stable module-path prefixes (`blzm_<hash8>_`)
// ---------------------------------------------------------------------------

#[test]
fn stable_module_prefixes_invariant_when_adding_or_removing_unrelated_modules() {
    let mut files_a = BTreeMap::new();
    files_a.insert(
        "main.blz".to_string(),
        "mod alpha;\nmod middle;\nuse middle::compute;\npub fn run(x: u64) -> u64 { return compute(x); }\n".to_string(),
    );
    files_a.insert(
        "alpha.blz".to_string(),
        "pub fn unused() -> u64 { return 1; }\n".to_string(),
    );
    files_a.insert(
        "middle.blz".to_string(),
        "fn helper(v: u64) -> u64 { return v + 7; }\npub fn compute(v: u64) -> u64 { return helper(v); }\n".to_string(),
    );

    let mut files_b = BTreeMap::new();
    files_b.insert(
        "main.blz".to_string(),
        "mod middle;\nmod zeta;\nuse middle::compute;\npub fn run(x: u64) -> u64 { return compute(x); }\n".to_string(),
    );
    files_b.insert(
        "middle.blz".to_string(),
        "fn helper(v: u64) -> u64 { return v + 7; }\npub fn compute(v: u64) -> u64 { return helper(v); }\n".to_string(),
    );
    files_b.insert(
        "zeta.blz".to_string(),
        "pub fn other() -> u64 { return 9; }\n".to_string(),
    );

    let rs_a = compile_modules("main.blz", &files_a).expect("compile A");
    let rs_b = compile_modules("main.blz", &files_b).expect("compile B");

    // Extract the mangled name of `middle::compute` in both outputs.
    let extract_prefix = |rs: &str| -> String {
        for line in rs.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("fn ")
                && let Some(idx) = rest.find("_compute(")
            {
                return rest[..=idx].to_string();
            }
        }
        panic!("could not find mangled compute fn in:\n{rs}");
    };

    let pref_a = extract_prefix(&rs_a);
    let pref_b = extract_prefix(&rs_b);
    assert!(
        pref_a.starts_with("blzm_") && pref_a.len() == "blzm_".len() + 8 + 1,
        "expected stable `blzm_<hash8>_` prefix, got `{pref_a}`"
    );
    assert_eq!(
        pref_a, pref_b,
        "adding/removing unrelated modules must not rename `middle`'s symbols"
    );

    // Reserved internal prefixes (both new `blzm_<hex>_` and legacy `blzm<digits>_`) are rejected.
    for bad_ident in ["blzm_deadbeef_secret", "blzm0_secret"] {
        let mut bad = BTreeMap::new();
        bad.insert(
            "main.blz".to_string(),
            format!("pub fn f() -> u64 {{ return {bad_ident}(); }}\n"),
        );
        let err = compile_modules("main.blz", &bad).expect_err("reserved prefix must fail");
        assert_eq!(err.code, "E-MOD-001", "ident={bad_ident} err={err:?}");
    }
}

// ---------------------------------------------------------------------------
// 3. RFC §4.3 Gate #2: Absence tracking invalidation
// ---------------------------------------------------------------------------

#[test]
fn query_db_absence_tracking_invalidates_cleanly_when_missing_module_created_on_disk() {
    let proj = TempProject::new("absence");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"abs_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let main_path = proj.write(
        "main.blz",
        "mod foo;\nuse foo::answer;\npub fn main() -> u64 { return answer(); }\n",
    );

    let mut db = QueryDb::new();

    // First query: `foo.blz` does not exist yet -> E-MOD-001 + negative `file_exists` recorded.
    let first = db.check_module(&main_path);
    assert!(!first.is_ok(), "missing module must fail");
    assert_eq!(first.diagnostics[0].code, "E-MOD-001");
    assert_eq!(db.stats().check_module_runs, 1);

    // Repeated query without disk changes is an O(1) cache hit.
    let second = db.check_module(&main_path);
    assert!(!second.is_ok());
    assert_eq!(db.stats().check_module_runs, 1);
    assert!(db.stats().cache_hits >= 1);

    // Create `foo.blz` on disk and refresh tracked inputs — no manual cache clearing!
    let foo_path = proj.write("foo.blz", "pub fn answer() -> u64 { return 42; }\n");
    assert!(
        db.refresh_from_disk(),
        "creating previously-absent foo.blz must advance revision"
    );

    let third = db.check_module(&main_path);
    assert!(
        third.is_ok(),
        "creating foo.blz must invalidate negative lookup and pass: {:?}",
        third.diagnostics
    );
    assert_eq!(db.stats().check_module_runs, 2);

    // Deleting `foo.blz` on disk and refreshing cleanly re-triggers E-MOD-001.
    fs::remove_file(&foo_path).unwrap();
    assert!(db.refresh_from_disk());
    let fourth = db.check_module(&main_path);
    assert!(!fourth.is_ok());
    assert_eq!(fourth.diagnostics[0].code, "E-MOD-001");
    assert_eq!(db.stats().check_module_runs, 3);
}

// ---------------------------------------------------------------------------
// 4. Early cutoff on private & non-generic pub fn body edits + signature invalidation
// ---------------------------------------------------------------------------

#[test]
fn query_db_early_cutoff_skips_unrelated_and_dependent_check_module_on_body_edits() {
    let proj = TempProject::new("early-cutoff");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"cutoff_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let main_path = proj.write(
        "main.blz",
        "pub mod a;\npub mod b;\npub mod c;\nuse crate::c::use_a;\nuse crate::b::indep;\npub fn main() -> u64 { return use_a(1) + indep(2); }\n",
    );
    let a_path = proj.write(
        "a.blz",
        "fn priv_helper(x: u64) -> u64 { return x + 1; }\npub fn add_one(x: u64) -> u64 { return priv_helper(x); }\n",
    );
    let b_path = proj.write("b.blz", "pub fn indep(x: u64) -> u64 { return x * 3; }\n");
    let c_path = proj.write(
        "c.blz",
        "use crate::a::add_one;\npub fn use_a(x: u64) -> u64 { return add_one(x) + 10; }\n",
    );

    let mut db = QueryDb::new();
    assert!(db.check_module(&a_path).is_ok());
    assert!(db.check_module(&b_path).is_ok());
    assert!(db.check_module(&c_path).is_ok());
    assert!(db.check_module(&main_path).is_ok());
    let (_, iface_before) = db.module_interface(&a_path).unwrap();

    db.reset_stats();

    // Edit BOTH the private helper body AND the non-generic `pub fn` body + add comments/blank lines.
    db.set_overlay(
        &a_path,
        "// comment added\n\nfn priv_helper(x: u64) -> u64 {\n    let y = x + 99;\n    return y;\n}\n\npub fn add_one(x: u64) -> u64 {\n    return priv_helper(x) + 2;\n}\n",
    );

    let (_, iface_after) = db.module_interface(&a_path).unwrap();
    assert_eq!(
        iface_before, iface_after,
        "body-only and comment edits must preserve module_interface Hash256"
    );

    // Re-query all modules: ONLY `a.blz` re-runs `check_module`!
    // Unrelated `b.blz`, dependent `c.blz`, and `main.blz` all cut off cleanly (0 re-runs).
    assert!(db.check_module(&a_path).is_ok());
    assert!(db.check_module(&b_path).is_ok());
    assert!(db.check_module(&c_path).is_ok());
    assert!(db.check_module(&main_path).is_ok());
    let st = db.stats();
    assert_eq!(
        st.check_module_runs, 1,
        "only edited module A should re-run check_module; stats={st:?}"
    );
    assert!(
        st.early_cutoffs >= 2,
        "expected early cutoffs for b.blz / c.blz / main.blz; stats={st:?}"
    );

    // Now break `a.blz`'s public signature (arity 1 -> 2):
    // - `b.blz` (unrelated) must STILL skip `check_module`
    // - `c.blz` (dependent) MUST re-run `check_module` and catch the call-site mismatch!
    db.reset_stats();
    db.set_overlay(
        &a_path,
        "pub fn add_one(x: u64, y: u64) -> u64 { return x + y; }\n",
    );
    let (_, iface_sig_changed) = db.module_interface(&a_path).unwrap();
    assert_ne!(
        iface_before, iface_sig_changed,
        "signature change must change module_interface Hash256"
    );

    assert!(db.check_module(&b_path).is_ok());
    assert_eq!(
        db.stats().check_module_runs,
        0,
        "unrelated module B must not re-run check_module even on A's signature change"
    );

    let c_checked = db.check_module(&c_path);
    assert!(
        !c_checked.is_ok(),
        "dependent module C must re-check and fail when A's signature changes"
    );
    assert_eq!(c_checked.diagnostics[0].code, "E-TYPE");
    assert_eq!(db.stats().check_module_runs, 1);
}

// ---------------------------------------------------------------------------
// 5. Generic exported bodies participate in `module_interface`
// ---------------------------------------------------------------------------

#[test]
fn query_db_generic_export_body_change_invalidates_dependent_while_private_body_cuts_off() {
    let proj = TempProject::new("generic-cutoff");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"gen_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    proj.write(
        "main.blz",
        "pub mod lib_g;\npub mod consumer;\nuse crate::consumer::run;\npub fn main() -> u64 { return run(); }\n",
    );
    let lib_path = proj.write(
        "lib_g.blz",
        "fn priv_bump(x: u64) -> u64 { return x + 1; }\npub fn pick_first<T>(a: T, b: T) -> T { let _n = priv_bump(1); return a; }\n",
    );
    let consumer_path = proj.write(
        "consumer.blz",
        "use crate::lib_g::pick_first;\npub fn run() -> u64 { return pick_first(10, 20); }\n",
    );

    let mut db = QueryDb::new();
    assert!(db.check_module(&lib_path).is_ok());
    assert!(db.check_module(&consumer_path).is_ok());
    let (_, iface_v1) = db.module_interface(&lib_path).unwrap();

    // 1. Editing the private helper's body STILL preserves `module_interface` digest -> early cutoff!
    db.reset_stats();
    db.set_overlay(
        &lib_path,
        "fn priv_bump(x: u64) -> u64 { return x + 999; }\npub fn pick_first<T>(a: T, b: T) -> T { let _n = priv_bump(1); return a; }\n",
    );
    let (_, iface_v2) = db.module_interface(&lib_path).unwrap();
    assert_eq!(iface_v1, iface_v2);
    assert!(db.check_module(&consumer_path).is_ok());
    assert_eq!(db.stats().check_module_runs, 0);

    // 2. Editing the exported generic function body MUST change `module_interface` digest and re-run consumer!
    db.reset_stats();
    db.set_overlay(
        &lib_path,
        "fn priv_bump(x: u64) -> u64 { return x + 999; }\npub fn pick_first<T>(a: T, b: T) -> T { let _n = priv_bump(2); return b; }\n",
    );
    let (_, iface_v3) = db.module_interface(&lib_path).unwrap();
    assert_ne!(
        iface_v2, iface_v3,
        "exported generic function body edit must invalidate module_interface"
    );
    assert!(db.check_module(&consumer_path).is_ok());
    assert_eq!(db.stats().check_module_runs, 1);
}

// ---------------------------------------------------------------------------
// 6. `mono_plan` & `emit_rust` parity + caching
// ---------------------------------------------------------------------------

#[test]
fn query_db_mono_plan_and_emit_rust_match_compile_project_and_cache() {
    let proj = TempProject::new("emit-parity");
    let manifest = proj.write(
        "blazar.toml",
        "[package]\nname = \"emit_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    proj.write(
        "math.blz",
        "pub struct Pair { pub a: u64, pub b: u64 }\npub fn sum_pair(p: Pair) -> u64 { return p.a + p.b; }\n",
    );
    proj.write(
        "main.blz",
        "pub mod math;\npub use crate::math::Pair;\nuse crate::math::sum_pair;\npub fn total(x: u64, y: u64) -> u64 {\n    let p = Pair { a: x, b: y };\n    return sum_pair(p);\n}\n",
    );

    let legacy_rs = compile_project(&manifest).expect("legacy compile_project");
    let mut db = QueryDb::new();
    let (query_rs, hash1) = db.emit_rust(&manifest).expect("query emit_rust");
    assert_eq!(
        query_rs.as_ref(),
        legacy_rs.as_str(),
        "QueryDb::emit_rust must produce byte-identical Rust to compile_project"
    );
    assert_eq!(db.stats().mono_plan_runs, 1);
    assert_eq!(db.stats().emit_rust_runs, 1);

    // Second call is an O(1) cache hit with identical fingerprint.
    let (query_rs_2, hash2) = db.emit_rust(&manifest).expect("cached emit_rust");
    assert_eq!(hash1, hash2);
    assert_eq!(query_rs, query_rs_2);
    assert_eq!(db.stats().mono_plan_runs, 1);
    assert_eq!(db.stats().emit_rust_runs, 1);
}

// ---------------------------------------------------------------------------
// 7. RFC §4.3 Gate #1: LSP warm-edit early cutoff + absence tracking over JSON-RPC
// ---------------------------------------------------------------------------

#[test]
fn lsp_warm_edit_private_body_skips_unrelated_module_b_and_tracks_disk_absence() {
    let proj = TempProject::new("lsp-warm-edit");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"lsp_inc\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let main_src = "pub mod a;\npub mod b;\nuse crate::a::pub_a;\nuse crate::b::pub_b;\npub fn main() -> u64 { return pub_a(1) + pub_b(2); }\n";
    let a_v1 = "fn priv_a(x: u64) -> u64 { return x + 1; }\npub fn pub_a(x: u64) -> u64 { return priv_a(x); }\n";
    let a_v2 = "fn priv_a(x: u64) -> u64 { return x + 77; }\npub fn pub_a(x: u64) -> u64 { return priv_a(x); }\n";
    let b_src = "pub fn pub_b(x: u64) -> u64 { return x * 5; }\n";

    let main_path = proj.write("main.blz", main_src);
    let a_path = proj.write("a.blz", a_v1);
    let b_path = proj.write("b.blz", b_src);

    let mut server = LspServer::new();

    // Phase 1: initialize + open A, B, main (warms QueryDb caches for all three).
    let mut phase1_in = lsp_init_frames();
    phase1_in.extend(lsp_did_open(&a_path, a_v1, 1));
    phase1_in.extend(lsp_did_open(&b_path, b_src, 1));
    phase1_in.extend(lsp_did_open(&main_path, main_src, 1));
    let mut out1 = Vec::new();
    // EOF before shutdown returns exit code 1 while preserving warm server state.
    let _ = server.run(&mut BufReader::new(Cursor::new(phase1_in)), &mut out1).unwrap();
    assert_eq!(server.query_stats().check_module_runs, 3);

    // Phase 2: warm-edit a private function body in module A, then re-save B and main.
    server.reset_query_stats();
    let mut phase2_in = Vec::new();
    phase2_in.extend(lsp_did_change(&a_path, a_v2, 2));
    phase2_in.extend(lsp_did_save(&b_path));
    phase2_in.extend(lsp_did_save(&main_path));
    let mut out2 = Vec::new();
    let _ = server.run(&mut BufReader::new(Cursor::new(phase2_in)), &mut out2).unwrap();

    let st = server.query_stats();
    assert_eq!(
        st.check_module_runs, 1,
        "LSP warm edit of private fn body in A must only re-run check_module on A (not B or main); stats={st:?}"
    );
    assert!(
        st.early_cutoffs >= 1,
        "expected early cutoff on unchanged modules; stats={st:?}"
    );

    // Phase 3: Absence tracking over LSP — add `mod late;` to main.blz, observe E-MOD-001,
    // then create `late.blz` on disk and send `didSave` -> error clears automatically!
    let main_missing = "pub mod a;\npub mod b;\nmod late;\nuse crate::a::pub_a;\nuse crate::b::pub_b;\npub fn main() -> u64 { return pub_a(1) + pub_b(2); }\n";
    let mut phase3_in = lsp_did_change(&main_path, main_missing, 2);
    let mut out3 = Vec::new();
    let _ = server.run(&mut BufReader::new(Cursor::new(phase3_in)), &mut out3).unwrap();
    let mut r3 = BufReader::new(Cursor::new(out3));
    let msg3 = read_message(&mut r3).unwrap().unwrap();
    let diags3 = msg3
        .get("params")
        .unwrap()
        .get("diagnostics")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        diags3
            .iter()
            .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("E-MOD-001")),
        "expected E-MOD-001 before creating late.blz, got {diags3:?}"
    );

    proj.write("late.blz", "pub fn ready() -> u64 { return 1; }\n");
    phase3_in = lsp_did_save(&main_path);
    let mut out4 = Vec::new();
    let _ = server.run(&mut BufReader::new(Cursor::new(phase3_in)), &mut out4).unwrap();
    let mut r4 = BufReader::new(Cursor::new(out4));
    let msg4 = read_message(&mut r4).unwrap().unwrap();
    let diags4 = msg4
        .get("params")
        .unwrap()
        .get("diagnostics")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        diags4.is_empty(),
        "creating late.blz on disk must clear E-MOD-001 without manual cache clearing, got {diags4:?}"
    );
}

// ---------------------------------------------------------------------------
// 8. Regression tests for review findings H1, H2, M1-M5, L1, L2, L5
// ---------------------------------------------------------------------------

#[test]
fn h1_referenced_private_types_in_public_signatures_and_vec_return_early_cutoff() {
    let proj = TempProject::new("h1-priv-types");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"h1_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let main_path = proj.write(
        "main.blz",
        "pub mod model;\nuse crate::model::{Wrapper, make_wrapper, make_vec};\npub fn main() -> u64 {\n    let _w: Wrapper = make_wrapper(7);\n    let v: Vec<u64> = make_vec();\n    return v.len();\n}\n",
    );
    let model_path = proj.write(
        "model.blz",
        "struct Secret { v: u64 }\npub struct Wrapper { inner: Secret }\npub fn make_wrapper(x: u64) -> Wrapper // trailing comment before brace\n{\n    return Wrapper { inner: Secret { v: x } };\n}\npub fn make_vec() -> Vec<u64> {\n    let mut v: Vec<u64> = Vec::new();\n    v.push(1);\n    return v;\n}\n",
    );

    let mut db = QueryDb::new();
    let checked_main = db.check_module(&main_path);
    assert!(
        checked_main.is_ok(),
        "H1+L1: Wrapper referencing private Secret + trailing comment must typecheck: {:?}",
        checked_main.diagnostics
    );

    // Editing non-generic `make_vec() -> Vec<u64>` body must still achieve early cutoff!
    let (_, iface_before) = db.module_interface(&model_path).unwrap();
    db.reset_stats();
    db.set_overlay(
        &model_path,
        "struct Secret { v: u64 }\npub struct Wrapper { inner: Secret }\npub fn make_wrapper(x: u64) -> Wrapper // trailing comment before brace\n{\n    return Wrapper { inner: Secret { v: x + 10 } };\n}\npub fn make_vec() -> Vec<u64> {\n    let mut v: Vec<u64> = Vec::new();\n    v.push(1);\n    v.push(2);\n    return v;\n}\n",
    );
    let (_, iface_after) = db.module_interface(&model_path).unwrap();
    assert_eq!(
        iface_before, iface_after,
        "editing concrete `-> Vec<u64>` fn body must preserve module_interface Hash256"
    );
    assert!(db.check_module(&main_path).is_ok());
    assert_eq!(db.stats().check_module_runs, 0);
}

#[test]
fn h2_non_imported_sibling_trait_impl_is_visible_while_impl_free_siblings_cut_off() {
    let proj = TempProject::new("h2-sibling-impl");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"h2_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    proj.write(
        "types.blz",
        "pub trait Score {\n    fn score(&self) -> u64;\n}\npub struct Item { pub n: u64 }\n",
    );
    proj.write(
        "impls.blz",
        "use crate::types::{Score, Item};\nimpl Score for Item {\n    fn score(&self) -> u64 { return self.n * 2; }\n}\n",
    );
    let other_path = proj.write(
        "other.blz",
        "pub fn unrelated(x: u64) -> u64 { return x + 1; }\n",
    );
    let main_path = proj.write(
        "main.blz",
        "pub mod types;\nmod impls;\npub mod other;\nuse crate::types::{Score, Item};\nfn eval<T: Score>(x: T) -> u64 { return x.score(); }\npub fn main() -> u64 {\n    let it = Item { n: 21 };\n    return eval(it);\n}\n",
    );

    let mut db = QueryDb::new();
    let checked = db.check_module(&main_path);
    assert!(
        checked.is_ok(),
        "H2: trait impl in non-imported `mod impls;` must be visible: {:?}",
        checked.diagnostics
    );
    assert!(
        db.emit_rust(&proj.path("blazar.toml")).is_ok(),
        "H2: mono_plan/emit_rust must accept program with impl in non-imported module"
    );

    // Changing a `pub fn` signature in impl-free unrelated `other.blz` STILL keeps early cutoff on `main.blz`!
    db.reset_stats();
    db.set_overlay(
        &other_path,
        "pub fn unrelated(x: u64, y: u64) -> u64 { return x + y; }\n",
    );
    assert!(db.check_module(&main_path).is_ok());
    assert_eq!(
        db.stats().check_module_runs,
        0,
        "H2: changing pub fn signature in impl-free unrelated sibling must not re-run check_module on main"
    );
}

#[test]
fn m1_m2_m3_m4_l2_l5_manifestless_root_lockfile_symlinks_relpaths_and_visibility() {
    // M1 + L5: standalone `tool.blz` next to unrelated `main.blz` stays its own root;
    // custom root `app.blz` works in `mono_plan` / `emit_rust` with matching `__root` prefixes.
    let m1 = TempProject::new("m1-manifestless");
    m1.write("main.blz", "pub fn unrelated_main() -> u64 { return 1; }\n");
    m1.write("helpers.blz", "pub fn ten() -> u64 { return 10; }\n");
    let tool = m1.write(
        "tool.blz",
        "mod helpers;\nuse helpers::ten;\npub fn run() -> u64 { return ten(); }\n",
    );
    let mut db = QueryDb::new();
    let checked = db.check_module(&tool);
    assert!(
        checked.is_ok(),
        "M1: standalone tool.blz next to unrelated main.blz must resolve helpers.blz: {:?}",
        checked.diagnostics
    );
    let (emitted_q, _) = db.emit_rust(&tool).expect("M1+L5: emit_rust on tool.blz");
    let emitted_p = compile_project(&tool).expect("legacy compile_project on tool.blz");
    assert_eq!(
        emitted_q.as_ref(),
        emitted_p.as_str(),
        "L5: manifestless emit_rust must match compile_project prefixes identically"
    );

    // M2: tampered dependency fails `blazar.lock` verification in QueryDb::check_module & emit_rust.
    let m2 = TempProject::new("m2-lockfile");
    m2.write(
        "dep/blazar.toml",
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"lib.blz\"\n",
    );
    let dep_lib = m2.write("dep/lib.blz", "pub fn one() -> u64 { return 1; }\n");
    let app_manifest = m2.write(
        "app/blazar.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n\n[dependencies]\ndep = { path = \"../dep\" }\n",
    );
    let app_main = m2.write(
        "app/main.blz",
        "use dep::one;\npub fn main() -> u64 { return one(); }\n",
    );
    let lock = blazar::generate_lockfile(&app_manifest).expect("generate lockfile");
    m2.write("app/blazar.lock", &lock);

    let mut db2 = QueryDb::new();
    assert!(db2.check_module(&app_main).is_ok());
    // Tamper with dependency on disk -> tracked refresh detects lockfile mismatch (E-DEP-001)!
    fs::write(&dep_lib, "pub fn one() -> u64 { return 999; }\n").unwrap();
    assert!(db2.refresh_from_disk());
    let tampered = db2.check_module(&app_main);
    assert!(!tampered.is_ok(), "M2: tampered dep must fail lockfile check");
    assert_eq!(tampered.diagnostics[0].code, "E-DEP-001");
    let emit_err = db2.emit_rust(&app_manifest).expect_err("M2: emit_rust must fail lockfile");
    assert_eq!(emit_err[0].code, "E-DEP-001");

    // M3: symlinked `blazar.toml` fails closed with E-DEP-001 (never silently drops caps!).
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let m3 = TempProject::new("m3-symlink");
        let real_manifest = m3.write(
            "real.toml",
            "[package]\nname = \"sym\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
        );
        symlink(&real_manifest, m3.path("pkg/blazar.toml")).or_else(|_| {
            fs::create_dir_all(m3.path("pkg")).unwrap();
            symlink(&real_manifest, m3.path("pkg/blazar.toml"))
        }).unwrap();
        let pkg_main = m3.write("pkg/main.blz", "pub fn ok() -> u64 { return 1; }\n");
        let mut db3 = QueryDb::new();
        let res = db3.check_module(&pkg_main);
        assert!(!res.is_ok(), "M3: symlinked manifest must fail closed");
        assert_eq!(res.diagnostics[0].code, "E-DEP-001");
    }

    // L2: adding a private item `fn secret()` flips importer error from E-MOD-001 -> E-VIS-001.
    let l2 = TempProject::new("l2-vis");
    l2.write(
        "blazar.toml",
        "[package]\nname = \"l2_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let m_path = l2.write("m.blz", "pub fn ok() -> u64 { return 1; }\n");
    let main_l2 = l2.write(
        "main.blz",
        "pub mod m;\nuse crate::m::secret;\npub fn main() -> u64 { return secret(); }\n",
    );
    let mut db4 = QueryDb::new();
    let e1 = db4.check_module(&main_l2);
    assert_eq!(e1.diagnostics[0].code, "E-MOD-001");
    db4.set_overlay(
        &m_path,
        "pub fn ok() -> u64 { return 1; }\nfn secret() -> u64 { return 2; }\n",
    );
    let e2 = db4.check_module(&main_l2);
    assert_eq!(
        e2.diagnostics[0].code, "E-VIS-001",
        "L2: adding private item must invalidate E-MOD-001 -> E-VIS-001"
    );

    // M4: relative paths with `..` normalize cleanly without dropping parent components.
    let m4 = TempProject::new("m4-rel");
    let f = m4.write("sub/deep/ok.blz", "pub fn f() -> u64 { return 1; }\n");
    let tricky = m4.0.join("sub").join("deep").join("..").join("..").join("sub").join("deep").join("ok.blz");
    let mut db5 = QueryDb::new();
    assert!(db5.file_exists(&tricky));
    assert!(db5.check_module(&tricky).is_ok());
    assert!(db5.check_module(&f).is_ok());
    assert_eq!(db5.stats().check_module_runs, 1);
}

#[test]
fn m5_lsp_republishes_open_importer_when_dependency_signature_changes() {
    let proj = TempProject::new("m5-republish");
    proj.write(
        "blazar.toml",
        "[package]\nname = \"m5_app\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = []\nentry = \"main.blz\"\n",
    );
    let a_v1 = "pub fn compute(x: u64) -> u64 { return x + 1; }\n";
    let a_v2 = "pub fn compute(x: u64, y: u64) -> u64 { return x + y; }\n";
    let main_src = "pub mod a;\nuse crate::a::compute;\npub fn main() -> u64 { return compute(1); }\n";
    let a_path = proj.write("a.blz", a_v1);
    let main_path = proj.write("main.blz", main_src);

    let mut server = LspServer::new();
    let mut p1 = lsp_init_frames();
    p1.extend(lsp_did_open(&a_path, a_v1, 1));
    p1.extend(lsp_did_open(&main_path, main_src, 1));
    let mut out1 = Vec::new();
    let _ = server.run(&mut BufReader::new(Cursor::new(p1)), &mut out1).unwrap();

    // Edit `a.blz`'s signature -> LSP must immediately republish E-TYPE for already-open `main.blz`!
    let p2 = lsp_did_change(&a_path, a_v2, 2);
    let mut out2 = Vec::new();
    let _ = server.run(&mut BufReader::new(Cursor::new(p2)), &mut out2).unwrap();

    let main_uri = path_to_uri(&main_path);
    let mut r2 = BufReader::new(Cursor::new(out2));
    let mut saw_main_etype = false;
    while let Some(msg) = read_message(&mut r2).unwrap() {
        if msg.get("method").and_then(JsonValue::as_str) == Some("textDocument/publishDiagnostics")
            && msg.get("params").and_then(|p| p.get("uri")).and_then(JsonValue::as_str)
                == Some(main_uri.as_str())
            && let Some(diags) = msg
                .get("params")
                .and_then(|p| p.get("diagnostics"))
                .and_then(JsonValue::as_array)
            && diags
                .iter()
                .any(|d| d.get("code").and_then(JsonValue::as_str) == Some("E-TYPE"))
        {
            saw_main_etype = true;
        }
    }
    assert!(
        saw_main_etype,
        "M5: changing signature in a.blz must immediately republish E-TYPE to open importer main.blz"
    );
}

