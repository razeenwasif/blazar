//! Phase 3a: `impl Trait` in argument/return position, closures, and inline
//! multi-method `impl Trait { ... }` expressions.
//!
//! Positive programs are compiled with `blazar::compile`, a Rust `main` is
//! appended, and the result is built with BOTH `rustc` (debug) and `rustc -O`
//! under `--edition=2024 -Funsafe-code -Dwarnings`. Both binaries must exit 0
//! with identical stdout. Negative programs must be rejected with the exact
//! primary diagnostic code.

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

/// Differential execution: debug and `-O` builds must agree on stdout.
fn differential(rust: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "blazar-it-{}-{}",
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

fn assert_safe_zero_heap(rust: &str) {
    assert!(rust.starts_with("#![forbid(unsafe_code)]"), "{rust}");
    let body = rust.replacen("#![forbid(unsafe_code)]", "", 1);
    for forbidden in ["unsafe", "Box<", "Box::", "dyn ", "Rc<", "Arc<"] {
        assert!(!body.contains(forbidden), "`{forbidden}` in:\n{rust}");
    }
}

fn run(src: &str, main_body: &str) -> String {
    let rust = blazar::compile(src).unwrap_or_else(|e| panic!("{e:?}\n{src}"));
    assert_safe_zero_heap(&rust);
    differential(&format!("{rust}\nfn main() {{\n{main_body}\n}}\n"))
}

fn rejects(src: &str, code: &str) {
    let e = blazar::compile(src).expect_err(&format!("unexpected acceptance:\n{src}"));
    assert_eq!(e.code, code, "{e:?}\n{src}");
}

// ---------------------------------------------------------------- sources

const ARG_FNS: &str = r#"
pub fn call_twice(f: impl Fn(u64) -> u64, x: u64) -> u64 { return f(f(x)); }
pub fn accumulate(f: impl FnMut(u64), n: u64) { for i in 0..n { f(i); } }
pub fn run_once(f: impl FnOnce() -> String) -> String { return f(); }
pub fn drive_mut(f: impl FnMut(u64) -> u64, x: u64) -> u64 { return f(x) + f(x); }
pub fn consume_once(f: impl FnOnce() -> u64) -> u64 { return f(); }
pub fn fn_as_fnmut(f: impl Fn(u64) -> u64) -> u64 { return drive_mut(f, 5); }
pub fn fnmut_as_once(f: impl FnMut() -> u64) -> u64 { return consume_once(f); }
pub fn fn_as_once(f: impl Fn() -> u64) -> u64 { return consume_once(f); }
pub fn sum_to(n: u64) -> u64 {
    let mut total: u64 = 0;
    accumulate(|i| { total += i; }, n);
    return total;
}
pub fn shifted(x: u64) -> u64 {
    let base: u64 = 10;
    return call_twice(|v| v + base, x);
}
pub fn label() -> String {
    let name = String::from("blz");
    return run_once(move || name);
}
"#;

const RET_FNS: &str = r#"
pub fn adder(n: u64) -> impl Fn(u64) -> u64 { return move |x| x + n; }
pub fn counter(start: u64) -> impl FnMut() -> u64 {
    let mut c = start;
    return move || { c += 1; return c; };
}
pub fn greeter(name: String) -> impl FnOnce() -> String { return move || name; }
pub fn compose(a: impl Fn(u64) -> u64, b: impl Fn(u64) -> u64) -> impl Fn(u64) -> u64 {
    return move |x| b(a(x));
}
pub fn twice_adder(n: u64) -> impl Fn(u64) -> u64 { return compose(adder(n), adder(n)); }
"#;

const COUNTER: &str = r#"
trait Counter {
    fn bump(&mut self, by: u64);
    fn get(&self) -> u64;
    fn reset(&mut self);
}
trait Peek { fn peek(&self) -> u64; }
"#;

const INLINE_FNS: &str = r#"
pub fn local_counter() -> u64 {
    let mut total: u64 = 0;
    let mut c = impl Counter {
        fn bump(&mut self, by: u64) { total += by; }
        fn get(&self) -> u64 { return total; }
        fn reset(&mut self) { total = 0; }
    };
    c.bump(3);
    c.bump(4);
    return c.get();
}
pub fn read_only() -> u64 {
    let base: u64 = 40;
    let t = impl Peek { fn peek(&self) -> u64 { return base + 2; } };
    return t.peek();
}
pub fn drive(c: impl Counter, n: u64) -> u64 {
    for i in 0..n { c.bump(i); }
    return c.get();
}
pub fn arg_position() -> u64 {
    let mut hits: u64 = 0;
    let r = drive(impl Counter {
        fn bump(&mut self, by: u64) { hits += by; }
        fn get(&self) -> u64 { return hits; }
        fn reset(&mut self) { hits = 0; }
    }, 5);
    return r + hits;
}
pub fn make_counter(start: u64) -> impl Counter {
    let mut s = start;
    return move impl Counter {
        fn bump(&mut self, by: u64) { s += by; }
        fn get(&self) -> u64 { return s; }
        fn reset(&mut self) { s = 0; }
    };
}
"#;

const TICKET: &str = "linear struct Ticket { id: u64 }
impl Ticket {
    pub fn begin(id: u64) -> Self { Self { id } }
    pub consume fn close(self) {}
}
linear trait Closer { consume fn finish(self); }
pub fn run_unit(f: impl FnOnce()) { f(); }
pub fn call_fn(f: impl Fn()) { f(); }
";

// ------------------------------------------------- 1. argument position

#[test]
fn argument_position_closures() {
    let out = run(
        ARG_FNS,
        r#"
    println!("{}", call_twice(|x| x * 2, 3));
    let mut seen = Vec::new();
    accumulate(|i| seen.push(i), 4);
    println!("{seen:?}");
    println!("{}", run_once(|| String::from("hi")));
    println!("{}", fn_as_fnmut(|x| x + 1));
    let mut n = 0;
    println!("{}", fnmut_as_once(|| { n += 1; n }));
    println!("{}", fn_as_once(|| 7));
    println!("{}", sum_to(5));
    println!("{}", shifted(1));
    println!("{}", label());
"#,
    );
    assert_eq!(out, "12\n[0, 1, 2, 3]\nhi\n12\n1\n7\n10\n21\nblz\n");
}

#[test]
fn argument_position_emits_closures_and_bounds() {
    let rust = blazar::compile(ARG_FNS).unwrap();
    for bound in [
        "impl Fn(u64) -> u64",
        "impl FnMut(u64)",
        "impl FnOnce() -> String",
    ] {
        assert!(rust.contains(bound), "missing `{bound}` in:\n{rust}");
    }
    assert!(!rust.contains("-> ()"), "{rust}");
}

// ------------------------------------------------- 2. return position

#[test]
fn return_position_closures() {
    let out = run(
        RET_FNS,
        r#"
    println!("{}", adder(5)(1));
    let mut c = counter(10);
    println!("{} {}", c(), c());
    println!("{}", greeter(String::from("zed"))());
    println!("{}", twice_adder(3)(1));
    println!("{}", compose(|x| x * 2, |x| x + 1)(5));
"#,
    );
    assert_eq!(out, "6\n11 12\nzed\n7\n11\n");
}

#[test]
fn move_closures_are_emitted_as_move() {
    let rust = blazar::compile(RET_FNS).unwrap();
    assert!(rust.contains("move |"), "{rust}");
}

// ----------------------------------------- 3. inline multi-method impls

#[test]
fn inline_trait_impls_local_arg_and_return() {
    let src = format!("{COUNTER}\n{INLINE_FNS}");
    let rust = blazar::compile(&src).unwrap();
    assert_safe_zero_heap(&rust);
    assert!(rust.contains("pub trait Counter"), "{rust}");
    assert!(rust.contains("struct __BlzAnon"), "{rust}");
    assert!(rust.contains("impl<'a> Counter for __BlzAnon"), "{rust}");
    // move impl Counter has no lifetime parameter
    assert!(rust.contains("impl Counter for __BlzAnon"), "{rust}");

    let out = run(
        &src,
        r#"
    println!("{}", local_counter());
    println!("{}", read_only());
    println!("{}", arg_position());
    let mut c = make_counter(100);
    c.bump(5);
    c.bump(7);
    println!("{}", c.get());
    c.reset();
    println!("{}", c.get());
"#,
    );
    assert_eq!(out, "7\n42\n20\n112\n0\n");
}

#[test]
fn inline_impl_shadowing_preserves_param_and_local_names() {
    let src = r#"
trait Transform {
    fn apply(&self, x: u64) -> u64;
    fn shadow_local(&self) -> u64;
}
pub fn run_shadow() -> (u64, u64) {
    let x: u64 = 100;
    let t = impl Transform {
        fn apply(&self, x: u64) -> u64 { return x + 1; }
        fn shadow_local(&self) -> u64 {
            let x: u64 = 7;
            return x * 2;
        }
    };
    return (t.apply(5), t.shadow_local());
}
"#;
    let out = run(src, "println!(\"{:?}\", run_shadow());");
    assert_eq!(out, "(6, 14)\n");
}

// ----------------------------------------- 4. linear-resource captures

#[test]
fn linear_captures_positive_closure_and_inline_impl() {
    let src = format!(
        "{TICKET}
pub fn consume_via_arg(id: u64) {{
    let tok = Ticket::begin(id);
    run_unit(move || {{ tok.close(); }});
}}
pub fn consume_via_local(id: u64) {{
    let tok = Ticket::begin(id);
    let f = move || {{ tok.close(); }};
    f();
}}
pub fn consume_via_inline(id: u64) {{
    let tok = Ticket::begin(id);
    let c = move impl Closer {{
        consume fn finish(self) {{ tok.close(); }}
    }};
    c.finish();
}}
pub fn make_closer(id: u64) -> impl Closer {{
    let tok = Ticket::begin(id);
    return move impl Closer {{
        consume fn finish(self) {{ tok.close(); }}
    }};
}}
"
    );
    let out = run(
        &src,
        r#"
    consume_via_arg(1);
    consume_via_local(2);
    consume_via_inline(3);
    let c = make_closer(4);
    c.finish();
    println!("ok");
"#,
    );
    assert_eq!(out, "ok\n");
}

#[test]
fn linear_captures_negative_diagnostics() {
    // 1. Dropped linear closure -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn drop_linear_closure() {{
    let tok = Ticket::begin(1);
    let _f = move || {{ tok.close(); }};
}}"
        ),
        "E-LIN-001",
    );

    // 2. Linear closure called twice -> E-LIN-002
    rejects(
        &format!(
            "{TICKET}
pub fn double_call_linear_closure() {{
    let tok = Ticket::begin(1);
    let f = move || {{ tok.close(); }};
    f();
    f();
}}"
        ),
        "E-LIN-002",
    );

    // 3. Use-after-move of captured linear resource -> E-LIN-002
    rejects(
        &format!(
            "{TICKET}
pub fn use_after_capture() {{
    let tok = Ticket::begin(1);
    let f = move || {{ tok.close(); }};
    tok.close();
    f();
}}"
        ),
        "E-LIN-002",
    );

    // 4. Linear capture passed to impl Fn -> E-TRAIT-003
    rejects(
        &format!(
            "{TICKET}
pub fn linear_in_fn() {{
    let tok = Ticket::begin(1);
    call_fn(move || {{ tok.close(); }});
}}"
        ),
        "E-TRAIT-003",
    );

    // 5. Linear capture returned as -> impl Fn -> E-TRAIT-003
    rejects(
        &format!(
            "{TICKET}
pub fn linear_ret_fn() -> impl Fn() {{
    let tok = Ticket::begin(1);
    return move || {{ tok.close(); }};
}}"
        ),
        "E-TRAIT-003",
    );

    // 6. Linear capture not consumed inside closure body -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn leaked_inside_closure() {{
    let tok = Ticket::begin(1);
    let f = move || {{
        let _x = 1;
        let _y = tok;
    }};
    f();
}}"
        ),
        "E-LIN-001",
    );
}

// ----------------------------------------- 5. capture, escape, return & bound diagnostics

#[test]
fn rejects_escaping_local_borrows() {
    // Non-move closure capturing local by & escaping via -> impl Fn
    rejects(
        r#"
pub fn bad_ret_fn(k: u64) -> impl Fn(u64) -> u64 {
    let base: u64 = k + 1;
    return |x| x + base;
}
"#,
        "E-CAPTURE-002",
    );

    // Non-move inline impl capturing local by &mut escaping via -> impl Counter
    rejects(
        &format!(
            "{COUNTER}
pub fn bad_ret_inline() -> impl Counter {{
    let mut n: u64 = 0;
    return impl Counter {{
        fn bump(&mut self, by: u64) {{ n += by; }}
        fn get(&self) -> u64 {{ return n; }}
        fn reset(&mut self) {{ n = 0; }}
    }};
}}"
        ),
        "E-CAPTURE-002",
    );
}

#[test]
fn rejects_mutating_capture_in_shared_self_method() {
    rejects(
        &format!(
            "{COUNTER}
pub fn bad_ref_mut() -> u64 {{
    let mut n: u64 = 0;
    let c = impl Peek {{
        fn peek(&self) -> u64 {{
            n += 1;
            return n;
        }}
    }};
    return c.peek();
}}"
        ),
        "E-CAPTURE-001",
    );
}

#[test]
fn rejects_incompatible_return_position_impl_trait() {
    // Two distinct closures returned on different branches -> E-IMPL-001
    rejects(
        r#"
pub fn choose_fn(flag: bool) -> impl Fn(u64) -> u64 {
    if flag {
        return move |x| x + 1;
    } else {
        return move |x| x * 2;
    }
}
"#,
        "E-IMPL-001",
    );

    // Two distinct inline impls returned on different branches -> E-IMPL-001
    rejects(
        &format!(
            "{COUNTER}
pub fn choose_peek(flag: bool) -> impl Peek {{
    let a: u64 = 1;
    let b: u64 = 2;
    if flag {{
        return move impl Peek {{ fn peek(&self) -> u64 {{ return a; }} }};
    }} else {{
        return move impl Peek {{ fn peek(&self) -> u64 {{ return b; }} }};
    }}
}}"
        ),
        "E-IMPL-001",
    );
}

#[test]
fn rejects_trait_bound_violations() {
    // FnMut closure passed to impl Fn
    rejects(
        r#"
pub fn take_fn(f: impl Fn(u64) -> u64) -> u64 { return f(1); }
pub fn bad_mut() -> u64 {
    let mut count: u64 = 0;
    return take_fn(|x| { count += x; return count; });
}
"#,
        "E-TRAIT-003",
    );

    // FnOnce closure (moves String) passed to impl FnMut
    rejects(
        r#"
pub fn take_mut(f: impl FnMut() -> String) -> String { return f(); }
pub fn bad_once() -> String {
    let s = String::from("owned");
    return take_mut(move || s);
}
"#,
        "E-TRAIT-003",
    );

    // Wrong arity
    rejects(
        r#"
pub fn take_fn(f: impl Fn(u64) -> u64) -> u64 { return f(1); }
pub fn bad_arity() -> u64 { return take_fn(|x, y| x + y); }
"#,
        "E-TRAIT-003",
    );

    // Missing trait method in inline impl
    rejects(
        &format!(
            "{COUNTER}
pub fn missing_method() -> u64 {{
    let mut n: u64 = 0;
    let mut c = impl Counter {{
        fn bump(&mut self, by: u64) {{ n += by; }}
        fn get(&self) -> u64 {{ return n; }}
    }};
    return c.get();
}}"
        ),
        "E-TRAIT-003",
    );

    // Wrong trait passed to argument-position impl Trait
    rejects(
        &format!(
            "{COUNTER}
pub fn need_counter(c: impl Counter) -> u64 {{ return c.get(); }}
pub fn wrong_trait() -> u64 {{
    let x: u64 = 5;
    return need_counter(impl Peek {{ fn peek(&self) -> u64 {{ return x; }} }});
}}"
        ),
        "E-TRAIT-003",
    );
}

#[test]
fn example_impl_trait_blz_runs_differentially() {
    let src = include_str!("../examples/impl_trait.blz");
    let out = run(
        src,
        r#"
    println!("{}", apply_twice(|x| x + 3, 10));
    let mut acc = make_accumulator(5);
    acc.add(10);
    acc.add(20);
    println!("{}", acc.total());
    let add7 = make_adder(7);
    println!("{}", add7(35));
    run_linear_once(99);
    println!("linear-ok");
"#,
    );
    assert_eq!(out, "16\n35\n42\nlinear-ok\n");
}

#[test]
fn stream_example_output_unaffected_by_phase_3a() {
    let stream_src = include_str!("../examples/stream.blz");
    let emitted = blazar::compile(stream_src).unwrap();
    assert!(!emitted.contains("__BlzAnon"));
    assert!(emitted.contains("pub mod stream {"));
    let comptime_src = include_str!("../examples/comptime.blz");
    let ct_emitted = blazar::compile(comptime_src).unwrap();
    assert!(!ct_emitted.contains("__BlzAnon"));
}

#[test]
fn council_linear_control_flow_and_boundary_safety() {
    // 1. Tail `if` without `else` consuming linear value -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn leak_if_tail(t: Ticket, c: bool) {{
    if c {{ t.close(); }}
}}"
        ),
        "E-LIN-001",
    );

    // 2. `else if` without final `else` consuming linear value -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn leak_else_if(t: Ticket, a: bool, b: bool) {{
    if a {{ t.close(); }} else if b {{ t.close(); }}
}}"
        ),
        "E-LIN-001",
    );

    // 3. Early `return` leaking live linear value -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn leak_early_return(t: Ticket, c: bool) -> u64 {{
    if c {{ return 1; }}
    t.close();
    return 0;
}}"
        ),
        "E-LIN-001",
    );

    // 4. Callee dropping `impl FnOnce()` parameter -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn drop_once(_f: impl FnOnce()) {{}}"
        ),
        "E-LIN-001",
    );

    // 5. Callee dropping `linear trait` `impl Closer` return value -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn make_c(id: u64) -> impl Closer {{
    let tok = Ticket::begin(id);
    return move impl Closer {{ consume fn finish(self) {{ tok.close(); }} }};
}}
pub fn drop_closer() {{
    let _c = make_c(1);
}}"
        ),
        "E-LIN-001",
    );

    // 6. Shadowing live linear variable -> E-LIN-001
    rejects(
        &format!(
            "{TICKET}
pub fn shadow_live() {{
    let t = Ticket::begin(1);
    let t = Ticket::begin(2);
    t.close();
}}"
        ),
        "E-LIN-001",
    );

    // 7. Positive: consuming linear value on DIFFERENT lines in `if` vs `else` MUST ACCEPT!
    let ok_src = format!(
        "{TICKET}
pub fn consume_both_branches(id: u64, flag: bool) -> u64 {{
    let t = Ticket::begin(id);
    if flag {{
        t.close();
        return 1;
    }} else {{
        t.close();
        return 2;
    }}
}}"
    );
    let out = run(
        &ok_src,
        r#"println!("{} {}", consume_both_branches(1, true), consume_both_branches(2, false));"#,
    );
    assert_eq!(out, "1 2\n");
}

#[test]
fn council_transitive_escape_and_generic_return_identity() {
    // 1. Transitive borrow escape via `move` closure capturing a borrowing closure -> E-CAPTURE-002
    rejects(
        r#"
pub fn transitive_escape(k: u64) -> impl Fn(u64) -> u64 {
    let base: u64 = k + 1;
    let g = |x: u64| -> u64 { return x + base; };
    return move |x| g(x);
}
"#,
        "E-CAPTURE-002",
    );

    // 2. Borrow escape through higher-order forwarding -> E-CAPTURE-002
    rejects(
        r#"
pub fn wrap(f: impl Fn(u64) -> u64) -> impl Fn(u64) -> u64 { return f; }
pub fn forward_escape(k: u64) -> impl Fn(u64) -> u64 {
    let base: u64 = k + 1;
    return wrap(|x| x + base);
}
"#,
        "E-CAPTURE-002",
    );

    // 3. Generic helper instantiated with distinct closures across branches -> E-IMPL-001
    rejects(
        r#"
pub fn wrap(f: impl Fn(u64) -> u64) -> impl Fn(u64) -> u64 { return f; }
pub fn bad_generic_branches(flag: bool) -> impl Fn(u64) -> u64 {
    if flag {
        return wrap(move |x| x + 1);
    } else {
        return wrap(move |x| x * 2);
    }
}
"#,
        "E-IMPL-001",
    );
}

#[test]
fn council_inline_impl_capturing_closure_and_zero_heap_allocs() {
    let src = r#"
trait Pipeline {
    fn run(&self, x: u64) -> u64;
}
pub fn with_closure_capture(f: impl Fn(u64) -> u64, offset: u64) -> u64 {
    let p = impl Pipeline {
        fn run(&self, x: u64) -> u64 { return f(x) + offset; }
    };
    return p.run(10);
}
"#;
    let out = run(
        src,
        r#"
    println!("{}", with_closure_capture(|x| x * 3, 7));
"#,
    );
    assert_eq!(out, "37\n");

    // Verify inline impl construction & invocation performs zero heap allocations
    let counter_src = format!("{COUNTER}\n{INLINE_FNS}");
    let rust = blazar::compile(&counter_src).unwrap();
    assert_safe_zero_heap(&rust);
    // Run local_counter + arg_position + make_counter under differential execution
    let out2 = differential(&format!(
        "{rust}\nfn main() {{\n    let a = local_counter();\n    let b = arg_position();\n    let mut c = make_counter(5);\n    c.bump(3);\n    println!(\"{{}} {{}} {{}}\", a, b, c.get());\n}}\n"
    ));
    assert_eq!(out2, "7 20 8\n");
}
