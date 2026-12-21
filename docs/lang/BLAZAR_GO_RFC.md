# Blazar × Go Engineering RFC — Ergonomic Systems Language Architecture

> **Status:** Complete RFC & Implementation Spec (Phases 1–3 shipped across `feat/blazar-go-phase1`..`phase3`)  
> **Target:** Safe Rust 2024 (`#![forbid(unsafe_code)]`), zero-GC, zero-external-crate core compiler

## 1. Motivation

Blazar already delivers Rust-level safety and zero-GC performance for Baryon's five production control-plane engines (`baryon-policy`, `baryon-swarm`, `baryon-turn-driver`, `baryon-stream`, `baryon-dispatch`) while emitting `#![forbid(unsafe_code)]` Rust 2024.

Go's enduring engineering advantage is not its garbage collector — it is **developer velocity, operational simplicity, and concurrency ergonomics**. This RFC specifies how to bring Go's seven signature strengths into Blazar without sacrificing memory safety, determinism, or zero-GC latency.

## 2. The Seven Pillars

| Pillar | Go Strength | Blazar Design (Zero-GC, Safe Rust 2024) | Phase |
|---|---|---|---|
| **1. Unified Tooling** | `go build/run/test/fmt/vet/doc/mod` | Single `blazar` binary: `init`, `build`, `run`, `test`, `vet`, `fmt`, `check`, `emit`, `lock-project`, `lsp` | **Phase 1A** |
| **2. Single-Binary Cross-Compile** | `GOOS=linux GOARCH=amd64 go build` | `blazar build --target linux/amd64` or `BLAZAR_OS`/`BLAZAR_ARCH` -> Rust triples + static CRT/musl + strip/LTO | **Phase 1A** |
| **3. Blazingly Fast Dev Loop** | Sub-second rebuilds | Three-tier speed: (a) built-in Blazar interpreter (`--fast`, <5ms), (b) content-addressed build cache (<5ms hit), (c) direct `rustc` driver (bypassing Cargo) + optional Cranelift `--fast-codegen` | **Phase 1A + 1B** |
| **4. First-Class Concurrency** | Goroutines, channels, `select`, `defer` | **Sync-first** `Chan<T>`, structured `scope { spawn { ... } }` (zero leaked threads), fair blocking `select { recv / timeout / default }`, LIFO `defer { ... }` — plus opt-in `async`/Tokio (`emit-tokio` / `async_gen`) | **Phase 1C** |
| **5. Batteries-Included `std`** | `encoding/json`, `net/http`, `os`, `crypto`, `testing` | Zero-dep `#![forbid(unsafe_code)]` bundled `std::{json, fs, path, io, time, env, sync, crypto, net, http, testing, log}` | **Phase 2 (Shipped)** |
| **6. Minimalism** | One small orthogonal grammar | Consolidate legacy Phase 1–3a sub-dialects around unified Phase 3b/4a core; contextual keywords keep backward compat; zero-config `blazar fmt` | **Phase 3 (Shipped)** |
| **7. Backward Compatibility** | Go 1 Promise + `go fix` | `blazar = "0.1"` toolchain pin in `blazar.toml`, `stable` vs. `experimental` gates, frozen golden CI corpus, automated `blazar fix` | **Phase 3 (Shipped)** |

## 3. Phase 1 Detailed Specification

### 3.1 Unified CLI, Build Cache & Cross-Compilation (Phase 1A)

```sh
blazar init [dir]                                      # Scaffold blazar.toml + main.blz + blazar.lock
blazar build [path] [--out FILE] [--target os/arch] \
             [--release] [--fast-codegen]              # Direct rustc + SHA-256 content-addressed cache
blazar run [path] [--fast | --compiled] [-- args...]   # Sub-10ms interpreter (--fast) or cached native binary
blazar test [path] [--fast | --compiled] [--filter S]  # Run `test "name" { ... }` & `test_*` functions
blazar vet [path] [--json]                             # Static lints: unused vars/params, ignored Result, dead code
```

**Target Shorthand Mapping (`--target` / `BLAZAR_OS` + `BLAZAR_ARCH`):**

| Shorthand | Rust Target Triple | Static / Release Flags |
|---|---|---|
| `darwin/arm64` | `aarch64-apple-darwin` | `-C strip=symbols` |
| `darwin/amd64` | `x86_64-apple-darwin` | `-C strip=symbols` |
| `linux/amd64` | `x86_64-unknown-linux-musl` | `-C target-feature=+crt-static -C strip=symbols` |
| `linux/arm64` | `aarch64-unknown-linux-musl` | `-C target-feature=+crt-static -C strip=symbols` |
| `windows/amd64` | `x86_64-pc-windows-msvc` | `-C target-feature=+crt-static` |
| `wasm/wasi` | `wasm32-wasip1` | single `.wasm` module |

Any raw Rust triple is also passed through verbatim. Missing target sysroots report the exact `rustup target add <triple>` command.

**Content-Addressed Cache:**
- Cache key = pure-Rust SHA-256 over `(blazar_compiler_fingerprint, rustc --version, target_triple, build_profile, emitted_rust_source)`.
- Cache hit links/copies the compiled binary in <5ms without spawning `rustc`.
- `--fast-codegen` passes `-Zcodegen-backend=cranelift` when nightly Cranelift is installed, falling back cleanly to `-C opt-level=0 -C debuginfo=0` on stable `rustc`.

### 3.2 Fast Built-In Dev Interpreter (Phase 1B)

- Executes directly on the **checked, monomorphized `GenericsProgram::mono` IR** (same parser, type checker, module linker, and exhaustive `match` checker as native Rust emission).
- Supports all core types (`u64`, `i32`, `i64`, `bool`, `String`/`str`, `Tuple`, `Vec`, `Map`, `Option`, `Result`, `Bytes`, user `struct`/`enum`, trait impls, and real thread-backed `Chan<T>`), plus `defer`, `scope`/`spawn`, `select`, `assert`, `assert_eq`, and `println`.
- Delivers <5ms edit-test turnaround for `blazar test --fast` and `blazar run --fast`, differentially verified against `rustc`-compiled native execution.

### 3.3 Sync-First Structured Concurrency (Phase 1C)

Blazar adopts **sync-first** concurrency (no colored functions for normal code) while retaining opt-in `async`/Tokio (`emit-tokio` / `async_gen`) for high-fanout network I/O. All concurrency keywords (`scope`, `spawn`, `select`, `defer`, `test`, `Chan`) are **contextual** so existing Blazar code (including variables named `defer`) stays 100% compatible.

#### Channels (`Chan<T>`)
```blz
let ch: Chan<u64> = Chan::new(8); // bounded capacity >= 1
ch.send(42);                      // blocks if full; returns false if closed
let v: Option<u64> = ch.recv();   // blocks until item or closed & empty (None)
let maybe = ch.try_recv();        // non-blocking Option<T>
ch.close();                       // closes channel and wakes all waiters
```

#### Structured Concurrency (`scope` + `spawn`)
```blz
scope {
    spawn { ch.send(10); }
    spawn { ch.send(32); }
} // Guaranteed: both workers complete before execution continues.
```
- **Static safety (`E-CONC-001`):** `spawn { ... }` outside `scope { ... }` is a compile error — leaked goroutines are structurally impossible.
- **Ergonomic sharing:** `Chan<T>` handles captured by `spawn` clone their `Arc` handle automatically at the spawn boundary.
- **Lowering:** Compiles to `std::thread::scope` + safe `#![forbid(unsafe_code)]` `__BlzChan<T>` (`Arc<(Mutex<...>, Condvar)>`).

#### Fair Blocking `select`
```blz
select {
    recv(ch_a) as msg => {
        match msg {
            Some(v) => { total += v; }
            None => {}
        }
    }
    recv(ch_b) as msg => { ... }
    timeout(50) => { timed_out = true; }
}
```
- Supports `recv(chan) [as ident] => { ... }`, `timeout(ms_u64) => { ... }`, and `default => { ... }`.
- Static checks: at most one `default` (`E-CONC-002`), cannot combine `default` and `timeout` (`E-CONC-003`), non-empty arms (`E-CONC-004`), `recv` argument must be `Chan<T>` (`E-CONC-005`), `timeout` argument must be `u64` (`E-CONC-006`).
- Runtime fairness: rotating start index across ready arms prevents arm-0 starvation; shared condition-variable waiter wakes immediately on any channel send/close without busy-waiting.

#### Scope-Exit Cleanup (`defer`) & Native Tests (`test "name" { ... }`)
```blz
pub fn work(ch: Chan<u64>) -> u64 {
    defer { ch.close(); }
    ch.send(7);
    return 7;
}

test "channel fan-in" {
    let ch: Chan<u64> = Chan::new(4);
    scope {
        spawn { ch.send(10); }
        spawn { ch.send(32); }
    }
    ch.close();
    let mut sum: u64 = 0;
    while let Some(v) = ch.recv() { sum += v; }
    assert_eq(sum, 42);
}
```

## 4. Phase 2 & Phase 3 Roadmap

- **Phase 2 (Shipped — Batteries-Included Zero-Dep `std::*`):**
  - `std::json`: `is_valid`, `minify`, `encode_string`, `get_string`, `get_i64`, `get_bool`, `array_len`, `array_get_string` (RFC 8259 + dotted paths)
  - `std::fs` & `std::path`: `read_to_string`, `write_string`, `append_string`, `exists`, `is_file`, `is_dir`, `mkdir_all`, `remove_file`, `remove_dir_all`, `read_dir`; `join`, `dirname`, `basename`, `ext`, `is_abs`
  - `std::time` & `std::env`: `now_unix_ms`, `monotonic_ms`, `sleep_ms`; `get`, `get_or`, `temp_dir`, `cwd`, `os`, `arch`
  - `std::crypto`: `sha256_hex`, `sha256_bytes_hex`, `hmac_sha256_hex`, `constant_time_eq`, `hex_encode`, `hex_decode`
  - `std::log`: `info`, `warn`, `error`, `kv` (structured JSON lines)
  - `std::net` & `std::http`: `bind_free_port`, `tcp_exchange`, `tcp_listen_once`; `get`, `post_json`, `request`, `serve_once`
  - Supports both `std::mod::fn(...)` and direct `mod::fn(...)` with optional `use std::{...};`, automatic `&str`/`String` borrowing, conditional zero-bloat Rust 2024 emission, and full `--fast` interpreter parity.
- **Phase 3 (Shipped — Minimalism, Compatibility Promise, `blazar fix`, `blazar doc` & Golden Corpus):** Formalized `docs/lang/COMPATIBILITY.md`, enforced `blazar`, `edition`, and `profile = "core"` in `blazar.toml` (`E-COMPAT-001`..`003`), shipped `blazar fix`, `blazar doc` (including `blazar doc std::*`), `blazar version`, and locked a SHA-256-pinned v0.1 golden compatibility corpus (`tests/compat_golden.rs`).
- **Phase 4 (Shipped — `blazar bench`, `std::cli`, `std::sync`, `WaitGroup`, `AtomicU64` & `blazar mod tidy`):**
  - First-class contextual `bench "name" { ... }` blocks with `blazar bench [path] [--compiled|--fast] [--filter SUBSTR] [--iters N] [--json]` (compiled `-O3` with `std::hint::black_box` and 100ms auto-calibration, plus `--fast` interpreter mode).
  - Go-style `WaitGroup` (`WaitGroup::new()`, `.add(n)`, `.done()`, `.wait()`, `.clone()`) and lock-free `AtomicU64` (`AtomicU64::new(init)`, `.load()`, `.store(v)`, `.add(d)`, `.sub(d)`, `.cas(exp, new)`, `.clone()`) with conditional `#![forbid(unsafe_code)]` Rust 2024 emission and `--fast` parity.
  - `std::cli` (`args`, `arg`, `program_name`, `flag`, `flag_or`, `has_flag`, `stdin_read_line`, `stdin_read_all`) with `--fast` `-- <args>` parity, and `std::sync` (`available_parallelism`, `yield_now`).
  - `blazar mod tidy [--check] [path]` verifying `blazar.toml`, syncing `blazar.lock`, and flagging unused `[dependencies]` entries.
  - Full `blazar doc` and `blazar lsp` hover/completion support for `std::cli`, `std::sync`, `WaitGroup`, `AtomicU64`, and `bench`.
- **Phase 5 (Shipped — Cross-Machine Distribution):**
  - Dedicated public distribution repo [`razeenwasif/blazar`](https://github.com/razeenwasif/blazar) (synced via strict allowlist `tools/blazar/packaging/sync-public-repo.sh` excluding internal Baryon engines) plus GitHub Actions cross-platform release pipelines (`tools/blazar/packaging/release.yml` & `.github/workflows/blazar-release.yml`) building all 5 targets (`darwin-arm64`, `darwin-x64`, static musl `linux-x64` & `linux-arm64`, and `windows-x64`) + sorted `SHA256SUMS`.
  - One-line verified installers: POSIX `install.sh` (`curl -fsSL https://raw.githubusercontent.com/razeenwasif/blazar/main/install.sh | sh`) and Windows `install.ps1` verifying SHA-256 checksums, smoke-testing `blazar version`, installing atomically to `~/.local/bin/blazar`, and updating `$PATH`.
  - Auto-generated Homebrew formula (`Formula/blazar.rb` via `packaging/generate_formula.py`) supporting `brew tap razeenwasif/blazar https://github.com/razeenwasif/blazar && brew install razeenwasif/blazar/blazar`.
  - Zero-dependency `blazar upgrade [--check] [--version VER] [--repo OWNER/REPO] [--base-url URL] [--install-dir DIR] [--force] [--json]` with HTTPS enforcement, constant-time SHA-256 verification, symlink/tar-slip guards, staged `blazar version` verification, Homebrew-managed warning, and atomic binary replacement.
