use std::collections::BTreeMap;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn run_emitted_both(tag: &str, generated_rs: &str, harness_rs: &str) {
    for opt in [false, true] {
        let mode = if opt { "opt" } else { "dbg" };
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "blazar_3e_{tag}_{mode}_{}_{}",
            std::process::id(),
            id
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        let src_path = dir.join("main.rs");
        let bin_path = dir.join("runner");
        let combined = format!("{generated_rs}\n{harness_rs}\n");
        fs::write(&src_path, &combined).expect("write runner");

        let mut cmd = Command::new("rustc");
        cmd.arg("--edition=2024")
            .arg("-Dwarnings")
            .arg(&src_path)
            .arg("-o")
            .arg(&bin_path);
        if opt {
            cmd.arg("-O");
        }
        let compile = cmd.output().expect("spawn rustc");
        assert!(
            compile.status.success(),
            "rustc ({mode}) failed for {tag}:\n{}\n--- code ---\n{combined}",
            String::from_utf8_lossy(&compile.stderr),
        );

        let run = Command::new(&bin_path).output().expect("run binary");
        assert!(
            run.status.success(),
            "binary ({mode}) failed for {tag}:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr),
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn example_collections_blz_runs_differentially() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = fs::read_to_string(manifest_dir.join("examples/collections.blz"))
        .expect("read examples/collections.blz");
    let emitted = blazar::compile(&src).expect("compile examples/collections.blz");
    assert!(emitted.contains("#![forbid(unsafe_code)]"));
    assert!(emitted.contains("::std::collections::BTreeMap"));

    let harness = r#"
fn main() {
    // vec_preallocated(8): push 0,2,4,6,8,10,12,14 -> first=0, pop=14, len=7 => 21
    assert_eq!(vec_preallocated(8), 21);
    // vec_growing(8): 0..8 -> 0 + 7 = 7, clear -> empty => 7
    assert_eq!(vec_growing(8), 7);
    // map_roundtrip(): hit=200, miss=7, removed=100, len=2, bonus=3 => 312
    assert_eq!(map_roundtrip(), 312);
    // option_and_result(true): 42 + 100 + 1 + 4 = 147
    assert_eq!(option_and_result(true), 147);
    // option_and_result(false): 10 + 20 + 2 + 8 = 40
    assert_eq!(option_and_result(false), 40);
    // bytes_preallocated(16): 16 + 0 + 15 = 31
    assert_eq!(bytes_preallocated(16), 31);
    // bytes_extend_demo(): 6 + b'b'(98) + 7 = 111
    assert_eq!(bytes_extend_demo(), 111);
    // generic_vec_of_structs(): 11 + 29 + 1 = 41
    assert_eq!(generic_vec_of_structs(), 41);
    assert_eq!(demo_collections(), 21 + 7 + 312 + 147 + 40 + 31 + 111 + 41);
}
"#;
    run_emitted_both("collections_example", &emitted, harness);
}

#[test]
fn real_counting_allocator_proves_capacity_and_zero_alloc_paths() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = fs::read_to_string(manifest_dir.join("examples/collections.blz"))
        .expect("read examples/collections.blz");
    // Test raw unoptimized collection allocation behavior (Phase 3e baseline);
    // Phase 3f `tests/opt.rs` compares unoptimized vs optimized A/B.
    let emitted =
        blazar::compile_unoptimized(&src).expect("compile_unoptimized examples/collections.blz");
    // Put generated code in its own `#![forbid(unsafe_code)]` module while the
    // outer test harness installs a real `#[global_allocator]` counting allocator.
    let module_rs = emitted.replace("#![forbid(unsafe_code)]", "");

    let harness = format!(
        r#"
use std::alloc::{{GlobalAlloc, Layout, System}};
use std::sync::atomic::{{AtomicUsize, Ordering}};

struct CountingAlloc;

static ALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static REALLOC_COUNT: AtomicUsize = AtomicUsize::new(0);
static LIVE_BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK_BYTES: AtomicUsize = AtomicUsize::new(0);

fn record_live_add(n: usize) {{
    let cur = LIVE_BYTES.fetch_add(n, Ordering::SeqCst) + n;
    let mut prev = PEAK_BYTES.load(Ordering::SeqCst);
    while cur > prev {{
        match PEAK_BYTES.compare_exchange_weak(prev, cur, Ordering::SeqCst, Ordering::SeqCst) {{
            Ok(_) => break,
            Err(p) => prev = p,
        }}
    }}
}}

unsafe impl GlobalAlloc for CountingAlloc {{
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {{
        ALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        record_live_add(layout.size());
        unsafe {{ System.alloc(layout) }}
    }}
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {{
        LIVE_BYTES.fetch_sub(layout.size(), Ordering::SeqCst);
        unsafe {{ System.dealloc(ptr, layout) }}
    }}
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {{
        REALLOC_COUNT.fetch_add(1, Ordering::SeqCst);
        if new_size >= layout.size() {{
            record_live_add(new_size - layout.size());
        }} else {{
            LIVE_BYTES.fetch_sub(layout.size() - new_size, Ordering::SeqCst);
        }}
        unsafe {{ System.realloc(ptr, layout, new_size) }}
    }}
}}

#[global_allocator]
static GLOBAL: CountingAlloc = CountingAlloc;

fn begin_window() -> usize {{
    let base = LIVE_BYTES.load(Ordering::SeqCst);
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    REALLOC_COUNT.store(0, Ordering::SeqCst);
    PEAK_BYTES.store(base, Ordering::SeqCst);
    base
}}

mod generated {{
    #![forbid(unsafe_code)]
{module_rs}
}}

fn main() {{
    use std::hint::black_box;

    // 1. Vec::with_capacity(64): exact 1 allocation, 0 reallocations, peak delta = 64 * 8 = 512 bytes.
    let base = begin_window();
    let v_pre = black_box(generated::vec_preallocated(black_box(64)));
    assert_eq!(v_pre, 63 + 126);
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 1, "preallocated Vec must allocate once");
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0, "preallocated Vec must not reallocate");
    assert_eq!(PEAK_BYTES.load(Ordering::SeqCst) - base, 64 * 8);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), base, "no leaked bytes after drop");

    // 2. Vec::new() growing to 64 elements: 1 initial alloc + multiple reallocs.
    let base = begin_window();
    let v_grow = black_box(generated::vec_growing(black_box(64)));
    assert_eq!(v_grow, 63);
    let grow_total = ALLOC_COUNT.load(Ordering::SeqCst) + REALLOC_COUNT.load(Ordering::SeqCst);
    assert!(grow_total > 1, "growing Vec::new() must trigger reallocations, got {{grow_total}}");
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), base);

    // 3. Bytes::with_capacity(64): exact 1 allocation, 0 reallocations, peak delta = 64 bytes.
    let base = begin_window();
    let b_pre = black_box(generated::bytes_preallocated(black_box(64)));
    assert_eq!(b_pre, 64 + 63);
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 1, "preallocated Bytes must allocate once");
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0, "preallocated Bytes must not reallocate");
    assert_eq!(PEAK_BYTES.load(Ordering::SeqCst) - base, 64);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), base);

    // 4. Option<u64> and Result<u64, u64>: 0 heap allocations.
    let base = begin_window();
    assert_eq!(black_box(generated::option_and_result(black_box(true))), 147);
    assert_eq!(black_box(generated::option_and_result(black_box(false))), 40);
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 0, "Option/Result must not allocate");
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), base);

    // 5. Map<u64, u64>: deterministic BTreeMap allocation count & zero leak.
    let base = begin_window();
    assert_eq!(black_box(generated::map_roundtrip()), 312);
    let map_allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    assert!((1..=4).contains(&map_allocs), "expected bounded BTreeMap allocs, got {{map_allocs}}");
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), base);
}}
"#
    );

    run_emitted_both("counting_allocator", "", &harness);
}

#[test]
fn collections_work_across_phase_3c_modules_and_generic_impls() {
    let mut files = BTreeMap::new();
    files.insert(
        "store.blz".to_string(),
        r#"
pub struct Bucket<T> {
    pub items: Vec<T>,
}

pub fn make_bucket<T>(a: T, b: T) -> Bucket<T> {
    let mut v: Vec<T> = Vec::with_capacity(2);
    v.push(a);
    v.push(b);
    Bucket { items: v }
}

pub fn lookup_or_default(m: Map<u64, u64>, k: u64, fallback: u64) -> u64 {
    m.get(k).unwrap_or(fallback)
}
"#
        .to_string(),
    );
    files.insert(
        "main.blz".to_string(),
        r#"
mod store;
use store::{Bucket, make_bucket, lookup_or_default};

pub fn run_cross_module() -> u64 {
    let mut b: Bucket<u64> = make_bucket(10, 32);
    let sum: u64 = b.items.get(0).unwrap_or(0) + b.items.pop().unwrap_or(0);
    let mut m: Map<u64, u64> = Map::new();
    m.insert(1, sum);
    lookup_or_default(m, 1, 0) + b.items.len()
}
"#
        .to_string(),
    );

    let emitted = blazar::compile_modules("main.blz", &files).expect("compile_modules with 3e");
    let harness = r#"
fn main() {
    assert_eq!(run_cross_module(), 43);
}
"#;
    run_emitted_both("cross_module_collections", &emitted, harness);
}

#[test]
fn negative_diagnostics_enforce_mutability_ord_keys_and_inference() {
    // 1. Mutating immutable Vec -> E-CAPTURE-001
    let immut_vec = r#"
pub fn bad() -> u64 {
    let v: Vec<u64> = Vec::new();
    v.push(1);
    v.len()
}
"#;
    let err = blazar::compile(immut_vec).expect_err("immutable Vec::push must fail");
    assert_eq!(err.code, "E-CAPTURE-001");

    // 2. Mutating immutable Map -> E-CAPTURE-001
    let immut_map = r#"
pub fn bad() -> u64 {
    let m: Map<u64, u64> = Map::new();
    m.insert(1, 2);
    m.len()
}
"#;
    let err = blazar::compile(immut_map).expect_err("immutable Map::insert must fail");
    assert_eq!(err.code, "E-CAPTURE-001");

    // 3. Mutating immutable Bytes -> E-CAPTURE-001
    let immut_bytes = r#"
pub fn bad() -> u64 {
    let b: Bytes = Bytes::new();
    b.push_byte(7);
    b.len()
}
"#;
    let err = blazar::compile(immut_bytes).expect_err("immutable Bytes::push_byte must fail");
    assert_eq!(err.code, "E-CAPTURE-001");

    // 4. Non-Ord Map key (direct) -> E-TYPE
    let bad_map_key = r#"
pub struct Item { pub id: u64 }
pub fn bad() -> u64 {
    let m: Map<Item, u64> = Map::new();
    m.len()
}
"#;
    let err = blazar::compile(bad_map_key).expect_err("non-Ord Map key must fail");
    assert_eq!(err.code, "E-TYPE");

    // 5. Non-Ord Map key via generic monomorphization -> E-TYPE
    let bad_generic_map_key = r#"
pub struct Item { pub id: u64 }
pub fn count_map<K>(m: Map<K, u64>) -> u64 {
    m.len()
}
pub fn bad() -> u64 {
    let m: Map<Item, u64> = Map::new();
    count_map(m)
}
"#;
    let err = blazar::compile(bad_generic_map_key).expect_err("generic non-Ord Map key must fail");
    assert_eq!(err.code, "E-TYPE");

    // 6. Uninferable Vec::new(), Map::new(), None, Ok(1) -> E-GEN-002
    for snippet in [
        "pub fn bad() -> u64 { let v = Vec::new(); 0 }",
        "pub fn bad() -> u64 { let m = Map::new(); 0 }",
        "pub fn bad() -> u64 { let o = None; 0 }",
        "pub fn bad() -> u64 { let r = Ok(1); 0 }",
        "pub fn bad() -> u64 { let r = Err(1); 0 }",
    ] {
        let err = blazar::compile(snippet).expect_err("uninferable constructor must fail");
        assert_eq!(err.code, "E-GEN-002", "snippet: {snippet}");
    }

    // 7. Borrowed `&str` inside Vec<&str> in struct field -> E-TYPE
    let str_in_struct_vec = r#"
pub struct Holder {
    pub tags: Vec<&str>,
}
pub fn bad() -> u64 { 0 }
"#;
    let err = blazar::compile(str_in_struct_vec).expect_err("Vec<&str> in struct field must fail");
    assert_eq!(err.code, "E-TYPE");

    // 8. Wrong argument type on collection methods -> E-TYPE
    let wrong_arg = r#"
pub fn bad() -> u64 {
    let mut v: Vec<u64> = Vec::new();
    v.push(true);
    v.len()
}
"#;
    let err = blazar::compile(wrong_arg).expect_err("wrong Vec::push arg must fail");
    assert_eq!(err.code, "E-TYPE");
}

#[test]
fn council_regression_direct_constructor_calls_reserved_names_and_string_maps() {
    // H1: passing unannotated constructors directly into calls & if-expressions
    let src = r#"
pub fn take_vec(mut v: Vec<u64>) -> u64 {
    v.push(42);
    v.len()
}

pub fn take_opt(o: Option<u64>) -> u64 {
    o.unwrap_or(9)
}

pub fn take_res(r: Result<u64, u64>) -> u64 {
    r.unwrap_or(7)
}

pub fn push_into<T>(x: T, mut v: Vec<T>) -> u64 {
    v.push(x);
    v.len()
}

pub fn string_map_demo() -> u64 {
    let mut m: Map<String, u64> = Map::new();
    m.insert(String::from("alpha"), 10);
    m.insert(String::from("beta"), 20);
    let hit: u64 = m.get(String::from("alpha")).unwrap_or(0);
    let has_beta: bool = m.contains_key(String::from("beta"));
    let rem: u64 = m.remove(String::from("beta")).unwrap_or(0);
    let mut out: u64 = hit + rem + m.len();
    if has_beta {
        out += 1;
    }
    out
}

pub fn run_h1(flag: bool) -> u64 {
    take_vec(Vec::new())
        + take_opt(None)
        + take_res(Ok(100))
        + take_res(Err(5))
        + take_opt(if flag { None } else { Some(3) })
        + push_into(7, Vec::new())
        + string_map_demo()
}
"#;
    let emitted = blazar::compile(src).expect("compile H1 + String-map regression");
    let harness = r#"
fn main() {
    // true: 1 + 9 + 100 + 7 + 9 + 1 + (10 + 20 + 1 + 1) = 159
    assert_eq!(run_h1(true), 159);
    // false: 1 + 9 + 100 + 7 + 3 + 1 + 32 = 153
    assert_eq!(run_h1(false), 153);
}
"#;
    run_emitted_both("council_h1_string_map", &emitted, harness);

    // M1: reserved built-in names cannot be shadowed
    for snippet in [
        "pub struct Vec { pub x: u64 }\npub fn f(v: Vec<u64>) -> u64 { v.len() }",
        "pub struct Bytes { pub x: u64 }\npub fn f() -> u64 { 0 }",
        "pub fn Ok(x: u64) -> u64 { x }\npub fn f(v: Vec<u64>) -> u64 { v.len() }",
    ] {
        let err = blazar::compile(snippet).expect_err("reserved name must be rejected");
        assert!(
            err.code == "E-GEN-001" || err.code == "E-TYPE",
            "snippet: {snippet}, got {err:?}"
        );
    }

    // M2: returning `&str` inside a collection without a lifetime is rejected
    let ret_str_vec = r#"
pub fn bad() -> Vec<&str> {
    Vec::new()
}
"#;
    let err = blazar::compile(ret_str_vec).expect_err("Vec<&str> return must fail");
    assert_eq!(err.code, "E-TYPE");
}

#[test]
fn stream_example_output_unaffected_by_phase_3e() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src = fs::read_to_string(manifest_dir.join("examples/stream.blz"))
        .expect("read examples/stream.blz");
    let emitted = blazar::compile(&src).expect("compile examples/stream.blz");
    assert!(emitted.contains("pub mod stream {"));
    assert!(!emitted.contains("BTreeMap"));
    assert!(emitted.contains("#![forbid(unsafe_code)]"));
}
