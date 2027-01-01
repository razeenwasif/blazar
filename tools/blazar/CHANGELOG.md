# Blazar Changelog

## v0.2.0 (2027-01-01)

### Language & Compiler
- **Uniform Trapping Arithmetic (`T1.2`):** `-C overflow-checks=on` parity across `--fast`, debug, `--release`, `blazar bench`, and embedded Cargo hosts; `.wrapping_sub` and `.checked_mul` on `u64`/`i32`/`i64`; `linear` gated to `profile = "full"` (`E-COMPAT-003`).
- **Package Capability Ceilings (`Wave E1`):** `[package].caps = [...]` enforcement (`E-CAP-001` / `E-CAP-002`) and `blazar vet --strict-caps` (`W-CAP-001`).
- **Diagnostics v2 & Drift-Tested Skill (`Wave E2`):** Up to 25 errors per pass, caret/column spans, LSP UTF-16 `codeAction` quick-fixes, and `skills/blazar/SKILL.md`.
- **Tracked Queries & Canonical Cache (`Wave E3`):** Memoized `QueryDb` with early-cutoff `module_interface`, stable `blzm_<hash8>_` module prefixes, domain-separated SHA-256 `CacheKeyBuilder`, and atomic cache publication.
- **Refinement Types, Contracts & `@budget(...)` (`Wave E4B`):** `[pub] type Name = Base where pred` (`E-REFINE-001`/`002`), pure `requires`/`ensures` (`E-CONTRACT-001`/`002`, `--enforce-contracts`), and runtime `@budget(max_heap_allocs, max_buffer_copies, max_alloc_bytes)` (`E-BUDGET-001`/`002`, `--enforce-budgets`).
- **Singularity Dual-Body `asm fn` & Evidence-Gated `.S` Kernels (`Wave E5A/E5B`):** `[pub] asm fn ... kernel "bytes.sasm::<name>"` (`E-ASM-001`..`006`), `Bytes::find_json_escape`, zero-dep `core::arch::global_asm!` embedding in `blazar_simd` (Unix `aarch64` NEON + runtime CPUID-gated Unix `x86_64` AVX-512/AVX2), `count_byte` promoted on Unix `aarch64` per paired M6/M2 Pro benchmarks, and `BARYON_BLAZAR_ASM=auto|singularity|rust-simd|0`.

### Testing, Profiling & Concurrency
- **Deterministic `Tape`, Shrinking, Model Checking & `blazar profile` (`Wave E4A`):** Pure `std::testing` (`caps = []`) SplitMix64 `Tape`, `bt1_` replay, delta shrinking, `Model` BFS, 5-label `blazar test --json` verdicts, `--mutate` / `--mutate-file`, and `blazar profile` (`--against`, `--alloc`, `--self-profile`).
- **Interpreter-Only Deterministic Concurrency Scheduler (`Tier 2`):** Single-permit serialized scheduler (`--det-sched`, `--sched-policy pct|random|rr`, `--sched-trace` on `blazar test --fast` and `blazar run --fast`), starvation-free PCT depth-3, instant virtual clock, instant `E-SCHED-DEADLOCK` detection, and `bs1_<hex>` schedule+tape replay tokens.

## v0.1.0 (2026-12-21)

- Initial public release: Blazar Core (edition 2026) targeting safe Rust 2024 (`#![forbid(unsafe_code)]`), Go-style concurrency (`scope`/`spawn`, `Chan`, `select`, `WaitGroup`, `AtomicU64`), zero-dep `std::*`, unified CLI (`init`, `build`, `run`, `test`, `bench`, `fmt`, `fix`, `vet`, `doc`, `lsp`, `upgrade`), and 5-platform distribution.
