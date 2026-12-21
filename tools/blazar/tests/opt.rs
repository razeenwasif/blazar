use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn run_rust_program(tag: &str, opt: bool, source: &str) -> String {
    let mode = if opt { "opt" } else { "dbg" };
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "blazar_3f_{tag}_{mode}_{}_{}",
        std::process::id(),
        id
    ));
    fs::create_dir_all(&dir).expect("create temp dir");
    let src_path = dir.join("main.rs");
    let bin_path = dir.join("runner");
    fs::write(&src_path, source).expect("write runner");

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
        "rustc ({mode}) failed for {tag}:\n{}\n--- code ---\n{source}",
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
    String::from_utf8_lossy(&run.stdout).into_owned()
}

#[test]
fn four_way_differential_parity_and_opt_stats() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src =
        fs::read_to_string(manifest_dir.join("examples/opt.blz")).expect("read examples/opt.blz");

    let unopt_rs = blazar::compile_unoptimized(&src).expect("compile_unoptimized");
    let (opt_rs, stats) = blazar::compile_with_opt_report(&src).expect("compile_with_opt_report");

    assert!(
        stats.capacities_hoisted >= 3,
        "expected >=3 capacity hoists, got {stats:?}"
    );
    assert!(
        stats.bytes_extends_fused >= 3,
        "expected >=3 bytes fusions, got {stats:?}"
    );
    assert!(
        stats.const_folds >= 4,
        "expected >=4 const folds, got {stats:?}"
    );
    assert!(
        stats.branches_pruned >= 2,
        "expected >=2 pruned branches, got {stats:?}"
    );
    assert!(
        stats.empty_loops_pruned >= 1,
        "expected >=1 empty loop pruned, got {stats:?}"
    );
    assert!(
        stats.dead_bindings_eliminated >= 3,
        "expected >=3 dead bindings eliminated, got {stats:?}"
    );

    assert!(
        opt_rs.contains("alpha-beta-gamma-delta"),
        "expected fused Bytes literal"
    );
    assert!(
        !unopt_rs.contains("alpha-beta-gamma-delta"),
        "unoptimized must keep separate literals"
    );

    let unopt_mod = unopt_rs.replace("#![forbid(unsafe_code)]", "");
    let opt_mod = opt_rs.replace("#![forbid(unsafe_code)]", "");
    let program = format!(
        r#"
mod unopt {{
    #![forbid(unsafe_code)]
{unopt_mod}
}}
mod opt {{
    #![forbid(unsafe_code)]
{opt_mod}
}}

fn main() {{
    // 1. Normal ranges
    for n in [1_u64, 8, 64, 256] {{
        assert_eq!(unopt::vec_loop_unannotated(n), opt::vec_loop_unannotated(n));
        assert_eq!(unopt::capacity_observed_not_hoisted(n), opt::capacity_observed_not_hoisted(n));
    }}
    // 2. Strided & inverted ranges (start > end must not underflow!)
    for (s, e) in [(0_u64, 0), (5, 5), (20, 5), (10, 50)] {{
        assert_eq!(unopt::vec_loop_strided(s, e), opt::vec_loop_strided(s, e));
    }}
    // 3. Bytes fusion, const fold, dead branches, dead scratch work
    assert_eq!(unopt::bytes_loop_and_fuse(), opt::bytes_loop_and_fuse());
    for x in [0_u64, 1, 77, 1000] {{
        assert_eq!(unopt::const_and_dead_branches(x), opt::const_and_dead_branches(x));
        assert_eq!(unopt::dead_scratch_work(x), opt::dead_scratch_work(x));
    }}
    println!("PARITY_OK");
}}
"#
    );

    // 4-way parity: both unopt and opt compared inside debug AND -O builds.
    assert_eq!(
        run_rust_program("parity", false, &program).trim(),
        "PARITY_OK"
    );
    assert_eq!(
        run_rust_program("parity", true, &program).trim(),
        "PARITY_OK"
    );
}

#[test]
fn real_counting_allocator_and_timing_ab_win() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let src =
        fs::read_to_string(manifest_dir.join("examples/opt.blz")).expect("read examples/opt.blz");
    let unopt_mod = blazar::compile_unoptimized(&src)
        .expect("unopt")
        .replace("#![forbid(unsafe_code)]", "");
    let opt_mod = blazar::compile(&src)
        .expect("opt")
        .replace("#![forbid(unsafe_code)]", "");

    let harness = format!(
        r#"
use std::alloc::{{GlobalAlloc, Layout, System}};
use std::hint::black_box;
use std::sync::atomic::{{AtomicUsize, Ordering}};
use std::time::Instant;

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

mod unopt {{
    #![forbid(unsafe_code)]
{unopt_mod}
}}

mod opt {{
    #![forbid(unsafe_code)]
{opt_mod}
}}

fn main() {{
    // A/B 1: vec_loop_unannotated(1024)
    let b = begin_window();
    let r_u = black_box(unopt::vec_loop_unannotated(black_box(1024)));
    let u_ops = ALLOC_COUNT.load(Ordering::SeqCst) + REALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    let b = begin_window();
    let r_o = black_box(opt::vec_loop_unannotated(black_box(1024)));
    let o_allocs = ALLOC_COUNT.load(Ordering::SeqCst);
    let o_reallocs = REALLOC_COUNT.load(Ordering::SeqCst);
    let o_peak = PEAK_BYTES.load(Ordering::SeqCst) - b;
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);
    assert_eq!(r_u, r_o);
    assert!(u_ops >= 8, "unoptimized Vec::new(1024) must reallocate >=8 times, got {{u_ops}}");
    assert_eq!(o_allocs, 1, "optimized Vec must allocate once");
    assert_eq!(o_reallocs, 0, "optimized Vec must not reallocate");
    assert_eq!(o_peak, 1024 * 8);

    // A/B 2: vec_loop_strided(10, 50) -> 40 iters * 2 pushes = 80 elements
    let b = begin_window();
    let r_u2 = black_box(unopt::vec_loop_strided(black_box(10), black_box(50)));
    let u_ops2 = ALLOC_COUNT.load(Ordering::SeqCst) + REALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    let b = begin_window();
    let r_o2 = black_box(opt::vec_loop_strided(black_box(10), black_box(50)));
    assert_eq!(r_u2, r_o2);
    assert!(u_ops2 > 1);
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(PEAK_BYTES.load(Ordering::SeqCst) - b, 80 * 8);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    // A/B 3: bytes_loop_and_fuse() -> 22 bytes in 1 alloc, 0 reallocs
    let b = begin_window();
    let r_u3 = black_box(unopt::bytes_loop_and_fuse());
    let u_ops3 = ALLOC_COUNT.load(Ordering::SeqCst) + REALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    let b = begin_window();
    let r_o3 = black_box(opt::bytes_loop_and_fuse());
    assert_eq!(r_u3, r_o3);
    assert!(u_ops3 > 1, "unoptimized Bytes extend_str chain must reallocate, got {{u_ops3}}");
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 1);
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(PEAK_BYTES.load(Ordering::SeqCst) - b, 22);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    // A/B 4: dead_scratch_work(99) -> >=3 allocs unoptimized vs 0 allocs optimized!
    let b = begin_window();
    let r_u4 = black_box(unopt::dead_scratch_work(black_box(99)));
    let u_allocs4 = ALLOC_COUNT.load(Ordering::SeqCst);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    let b = begin_window();
    let r_o4 = black_box(opt::dead_scratch_work(black_box(99)));
    assert_eq!(r_u4, r_o4);
    assert!(u_allocs4 >= 3, "unoptimized dead scratch must allocate >=3 times, got {{u_allocs4}}");
    assert_eq!(ALLOC_COUNT.load(Ordering::SeqCst), 0, "optimized dead scratch must allocate 0 times");
    assert_eq!(REALLOC_COUNT.load(Ordering::SeqCst), 0);
    assert_eq!(LIVE_BYTES.load(Ordering::SeqCst), b);

    // A/B 5: deterministic micro-benchmark (warmup + 5 interleaved rounds alternating order)
    let _ = black_box(unopt::vec_loop_unannotated(black_box(512)));
    let _ = black_box(opt::vec_loop_unannotated(black_box(512)));
    let mut u_times = [0_u128; 5];
    let mut o_times = [0_u128; 5];
    for round in 0..5 {{
        let run_u = || {{
            let t0 = Instant::now();
            let mut s = 0_u64;
            for _ in 0..2000 {{
                s = s.wrapping_add(unopt::vec_loop_unannotated(black_box(512)));
                s = s.wrapping_add(unopt::dead_scratch_work(black_box(17)));
                s = s.wrapping_add(unopt::bytes_loop_and_fuse());
            }}
            black_box(s);
            t0.elapsed().as_nanos()
        }};
        let run_o = || {{
            let t1 = Instant::now();
            let mut s2 = 0_u64;
            for _ in 0..2000 {{
                s2 = s2.wrapping_add(opt::vec_loop_unannotated(black_box(512)));
                s2 = s2.wrapping_add(opt::dead_scratch_work(black_box(17)));
                s2 = s2.wrapping_add(opt::bytes_loop_and_fuse());
            }}
            black_box(s2);
            t1.elapsed().as_nanos()
        }};
        if round % 2 == 0 {{
            u_times[round] = run_u();
            o_times[round] = run_o();
        }} else {{
            o_times[round] = run_o();
            u_times[round] = run_u();
        }}
    }}
    u_times.sort();
    o_times.sort();
    println!(
        "ALLOC_AB vec={{u_ops}}->1 bytes={{u_ops3}}->1 dead={{u_allocs4}}->0 TIME_NS unopt={{}} opt={{}}",
        u_times[2], o_times[2]
    );
    if !cfg!(debug_assertions) {{
        assert!(
            o_times[2] < u_times[2],
            "expected optimized median ({{}} ns) < unoptimized median ({{}} ns)",
            o_times[2],
            u_times[2]
        );
    }}
}}
"#
    );

    let dbg_out = run_rust_program("ab_alloc_timing", false, &harness);
    let opt_out = run_rust_program("ab_alloc_timing", true, &harness);
    assert!(dbg_out.contains("ALLOC_AB"));
    assert!(opt_out.contains("ALLOC_AB"));
    eprintln!("Phase 3f debug A/B: {}", dbg_out.trim());
    eprintln!("Phase 3f -O    A/B: {}", opt_out.trim());
}

#[test]
fn soundness_preserves_capacity_shadowing_and_overflow_semantics() {
    // 1. Observing `.capacity()` inhibits capacity hoisting.
    let cap_obs = r#"
pub fn obs(n: u64) -> u64 {
    let mut v: Vec<u64> = Vec::new();
    let c: u64 = v.capacity();
    for i in 0..n {
        v.push(i);
    }
    c + v.len()
}
"#;
    let (_, stats) = blazar::compile_with_opt_report(cap_obs).expect("compile cap_obs");
    assert_eq!(
        stats.capacities_hoisted, 0,
        "must not hoist when capacity() is observed"
    );

    // 2. Shadowing: `let x = 1; let x = x + 2; x` must keep outer `x` alive!
    let shadow_src = r#"
pub fn shadow_test() -> u64 {
    let x: u64 = 10;
    let x: u64 = x + 5;
    let v: Vec<u64> = Vec::new();
    x + v.len()
}
"#;
    let shadow_rs = blazar::compile(shadow_src).expect("compile shadow_test");
    let runner = format!("{shadow_rs}\nfn main() {{ assert_eq!(shadow_test(), 15); }}\n");
    run_rust_program("shadow", false, &runner);
    run_rust_program("shadow", true, &runner);

    // 3. Overflowing constant arithmetic must NOT be folded.
    let overflow_src = r#"
pub fn would_overflow(flag: bool) -> u64 {
    let v: Vec<u64> = Vec::new();
    if flag {
        return 18446744073709551615 + 1;
    }
    v.len()
}
"#;
    let (ov_rs, ov_stats) =
        blazar::compile_with_opt_report(overflow_src).expect("compile overflow");
    assert_eq!(ov_stats.const_folds, 0, "overflowing u64 add must not fold");
    assert!(ov_rs.contains("18446744073709551615_u64 + 1_u64"));

    // 4. Legacy stream.blz unaffected (OptStats == 0).
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let stream_src =
        fs::read_to_string(manifest_dir.join("examples/stream.blz")).expect("read stream.blz");
    let (_, stream_stats) = blazar::compile_with_opt_report(&stream_src).expect("compile stream");
    assert_eq!(stream_stats.total(), 0);
}

#[test]
fn council_regressions_typing_shadowing_escapes_fusion_and_early_return() {
    // Opus H1 / Astra H2: mixed dynamic start + constant literal end `start..100`
    let mixed_bounds = r#"
pub fn bounded(start: u64) -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in start..100 {
        v.push(i);
    }
    v.len()
}
"#;
    let (rs, stats) = blazar::compile_with_opt_report(mixed_bounds).expect("compile mixed_bounds");
    assert_eq!(stats.capacities_hoisted, 1);
    run_rust_program(
        "council_mixed_bounds",
        true,
        &format!(
            "{rs}\nfn main() {{ assert_eq!(bounded(25), 75); assert_eq!(bounded(150), 0); }}\n"
        ),
    );

    // Opus H2: inner loop shadows `v` -> outer `v` must NOT be hoisted!
    let loop_shadow = r#"
pub fn shadowed_loop(n: u64) -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in 0..n {
        let mut v: Vec<u64> = Vec::new();
        v.push(i);
    }
    v.len()
}
"#;
    let (shadow_rs, _) = blazar::compile_with_opt_report(loop_shadow).expect("compile loop_shadow");
    assert!(
        shadow_rs.contains("let mut v: Vec<u64> = Vec::<u64>::new();"),
        "outer `v` must remain Vec::new() when loop body shadows `v`:\n{shadow_rs}"
    );
    assert!(
        !shadow_rs.contains("saturating_sub"),
        "outer `v` must not receive loop capacity:\n{shadow_rs}"
    );

    // Opus H3: expression-level `return` inside loop body must inhibit hoisting!
    let expr_ret = r#"
pub fn early_expr_ret(n: u64) -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in 0..n {
        let z: u64 = if i == 0 { return 7; } else { 1 };
        v.push(z);
    }
    v.len()
}
"#;
    let (_, stats) = blazar::compile_with_opt_report(expr_ret).expect("compile expr_ret");
    assert_eq!(
        stats.capacities_hoisted, 0,
        "expr-level return in loop must inhibit hoisting"
    );

    // Astra C1 / Opus M2: escaping `Vec` to another fn or alias must NOT hoist (capacity parity)!
    let escaped_vec = r#"
pub fn inspect(v: Vec<u64>) -> u64 {
    v.capacity()
}
pub fn escaped() -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in 0..1 {
        v.push(i);
    }
    inspect(v)
}
pub fn aliased() -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in 0..1 {
        v.push(i);
    }
    let w: Vec<u64> = v;
    w.capacity()
}
"#;
    let unopt_e = blazar::compile_unoptimized(escaped_vec)
        .unwrap()
        .replace("#![forbid(unsafe_code)]", "");
    let (opt_e, stats) = blazar::compile_with_opt_report(escaped_vec).unwrap();
    assert_eq!(
        stats.capacities_hoisted, 0,
        "escaped/aliased Vec must not hoist"
    );
    let opt_e = opt_e.replace("#![forbid(unsafe_code)]", "");
    run_rust_program(
        "council_escaped_vec",
        true,
        &format!(
            "mod u {{ #![forbid(unsafe_code)]\n{unopt_e}\n}}\nmod o {{ #![forbid(unsafe_code)]\n{opt_e}\n}}\nfn main() {{ assert_eq!(u::escaped(), o::escaped()); assert_eq!(u::aliased(), o::aliased()); }}\n"
        ),
    );

    // Astra C2: `Bytes` observing `.capacity()` must NOT fuse `extend_str` nor hoist!
    let obs_bytes = r#"
pub fn observed_bytes() -> u64 {
    let mut b: Bytes = Bytes::new();
    b.extend_str("abcdefgh");
    b.extend_str("i");
    b.capacity()
}
"#;
    let unopt_b = blazar::compile_unoptimized(obs_bytes)
        .unwrap()
        .replace("#![forbid(unsafe_code)]", "");
    let (opt_b, stats) = blazar::compile_with_opt_report(obs_bytes).unwrap();
    assert_eq!(
        stats.bytes_extends_fused, 0,
        "capacity-observed Bytes must not fuse"
    );
    assert_eq!(
        stats.capacities_hoisted, 0,
        "capacity-observed Bytes must not hoist"
    );
    let opt_b = opt_b.replace("#![forbid(unsafe_code)]", "");
    run_rust_program(
        "council_obs_bytes",
        true,
        &format!(
            "mod u {{ #![forbid(unsafe_code)]\n{unopt_b}\n}}\nmod o {{ #![forbid(unsafe_code)]\n{opt_b}\n}}\nfn main() {{ assert_eq!(u::observed_bytes(), o::observed_bytes()); }}\n"
        ),
    );

    // Opus M3 / Astra H3: `if true { return 1; }` followed by trailing expr compiles under -Dwarnings!
    let const_ret = r#"
pub fn const_if_ret() -> u64 {
    let v: Vec<u64> = Vec::new();
    if true {
        return 77;
    }
    v.len()
}
"#;
    let rs_ret = blazar::compile(const_ret).expect("compile const_if_ret");
    run_rust_program(
        "council_const_if_ret",
        true,
        &format!("{rs_ret}\nfn main() {{ assert_eq!(const_if_ret(), 77); }}\n"),
    );

    // Astra H1 / Opus M1: loop pushing result of function call with huge constant bound must NOT hoist!
    let huge_call = r#"
pub fn helper(x: u64) -> u64 { x }
pub fn huge() -> u64 {
    let mut v: Vec<u64> = Vec::new();
    for i in 0..1000000000000 {
        v.push(helper(i));
    }
    v.len()
}
"#;
    let (_, stats) = blazar::compile_with_opt_report(huge_call).expect("compile huge_call");
    assert_eq!(
        stats.capacities_hoisted, 0,
        "huge loop with call must not speculatively preallocate"
    );
}

#[test]
fn cli_no_opt_flag_disables_phase_3f_optimizations() {
    let bin = env!("CARGO_BIN_EXE_blazar");
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let opt_blz = manifest_dir.join("examples/opt.blz");

    let opt_out = Command::new(bin)
        .args(["emit", opt_blz.to_str().unwrap()])
        .output()
        .expect("run blazar emit");
    assert!(opt_out.status.success());
    let opt_str = String::from_utf8_lossy(&opt_out.stdout);
    assert!(opt_str.contains("alpha-beta-gamma-delta"));

    let no_opt_out = Command::new(bin)
        .args(["emit", opt_blz.to_str().unwrap(), "--no-opt"])
        .output()
        .expect("run blazar emit --no-opt");
    assert!(no_opt_out.status.success());
    let no_opt_str = String::from_utf8_lossy(&no_opt_out.stdout);
    assert!(!no_opt_str.contains("alpha-beta-gamma-delta"));
    assert!(no_opt_str.contains("alpha-"));
}
