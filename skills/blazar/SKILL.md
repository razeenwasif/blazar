---
name: blazar
description: Write, check and test Blazar Core packages and interpret compiler diagnostics.
aliases: blz
origin: Baryon
category: development
defaultBehavior: false
---

# Blazar Core

Prefer Core for new .blz files. Start with `blazar init`; put the following in blazar.toml for the first example. Use `blazar check-project blazar.toml` for linked modules and `blazar test --compiled` for executable examples.

```toml
[package]
name = "limits"
version = "0.1.0"
edition = "2026"
profile = "core"
entry = "main.blz"
caps = []
```

Bindings are immutable unless declared with `let mut`. Use explicit parameter and return types, semicolons after statements, and a final expression or return. Keep repeatable assertions in test blocks and timed work in bench blocks.

```blazar
pub fn remaining(limit: u64, used: u64) -> u64 {
    return limit.saturating_sub(used);
}
test "quota cannot go negative" {
    assert_eq(remaining(10, 4), 6);
    assert_eq(remaining(10, 12), 0);
}
```

Ordinary integer overflow traps even in release (`-C overflow-checks=on`). Choose explicit .wrapping_* (add/sub/mul), .saturating_* (add/sub), or .checked_* (add/sub/mul/div/rem, returning Option) when needed.

## Effects and concurrency

A ceiling limits the whole package, including tests and dependencies. `caps = []` permits pure work (JSON, paths, hashing and Bytes); omission is not purity. Each dependency must declare a subset. Use `blazar vet --strict-caps` to spot missing declarations.

- `fs`: filesystem; `net`: sockets and HTTP; `env`: environment and arguments.
- `clock`: time and timeouts; `stdout`: printing and logging; `threads`: concurrency.

Set `caps = ["threads"]` for this example. A scope joins its workers. Use spawn with a bounded Chan<T> instead of mutating an outer variable. Use select for competing operations and defer for cleanup on normal block exit.

```blazar
pub fn delivered() -> u64 {
    let ch: Chan<u64> = Chan::new(1);
    scope { spawn { ch.send(7); } }
    return ch.recv().unwrap_or(0);
}
test "buffered delivery" {
    assert_eq(delivered(), 7);
}
```

## Standard modules

- Data & Testing: std::json, std::path, std::crypto, std::testing.
- System: std::fs, std::time, std::env, std::cli, std::log.
- Communication: std::net, std::http, std::sync.

`std::testing` is pure (`caps = []`) and provides deterministic byte-tape generators (`tape_u64`, `tape_range`, `tape_ascii_str`, `tape_bytes`) with automatic shrinking + `bt1_` replay tokens, plus bounded BFS state-machine exploration (`model_new`, `model_pop`, `model_push`, `model_fail`).

```blazar
use std::testing;

pub fn clamped_add(a: u64, b: u64, cap: u64) -> u64 {
    let sum: u64 = a.saturating_add(b);
    if sum > cap { return cap; }
    return sum;
}
test "tape clamped_add never exceeds cap" {
    let a: u64 = testing::tape_range(0, 500);
    let b: u64 = testing::tape_range(0, 500);
    let cap: u64 = testing::tape_range(1, 250);
    assert(clamped_add(a, b, cap) <= cap);
}
```

## Refinements, contracts, and budgets

Refinement types (`[pub] type Name = Base where pred`) wrap owned values (`u64`, `i32`, `i64`, `bool`, `String`, `Bytes`, `Vec<T>`) behind a private field: use `Name::check(v) -> Option<Name>` at runtime boundaries and `Name::const_new(lit)` for compile-time checked constants (`E-REFINE-001`). Functions and `impl` methods accept pure `requires` / `ensures` clauses (`E-CONTRACT-001`, active in test/bench/debug/`--fast`, stripped in `--release` unless `--enforce-contracts`) and `@budget(max_heap_allocs, max_buffer_copies, max_alloc_bytes)` (`E-BUDGET-001`, active in test/bench and `--enforce-budgets`).

```blazar
type Percent = u64 where self <= 100

@budget(max_heap_allocs = 0, max_buffer_copies = 0)
pub fn clamp_pct(x: u64, hi: Percent) -> Percent
    ensures result.get() <= hi.get()
{
    if x > hi.get() { return hi; }
    return Percent::check(x).unwrap_or(hi);
}
test "refinement, contract, and zero-alloc budget" {
    let cap: Percent = Percent::const_new(80);
    assert_eq(clamp_pct(120, cap).get(), 80);
    assert_eq(clamp_pct(42, cap).get(), 42);
    assert(Percent::check(101).is_none());
}
```

## Singularity asm fn

Bind audited pure Singularity byte kernels (`bytes.sasm::find_byte`, `bytes.sasm::count_byte`, `bytes.sasm::find_json_escape`) with a required `#![forbid(unsafe_code)]` safe fallback body (`E-ASM-001`..`005`). Compiled binaries dispatch through `::blazar_simd::singularity` (evidence-gated Singularity `.S` for `count_byte` on Unix `aarch64`, audited Rust SIMD for `x86_64` and `find_byte`/`find_json_escape`; override with `BARYON_BLAZAR_ASM=singularity`, `rust-simd`, or `0`); `--fast` runs the safe fallback, and `blazar test --compiled` runs both bodies and enforces parity (`E-ASM-006`). `Bytes::find_json_escape(from)` scans for `< 0x20`, `"`, or `\\`.

```blazar
@budget(max_heap_allocs = 0)
pub asm fn scan_json_esc(buf: Bytes) -> u64
    kernel "bytes.sasm::find_json_escape"
    ensures result <= buf.len()
{
    let n = buf.len();
    let mut i: u64 = 0;
    while i < n {
        let b = buf.get_byte(i).unwrap_or(0);
        if b < 32 || b == 34 || b == 92 { return i; }
        i = i + 1;
    }
    return n;
}
test "asm fn dual-body contract" {
    let mut b = Bytes::new();
    b.extend_str("hi\"x");
    assert_eq(scan_json_esc(b), 2);
}
```

## CLI

- `blazar version` --json; `blazar upgrade` --check; `blazar init` DIR.
- `blazar fmt` --check; `blazar fix` --check --json; `blazar vet` --strict-caps --json.
- `blazar check` --json FILE; `blazar check-project` --json ENTRY.
- `blazar mod tidy` --check; `blazar lock-project` blazar.toml prints the lock.
- `blazar build` --release --enforce-contracts --enforce-budgets -o FILE; `blazar run` --fast/--compiled --det-sched --sched-policy --sched-trace --replay-sched --enforce-contracts --enforce-budgets.
- `blazar test` --filter NAME --compiled --det-sched --sched-policy --sched-trace --seed N --cases N --replay TOKEN --json --mutate.
- `blazar bench` --iters N --json; `blazar profile` --runs K --alloc --self-profile --against PATH --json.
- `blazar emit` FILE --no-opt --enforce-contracts; `blazar emit-tokio` FILE; `blazar emit-project` ENTRY.
- `blazar doc` --markdown std; `blazar lsp` uses stdio.

## Diagnostics v2

Both checks return a JSON array with --json (empty on success). Each error has file, line, code, severity, message; optional col, end_line, end_col, help and suggested_fix. Locations count Unicode characters from one; ends are exclusive. Apply replacement only to the specified span on unchanged text, then recheck. LSP translates to zero-based UTF-16.

Fix E-PARSE syntax before E-TYPE names or types. E-CAPTURE-001 may require let mut. For E-CAP-001 (operation) or E-CAP-002 (dependency), prefer removing the effect over widening access. E-COMPAT-003 flags disabled syntax; prefer a Core rewrite. E-REFINE-001/002, E-CONTRACT-001/002, E-BUDGET-001/002, E-ASM-001..006, and E-SCHED-DEADLOCK diagnose refinement, contract, runtime budget, Singularity `asm fn`, and deterministic concurrency deadlock violations (`bs1_` tokens replay `--det-sched` schedules).
