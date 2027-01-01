# Blazar Compatibility Promise

> **Baseline:** Blazar `0.1` · **Edition:** `2026` · **Modeled on:** The Go 1 Compatibility Promise

## 1. Core Guarantee

Programs written to the **Blazar Core (`edition = "2026"`, `profile = "core"`)** specification will continue to compile and execute with unchanged observable behavior across all future `0.1.x` and `1.x` releases of the Blazar compiler.

Specifically, the following surfaces are **frozen**:

1. **Core Syntax & Semantics:** `struct`, `enum`, `trait`, `impl`, generics, `where`, `match` (exhaustive), `if`/`else`, `while`, `for a..b`, `let`/`let mut`, `return`, `break`, `continue`, tuple indexing (`.0`/`.1`), `Option`/`Result`/`Vec`/`Map`/`Bytes`/`String`.
   - **Integer Arithmetic Parity:** `+`, `-`, `*`, `+=`, `-=`, unary `-`, `/`, `%`, `<<`, and `>>` on `u64`/`i32`/`i64` trap on overflow, division by zero, `MIN / -1`, and out-of-range shifts identically across `--fast`, debug, `--release`, and `blazar bench` (`-C overflow-checks=on`). Explicit `.wrapping_{add,sub,mul}`, `.saturating_{add,sub}`, and `.checked_{add,sub,mul,div,rem}` provide intentional wrapping, saturating, or fallible math. External Rust hosts embedding emitted Blazar code (such as `native/baryon-native`) must enable `overflow-checks = true` in release profiles to preserve parity and use `checked_*` at `panic = "abort"` boundaries.
2. **Sync-First Concurrency:** `Chan<T>`, structured `scope { spawn { ... } }`, fair blocking `select { recv / timeout / default }`, LIFO `defer { ... }`, and native `test "name" { ... }` + `assert`/`assert_eq`/`println`.
3. **Contextual Keywords:** `defer`, `scope`, `spawn`, `select`, `test`, and `Chan` remain contextual so existing code using them as variable names continues to compile.
4. **Batteries-Included `std::*`:** Public function names, parameter counts, and return types in `std::{json, fs, path, time, env, crypto, log, net, http}` are additive-only within an edition.
5. **CLI & Tooling:** `blazar init|build|run|test|bench|mod tidy|vet|fmt|fix|doc|check|check-project|emit|emit-project|lock-project|lsp|version|upgrade` flags and JSON diagnostic envelopes remain backward-compatible.

## 2. Manifest Pinning (`blazar.toml`)

Every Blazar project can pin its compatibility contract explicitly:

```toml
[package]
name = "my_service"
version = "0.1.0"
blazar = "0.1"      # Minimum Blazar toolchain version (E-COMPAT-001 if compiler is older)
edition = "2026"    # Language edition (E-COMPAT-002 if unsupported)
profile = "core"    # "core" enforces unified minimalist grammar; "full" (default) permits legacy dialects
entry = "main.blz"
```

## 3. Stability Tiers

| Tier | Features | Guarantee |
|---|---|---|
| **Stable (`core`)** | Core types, generics, modules, sync concurrency, `std::*`, CLI | Protected by frozen golden corpus (`tests/fixtures/compat_v0_1/`) and differential interpreter/Rust parity. |
| **Legacy / Experimental (`full`)** | Single-file Phase 1–3a dialects (`view`/`region`, `domain`, `arena`, `linear`, `SoA`, `comptime`, `lines`, `snapshot`, `async_gen`) | Accepted by default for backward compatibility; rejected under `profile = "core"` (`E-COMPAT-003`) unless opted in under `[features]`. |

## 4. Permitted Exceptions (Matching Go 1)

Breaking a previously compiling program is permitted **only** for:
- **Soundness / memory-safety / concurrency-safety bugs** (e.g., closing a loophole that allowed a data race or leaked `spawn`).
- **Security vulnerabilities** (e.g., parser DoS, malformed JSON/HTTP smuggling).
- **Unspecified behavior & parity fixes** (e.g., iteration order of concurrent workers, internal `__blz_*` mangled Rust identifiers, unifying `--release` integer overflow trapping with `--fast`/debug, and explicitly classifying pre-existing `full`-only keywords such as `linear`).
- **Additive `std::*` methods or new `blazar vet` warnings.**

## 5. Automated Migrations (`blazar fix`)

Whenever a cleaner idiom or future edition transition is introduced, Blazar ships an automated, compile-verified rewriter (`blazar fix [--check] [--json] <path>`) that verifies compiled validity before writing any file.
