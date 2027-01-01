//! Control flow that leaves `scope`, `select` and `defer` constructs, plus evaluation order. Each
//! program runs in the interpreter and as compiled Rust, with and without the optimizer, and every
//! run must print and return exactly what is written here. `println` quotes strings.
#![forbid(unsafe_code)]

use std::fs;
use std::process::Command;

use blazar::interp::eval_fn;

struct Case {
    name: &'static str,
    /// Defines `run() -> u64`.
    source: &'static str,
    /// Printed lines, then the returned value.
    want: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        name: "return_from_scope",
        source: "pub fn run() -> u64 { scope { return 5; } return 6; }",
        want: &["5"],
    },
    Case {
        name: "return_from_scope_waits_for_tasks",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(4);
            let mut n: u64 = 1;
            scope {
                spawn { std::time::sleep_ms(20); ch.send(7); }
                if n == 1 { n = 2; return n + 10; }
                n = 3;
            }
            return n;
        }",
        want: &["12"],
    },
    Case {
        name: "scope_that_only_sometimes_returns",
        source: "fn pick(n: u64) -> u64 {
            let mut out: u64 = 0;
            scope { if n > 2 { return 100 + n; } out = n; }
            return out;
        }
        pub fn run() -> u64 { println(pick(1)); println(pick(3)); return 0; }",
        want: &["1", "103", "0"],
    },
    Case {
        name: "nested_scopes_and_loops",
        source: "pub fn run() -> u64 {
            let mut i: u64 = 0;
            let mut seen: u64 = 0;
            while i < 10 {
                i += 1;
                scope {
                    if i == 2 { continue; }
                    let mut j: u64 = 0;
                    while j < 5 { j += 1; if j == 3 { break; } }
                    scope {
                        if i == 5 { break; }
                        if i == 100 { return 1; }
                    }
                    seen += j;
                }
                println(i);
            }
            return seen * 100 + i;
        }",
        want: &["1", "3", "4", "905"],
    },
    Case {
        name: "return_a_moved_string",
        source: "fn name() -> String { let s: String = String::from(\"kept\"); scope { return s; } return String::from(\"lost\"); }
        pub fn run() -> u64 { println(name()); return 0; }",
        want: &["\"kept\"", "0"],
    },
    Case {
        name: "unit_return_from_scope",
        source: "fn quiet(stop: bool) { scope { if stop { return; } } println(\"ran on\"); }
        pub fn run() -> u64 { quiet(true); quiet(false); return 0; }",
        want: &["\"ran on\"", "0"],
    },
    Case {
        name: "break_from_select_default",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(1);
            let mut n: u64 = 0;
            while n < 5 { n += 1; select { recv(ch) as v => { println(1); } default => { break; } } }
            return n;
        }",
        want: &["1"],
    },
    Case {
        name: "break_and_continue_from_select_recv",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(4);
            ch.send(1); ch.send(2); ch.send(3); ch.send(4);
            let mut n: u64 = 0;
            while n < 9 {
                n += 1;
                select {
                    recv(ch) as v => {
                        let got: u64 = v.unwrap_or(0);
                        if got == 1 { continue; }
                        if got == 3 { break; }
                        println(got);
                    }
                }
                println(\"after\");
            }
            return n * 10 + ch.len();
        }",
        want: &["2", "\"after\"", "31"],
    },
    Case {
        name: "break_from_select_timeout",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(1);
            let mut n: u64 = 0;
            while n < 5 { n += 1; select { recv(ch) => { return 9; } timeout(1) => { break; } } }
            ch.send(1);
            return n * 10 + ch.len();
        }",
        want: &["11"],
    },
    Case {
        name: "return_from_select_in_scope",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(1);
            scope {
                spawn { ch.send(8); }
                while true { select { recv(ch) as v => { return v.unwrap_or(0); } } }
            }
            return 1;
        }",
        want: &["8"],
    },
    Case {
        name: "spawn_inside_trailing_blocks",
        source: "pub fn run() -> u64 {
            let ch: Chan<u64> = Chan::new(8);
            let up: bool = ch.len() == 0;
            scope { if up { spawn { ch.send(1); spawn { ch.send(2); } } } }
            scope { for i in 0..2 { if up { spawn { ch.send(i); } } } }
            return ch.len();
        }",
        want: &["4"],
    },
    Case {
        name: "receiver_is_read_before_arguments",
        source: "pub fn run() -> u64 {
            let mut x: u64 = 1;
            let y: u64 = x.wrapping_add({ x = 5; 1 });
            return y * 10 + x;
        }",
        want: &["25"],
    },
    Case {
        name: "defer_runs_at_the_end_of_a_constant_branch",
        source: "pub fn run() -> u64 {
            if true { defer { println(1); } println(2); }
            println(3);
            if false { println(0); } else { defer { println(4); } println(5); }
            println(6);
            return 0;
        }",
        want: &["2", "1", "3", "5", "4", "6", "0"],
    },
    Case {
        name: "defer_runs_when_leaving_a_scope_early",
        source: "pub fn run() -> u64 {
            for i in 0..3 { scope { defer { println(\"bye\"); } if i == 1 { break; } println(i); } }
            return 7;
        }",
        want: &["0", "\"bye\"", "\"bye\"", "7"],
    },
    Case {
        name: "return_inside_a_receiver_in_a_scope",
        source: "fn size(o: Option<String>) {
            scope {
                let n: u64 = (match o { Some(s) => { s } None => { return; } }).len();
                println(n);
            }
            println(7);
        }
        fn pair(some: bool) -> Option<Vec<u64>> {
            if !some { return None; }
            let mut v: Vec<u64> = Vec::new();
            v.push(4);
            v.push(5);
            return Some(v);
        }
        fn first(some: bool) -> u64 {
            let mut turns: u64 = 0;
            while turns < 3 {
                turns += 1;
                scope {
                    let got: Option<u64> = (match pair(some) { Some(v) => { v } None => { break; } }).get(1);
                    return got.unwrap_or(0);
                }
            }
            return 40 + turns;
        }
        pub fn run() -> u64 {
            size(None);
            size(Some(String::from(\"abc\")));
            println(first(true));
            return first(false);
        }",
        want: &["3", "7", "5", "41"],
    },
    Case {
        name: "index_is_computed_before_the_collection_is_read",
        source: "pub fn run() -> u64 {
            let mut v: Vec<u64> = Vec::new();
            let got: Option<u64> = v.get({ v.push(5); 0 });
            let mut b: Bytes = Bytes::new();
            let byte: Option<u64> = b.get_byte({ b.push_byte(3); 0 });
            return got.unwrap_or(9) * 10 + byte.unwrap_or(9);
        }",
        want: &["53"],
    },
    Case {
        name: "a_value_survives_a_scope_that_might_return_it",
        source: "fn name(early: bool) -> String {
            let mut s: String = String::from(\"a\");
            for i in 0..2 { scope { if early { return s; } } }
            s.push_str(\"b\");
            return s;
        }
        pub fn run() -> u64 { println(name(true)); println(name(false)); return 0; }",
        want: &["\"a\"", "\"ab\"", "0"],
    },
    Case {
        name: "select_arms_may_end_in_a_value",
        source: "pub fn run() -> u64 {
            let a: Chan<u64> = Chan::new(1);
            let b: Chan<u64> = Chan::new(3);
            select { recv(a) as v => { b.try_send(1) } default => { b.try_send(2) } }
            a.send(1);
            select { recv(a) as v => { b.try_send(1) } default => {} }
            select { default => { b.try_send(3) } }
            return b.len();
        }",
        want: &["3"],
    },
];

fn compiled(name: &str, rust: &str) -> Vec<String> {
    let dir = std::env::temp_dir().join(format!("blazar_escape_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let (rs, bin) = (dir.join("main.rs"), dir.join("app"));
    fs::write(
        &rs,
        format!("{rust}\nfn main() {{ println!(\"{{}}\", run()); }}\n"),
    )
    .expect("write");
    let built = Command::new("rustc")
        .args(["--edition=2024", "-Funsafe-code"])
        .arg(&rs)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("rustc");
    assert!(
        built.status.success(),
        "{name}: {}\n{rust}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = Command::new(&bin).output().expect("run");
    let _ = fs::remove_dir_all(&dir);
    assert!(
        out.status.success(),
        "{name}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout).expect("utf8");
    text.lines().map(str::to_owned).collect()
}

#[test]
fn interpreter_and_compiled_programs_agree() {
    for case in CASES {
        // A test block routes every program to the general language.
        let source = format!("{}\ntest \"routes\" {{ assert(true); }}\n", case.source);
        let plain =
            blazar::compile_unoptimized(&source).unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
        let optimized = blazar::compile(&source).unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
        assert_eq!(
            compiled(&format!("{}_plain", case.name), &plain),
            case.want,
            "{} plain",
            case.name
        );
        assert_eq!(
            compiled(&format!("{}_opt", case.name), &optimized),
            case.want,
            "{} optimized",
            case.name
        );
        let out =
            eval_fn(&source, "run", Vec::new()).unwrap_or_else(|e| panic!("{}: {e:?}", case.name));
        let mut lines = out.stdout;
        lines.push(out.return_val.to_string());
        assert_eq!(lines, case.want, "{} interpreted", case.name);
    }
}

#[test]
fn a_loop_condition_cannot_jump_to_an_outer_loop() {
    let source = "pub fn run() -> u64 {
        while true { while match 1 { 1 => { break; } _ => { true } } { } }
        return 0;
    }
    test \"routes\" { assert(true); }";
    let error = format!(
        "{:?}",
        blazar::compile(source).expect_err("must be rejected")
    );
    assert!(error.contains("outside of a loop"), "{error}");
}

#[test]
fn a_failed_loop_body_does_not_leave_its_variable_behind() {
    let source = "test \"shadow\" {
        let i: u64 = 99;
        defer { println(i); }
        for i in 0..3 { assert(false); }
    }";
    let results = blazar::interp::run_tests_source(source, None).expect("runs");
    assert_eq!(results[0].stdout, ["99"]);
}
