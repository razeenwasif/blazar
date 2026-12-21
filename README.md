# Blazar

A fast, safe, Go-inspired systems and scripting language that compiles to zero-`unsafe` Rust 2024 — with instant `--fast` interpretation, structured concurrency, a batteries-included zero-dependency standard library, and unified tooling in a single static binary.

## Install

### macOS & Linux (One-Line Installer)
```sh
curl -fsSL https://raw.githubusercontent.com/razeenwasif/blazar/main/install.sh | sh
```
Downloads the platform binary (`darwin-arm64`, `darwin-x64`, `linux-x64`, or `linux-arm64`), verifies its SHA-256 checksum against `SHA256SUMS`, installs to `~/.local/bin/blazar`, and updates your shell `PATH`.

### Homebrew (macOS & Linux)
```sh
brew tap razeenwasif/blazar https://github.com/razeenwasif/blazar
brew install razeenwasif/blazar/blazar
```

### Windows (PowerShell)
```powershell
irm https://raw.githubusercontent.com/razeenwasif/blazar/main/install.ps1 | iex
```

### Self-Upgrade
```sh
blazar upgrade --check   # Check for a newer release
blazar upgrade           # Download, verify SHA-256, smoke-test, and atomically replace
```

## Quick Start

```sh
blazar init hello
cd hello
blazar run --fast        # Instant sub-10ms execution (no rustc wait)
blazar test --fast       # Run `test "name" { ... }` blocks
blazar bench --compiled  # Run `-O3` microbenchmarks with black_box
blazar build --release   # Compile to a standalone native binary
blazar vet               # Static linter (W-VET-001..005)
blazar fmt --check .     # Canonical formatter
blazar doc std           # Built-in stdlib documentation
```

## Highlights

- **Structured Sync-First Concurrency:** `Chan<T>`, `scope { spawn { ... } }`, fair `select { recv / timeout / default }`, LIFO `defer { ... }`, `WaitGroup`, and lock-free `AtomicU64` — statically checked (`E-CONC-001..010`).
- **Batteries-Included Zero-Dep `std::*`:** `std::json`, `std::fs`, `std::path`, `std::time`, `std::env`, `std::crypto`, `std::log`, `std::net`, `std::http`, `std::cli`, and `std::sync` with full `--fast` interpreter and compiled Rust 2024 parity.
- **Safe Output Guarantee:** Generated Rust carries `#![forbid(unsafe_code)]` by default.
- **Unified Toolchain & LSP:** `init`, `build`, `run`, `test`, `bench`, `vet`, `fmt`, `fix`, `doc`, `mod tidy`, `lsp`, `version`, and `upgrade` in one binary.
- **Compatibility Promise:** See [`docs/lang/COMPATIBILITY.md`](docs/lang/COMPATIBILITY.md).

## Build from Source

Requires Rust (Edition 2024):
```sh
cd tools/blazar
cargo build --release --locked
./target/release/blazar version
```

## License

Apache-2.0 — see [LICENSE](LICENSE).
