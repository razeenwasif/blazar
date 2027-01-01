//! Phase 1A: Go-style unified toolchain (`init`, `build`, `run`, `test`),
//! single-binary cross-compilation (`--target os/arch` / `BLAZAR_OS` + `BLAZAR_ARCH`),
//! direct `rustc` driver, and zero-dep SHA-256 content-addressed build cache.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use crate::cache::{
    atomic_copy_file, atomic_publish_file, CacheDomain, CacheKeyBuilder, bench_cache_key, default_cache_dir, next_temp_suffix,
    simd_rlib_cache_key, test_cache_key,
};
pub use crate::cache::sha256_hex;
use crate::interp;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub triple: String,
    pub static_crt: bool,
    pub strip_symbols: bool,
    pub exe_ext: &'static str,
}

/// Resolve Go-style `os/arch` shorthand or raw Rust target triple.
/// Precedence: explicit `--target` > `BLAZAR_OS` + `BLAZAR_ARCH` > host target (`None`).
pub fn resolve_target(cli_target: Option<&str>) -> Result<Option<TargetSpec>, String> {
    let raw = if let Some(t) = cli_target {
        t.to_string()
    } else if let (Ok(os), Ok(arch)) = (env::var("BLAZAR_OS"), env::var("BLAZAR_ARCH")) {
        format!("{os}/{arch}")
    } else if env::var("BLAZAR_OS").is_ok() || env::var("BLAZAR_ARCH").is_ok() {
        return Err(
            "set both `BLAZAR_OS` and `BLAZAR_ARCH` (e.g. BLAZAR_OS=linux BLAZAR_ARCH=amd64)"
                .into(),
        );
    } else {
        return Ok(None);
    };

    let spec = match raw.as_str() {
        "darwin/arm64" | "macos/arm64" => TargetSpec {
            triple: "aarch64-apple-darwin".into(),
            static_crt: false,
            strip_symbols: true,
            exe_ext: "",
        },
        "darwin/amd64" | "macos/amd64" => TargetSpec {
            triple: "x86_64-apple-darwin".into(),
            static_crt: false,
            strip_symbols: true,
            exe_ext: "",
        },
        "linux/amd64" | "linux/x86_64" => TargetSpec {
            triple: "x86_64-unknown-linux-musl".into(),
            static_crt: true,
            strip_symbols: true,
            exe_ext: "",
        },
        "linux/arm64" | "linux/aarch64" => TargetSpec {
            triple: "aarch64-unknown-linux-musl".into(),
            static_crt: true,
            strip_symbols: true,
            exe_ext: "",
        },
        "windows/amd64" | "windows/x86_64" => TargetSpec {
            triple: "x86_64-pc-windows-msvc".into(),
            static_crt: true,
            strip_symbols: false,
            exe_ext: ".exe",
        },
        "wasm/wasi" | "wasi/wasm32" => TargetSpec {
            triple: "wasm32-wasip1".into(),
            static_crt: false,
            strip_symbols: false,
            exe_ext: ".wasm",
        },
        other if other.contains('-') => TargetSpec {
            triple: other.to_string(),
            static_crt: other.contains("musl"),
            strip_symbols: !other.contains("windows"),
            exe_ext: if other.contains("windows") {
                ".exe"
            } else if other.contains("wasm") {
                ".wasm"
            } else {
                ""
            },
        },
        other => {
            return Err(format!(
                "unsupported target `{other}`; use `darwin/arm64`, `darwin/amd64`, `linux/amd64`, `linux/arm64`, `windows/amd64`, `wasm/wasi`, or a Rust target triple"
            ));
        }
    };
    Ok(Some(spec))
}

#[derive(Debug, Clone)]
pub struct BuildOptions {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub target: Option<TargetSpec>,
    pub release: bool,
    pub fast_codegen: bool,
    pub cache_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct BuildReport {
    pub output_path: PathBuf,
    pub cache_hit: bool,
    pub cache_key: String,
    pub elapsed_ms: u128,
}

/// Resolve default entry file if user passes a directory or omits path (like `go build`).
pub fn resolve_input_path(raw: Option<&Path>) -> Result<PathBuf, String> {
    let p = raw.unwrap_or_else(|| Path::new("."));
    if p.is_dir() {
        let manifest = p.join("blazar.toml");
        if manifest.is_file() {
            return Ok(manifest);
        }
        let main_blz = p.join("main.blz");
        if main_blz.is_file() {
            return Ok(main_blz);
        }
        return Err(format!(
            "no `blazar.toml` or `main.blz` found in `{}`",
            p.display()
        ));
    }
    if !p.exists() {
        return Err(format!("path `{}` does not exist", p.display()));
    }
    Ok(p.to_path_buf())
}

pub fn init_project(dir: &Path, name: Option<&str>) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let manifest_path = dir.join("blazar.toml");
    if manifest_path.exists() {
        return Err(format!("`{}` already exists", manifest_path.display()));
    }
    let pkg_name = name
        .map(String::from)
        .or_else(|| {
            dir.file_name()
                .and_then(|s| s.to_str())
                .map(sanitize_pkg_name)
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "blazar_app".into());

    let toml = format!(
        "[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\ncaps = [\"stdout\", \"threads\"]\nentry = \"main.blz\"\n"
    );
    let main_blz = r#"// Generated by `blazar init`

pub fn greet(who: &str) -> String {
    let mut out = String::from("hello, ");
    out.push_str(who);
    return out;
}

pub fn main() {
    let ch: Chan<String> = Chan::new(2);
    scope {
        spawn {
            ch.send(greet("blazar"));
        }
    }
    ch.close();
    match ch.recv() {
        Some(msg) => { println(msg); }
        None => {}
    }
}

test "greet works" {
    assert_eq(greet("go"), String::from("hello, go"));
}
"#;
    fs::write(&manifest_path, toml).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    fs::write(dir.join("main.blz"), main_blz).map_err(|e| format!("main.blz: {e}"))?;
    let lock = crate::generate_lockfile(&manifest_path)
        .map_err(|e| format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message))?;
    fs::write(dir.join("blazar.lock"), lock).map_err(|e| format!("blazar.lock: {e}"))?;
    Ok(manifest_path)
}

fn sanitize_pkg_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if ch == '-' {
            out.push('_');
        }
    }
    if out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn ensure_target_installed(triple: &str) -> Result<(), String> {
    let out = Command::new("rustc")
        .args(["--print", "target-libdir", "--target", triple])
        .output()
        .map_err(|e| format!("failed to invoke `rustc`: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "target `{triple}` is unavailable. Install it with:\n  rustup target add {triple}"
        ));
    }
    let libdir = PathBuf::from(String::from_utf8_lossy(&out.stdout).trim());
    if !libdir.is_dir() {
        return Err(format!(
            "Rust stdlib for target `{triple}` is not installed (missing {}). Run:\n  rustup target add {triple}",
            libdir.display()
        ));
    }
    Ok(())
}

fn rustc_supports_cranelift() -> bool {
    Command::new("rustc")
        .args(["-Z", "help"])
        .output()
        .ok()
        .is_some_and(|o| {
            o.status.success() && String::from_utf8_lossy(&o.stdout).contains("codegen-backend")
        })
}

const BLZ_BUDGET_GLOBAL_ALLOC_RT: &str = r#"mod __blz_budget_rt {
    use ::std::alloc::{GlobalAlloc, Layout, System};
    use ::std::cell::Cell;

    struct __BlzBudgetAlloc;
    ::std::thread_local! {
        static ACTIVE: Cell<usize> = const { Cell::new(0) };
        static PAUSED: Cell<usize> = const { Cell::new(0) };
        static ALLOCS: Cell<u64> = const { Cell::new(0) };
        static BYTES: Cell<u64> = const { Cell::new(0) };
        static COPIES: Cell<u64> = const { Cell::new(0) };
    }

    #[inline]
    fn is_tracking() -> bool {
        ACTIVE.try_with(|a| a.get() > 0).unwrap_or(false)
            && PAUSED.try_with(|p| p.get() == 0).unwrap_or(false)
    }

    #[inline]
    fn record_alloc(bytes: u64) {
        if is_tracking() {
            let _ = ALLOCS.try_with(|c| c.set(c.get().saturating_add(1)));
            let _ = BYTES.try_with(|b| b.set(b.get().saturating_add(bytes)));
        }
    }

    unsafe impl GlobalAlloc for __BlzBudgetAlloc {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc(layout) };
            if !ptr.is_null() {
                record_alloc(layout.size() as u64);
            }
            ptr
        }
        unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
            let ptr = unsafe { System.alloc_zeroed(layout) };
            if !ptr.is_null() {
                record_alloc(layout.size() as u64);
            }
            ptr
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
            if !new_ptr.is_null() && new_size > layout.size() {
                record_alloc((new_size - layout.size()) as u64);
            }
            new_ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            unsafe { System.dealloc(ptr, layout) }
        }
    }

    #[global_allocator]
    static __BLZ_BUDGET_ALLOC: __BlzBudgetAlloc = __BlzBudgetAlloc;

    pub struct PauseGuard;
    impl Drop for PauseGuard {
        fn drop(&mut self) {
            let _ = PAUSED.try_with(|p| p.set(p.get().saturating_sub(1)));
        }
    }
    pub fn pause() -> PauseGuard {
        let _ = PAUSED.try_with(|p| p.set(p.get().saturating_add(1)));
        PauseGuard
    }
    pub fn note_copy() {
        if is_tracking() {
            let _ = COPIES.try_with(|c| c.set(c.get().saturating_add(1)));
        }
    }
    pub struct BudgetGuard {
        fn_name: &'static str,
        max_allocs: Option<u64>,
        max_copies: Option<u64>,
        max_bytes: Option<u64>,
        start_allocs: u64,
        start_copies: u64,
        start_bytes: u64,
    }
    pub fn enter(
        fn_name: &'static str,
        max_allocs: Option<u64>,
        max_copies: Option<u64>,
        max_bytes: Option<u64>,
    ) -> BudgetGuard {
        let start_allocs = ALLOCS.try_with(Cell::get).unwrap_or(0);
        let start_copies = COPIES.try_with(Cell::get).unwrap_or(0);
        let start_bytes = BYTES.try_with(Cell::get).unwrap_or(0);
        let _ = ACTIVE.try_with(|a| a.set(a.get().saturating_add(1)));
        BudgetGuard {
            fn_name,
            max_allocs,
            max_copies,
            max_bytes,
            start_allocs,
            start_copies,
            start_bytes,
        }
    }
    impl Drop for BudgetGuard {
        fn drop(&mut self) {
            let _ = ACTIVE.try_with(|a| a.set(a.get().saturating_sub(1)));
            if ::std::thread::panicking() {
                return;
            }
            let used_allocs = ALLOCS.try_with(Cell::get).unwrap_or(0).saturating_sub(self.start_allocs);
            let used_copies = COPIES.try_with(Cell::get).unwrap_or(0).saturating_sub(self.start_copies);
            let used_bytes = BYTES.try_with(Cell::get).unwrap_or(0).saturating_sub(self.start_bytes);
            if let Some(lim) = self.max_allocs {
                if used_allocs > lim {
                    let _p = pause();
                    panic!(
                        "E-BUDGET-001: budget exceeded in `{}`: heap_allocs = {} > limit {}",
                        self.fn_name, used_allocs, lim
                    );
                }
            }
            if let Some(lim) = self.max_copies {
                if used_copies > lim {
                    let _p = pause();
                    panic!(
                        "E-BUDGET-001: budget exceeded in `{}`: buffer_copies = {} > limit {}",
                        self.fn_name, used_copies, lim
                    );
                }
            }
            if let Some(lim) = self.max_bytes {
                if used_bytes > lim {
                    let _p = pause();
                    panic!(
                        "E-BUDGET-001: budget exceeded in `{}`: alloc_bytes = {} > limit {}",
                        self.fn_name, used_bytes, lim
                    );
                }
            }
        }
    }
}
"#;

fn wrap_executable_source(
    emitted_rs: &str,
    has_main_fn: bool,
    with_budget_alloc: bool,
) -> Result<String, String> {
    if !has_main_fn {
        return Err("cannot build executable: no `fn main()` found".into());
    }
    // Emitted Blazar code defines `pub fn main() ...` or `fn main() ...` (or returns a value).
    // If `main` returns a non-unit value, wrap inside a tiny module so Rust's `fn main()` accepts it cleanly!
    let mut wrapped = String::with_capacity(emitted_rs.len() + 2560);
    let body = strip_leading_forbid_unsafe(emitted_rs);
    if with_budget_alloc {
        wrapped.push_str("#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
        wrapped.push_str(BLZ_BUDGET_GLOBAL_ALLOC_RT);
        wrapped.push_str("#[forbid(unsafe_code)]\nmod __blz_app {\n");
    } else {
        wrapped.push_str("#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
        wrapped.push_str("mod __blz_app {\n");
    }
    wrapped.push_str(body);
    wrapped.push_str("\n    pub fn __blz_call_main() { let _ = main(); }\n}\nfn main() { __blz_app::__blz_call_main(); }\n");
    Ok(wrapped)
}

fn derive_output_path(input: &Path, target: Option<&TargetSpec>) -> PathBuf {
    let stem = if input.file_name().and_then(|s| s.to_str()) == Some("blazar.toml") {
        input
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            .unwrap_or("blazar_app")
    } else {
        input
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("blazar_app")
    };
    let ext = target.map(|t| t.exe_ext).unwrap_or("");
    PathBuf::from(format!("{stem}{ext}"))
}

pub(crate) const BLAZAR_SIMD_LIB_SRC: &str = include_str!("../simd/src/lib.rs");
pub(crate) const BLAZAR_SIMD_SPECS_SRC: &str = include_str!("../simd/src/specs.rs");
pub(crate) const BLAZAR_SIMD_KERNELS_SRC: &str = include_str!("../simd/src/kernels.rs");
pub(crate) const BLAZAR_SIMD_SINGULARITY_ASM_SRC: &str =
    include_str!("../simd/src/singularity_asm.rs");

pub(crate) const BLAZAR_SIMD_FILES: &[(&str, &str)] = &[
    ("lib.rs", BLAZAR_SIMD_LIB_SRC),
    ("specs.rs", BLAZAR_SIMD_SPECS_SRC),
    ("kernels.rs", BLAZAR_SIMD_KERNELS_SRC),
    ("singularity_asm.rs", BLAZAR_SIMD_SINGULARITY_ASM_SRC),
];

/// Canonical SHA-256 fingerprint across every source file in `tools/blazar/simd/src/`.
pub(crate) fn blazar_simd_fingerprint() -> &'static str {
    static DIGEST: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DIGEST.get_or_init(|| {
        let mut kb = CacheKeyBuilder::new(CacheDomain::SimdRlibV2);
        for (name, content) in BLAZAR_SIMD_FILES {
            kb.field("file", name).field("content", content);
        }
        kb.finish_hex()
    })
}

fn ensure_blazar_simd_rlib(
    cache_dir: &Path,
    target: Option<&TargetSpec>,
    release: bool,
) -> Result<PathBuf, String> {
    let simd_fp = blazar_simd_fingerprint();
    let simd_key = simd_rlib_cache_key(target, release, simd_fp);
    let rlib = cache_dir.join(format!("libblazar_simd-{simd_key}.rlib"));
    if rlib.is_file() {
        return Ok(rlib);
    }
    let suffix = next_temp_suffix();
    let src_dir = cache_dir.join(format!("blazar_simd-{simd_key}-{suffix}"));
    let tmp_rlib = cache_dir.join(format!("libblazar_simd-{simd_key}-{suffix}.rlib"));
    fs::create_dir_all(&src_dir).map_err(|e| format!("create blazar_simd dir: {e}"))?;
    for (name, content) in BLAZAR_SIMD_FILES {
        if let Err(e) = fs::write(src_dir.join(name), content) {
            let _ = fs::remove_dir_all(&src_dir);
            return Err(format!("write blazar_simd {name}: {e}"));
        }
    }
    let lib_path = src_dir.join("lib.rs");
    let mut cmd = Command::new("rustc");
    cmd.arg("--edition=2024")
        .arg("--crate-type=rlib")
        .arg("--crate-name=blazar_simd")
        .args(["-C", "opt-level=3", "-C", "overflow-checks=on"])
        .arg("-o")
        .arg(&tmp_rlib)
        .arg(&lib_path);
    if let Some(t) = target {
        cmd.arg("--target").arg(&t.triple);
        if t.static_crt {
            cmd.args(["-C", "target-feature=+crt-static"]);
        }
    }
    let output = cmd
        .output()
        .map_err(|e| {
            let _ = fs::remove_dir_all(&src_dir);
            format!("failed to invoke `rustc` for blazar_simd: {e}")
        })?;
    let _ = fs::remove_dir_all(&src_dir);
    if !output.status.success() {
        let _ = fs::remove_file(&tmp_rlib);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("rustc blazar_simd build failed:\n{stderr}"));
    }
    atomic_publish_file(&tmp_rlib, &rlib)?;
    Ok(rlib)
}

pub(crate) fn attach_blazar_simd_if_needed(
    cmd: &mut Command,
    source: &str,
    cache_dir: &Path,
    target: Option<&TargetSpec>,
    release: bool,
) -> Result<(), String> {
    if source.contains("::blazar_simd::") {
        let rlib = ensure_blazar_simd_rlib(cache_dir, target, release)?;
        let mut arg = std::ffi::OsString::from("blazar_simd=");
        arg.push(rlib.as_os_str());
        cmd.arg("--extern").arg(arg);
    }
    Ok(())
}

fn format_exit_status(status: &std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        format!("exit code {code}")
    } else {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(sig) = status.signal() {
                return format!("signal {sig}");
            }
        }
        "terminated by signal".to_string()
    }
}

fn format_stderr_note(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let max_bytes = 400;
    let excerpt = if trimmed.len() <= max_bytes {
        trimmed
    } else {
        let mut s = trimmed.len() - max_bytes;
        while s < trimmed.len() && !trimmed.is_char_boundary(s) {
            s += 1;
        }
        &trimmed[s..]
    };
    format!(": {excerpt}")
}

/// Canonical SHA-256 build cache key covering every artifact-affecting codegen flag.
pub fn build_cache_key(
    release: bool,
    fast_codegen: bool,
    target: Option<&TargetSpec>,
    cranelift_active: bool,
    wrapped_source: &str,
) -> String {
    let simd_src = wrapped_source
        .contains("::blazar_simd::")
        .then_some(blazar_simd_fingerprint());
    crate::cache::build_cache_key(
        release,
        fast_codegen,
        target,
        cranelift_active,
        wrapped_source,
        simd_src,
    )
}

pub fn build_binary(opts: &BuildOptions) -> Result<BuildReport, String> {
    build_binary_with_enforcement(opts, !opts.release, false)
}

pub fn build_binary_with_enforcement(
    opts: &BuildOptions,
    enforce_contracts: bool,
    enforce_budgets: bool,
) -> Result<BuildReport, String> {
    build_binary_inner(opts, true, enforce_contracts, enforce_budgets)
}

fn build_binary_inner(
    opts: &BuildOptions,
    materialize_output: bool,
    enforce_contracts: bool,
    enforce_budgets: bool,
) -> Result<BuildReport, String> {
    let start = Instant::now();
    let program = crate::check_program_path(&opts.input)?;
    let has_main = program
        .generics
        .mono
        .functions
        .iter()
        .any(|f| f.mangled_name == "main");
    let has_budgets = enforce_budgets && crate::program_has_budgets(&program);
    let emitted = crate::emit_checked_program_with_options(
        &program,
        crate::EmitOptions {
            include_tests: false,
            include_benches: false,
            enforce_contracts,
            enforce_budgets,
            budget_external_alloc: has_budgets,
            verify_asm_parity: false,
        },
    );
    let wrapped = wrap_executable_source(&emitted, has_main, has_budgets)?;

    if let Some(t) = &opts.target {
        ensure_target_installed(&t.triple)?;
    }

    let use_cranelift = !opts.release && opts.fast_codegen && rustc_supports_cranelift();
    let strip_symbols = opts.release && opts.target.as_ref().is_none_or(|t| t.strip_symbols);
    let cache_key = build_cache_key(
        opts.release,
        opts.fast_codegen,
        opts.target.as_ref(),
        use_cranelift,
        &wrapped,
    );

    let cache_dir = opts.cache_dir.clone().unwrap_or_else(default_cache_dir);
    fs::create_dir_all(&cache_dir).map_err(|e| format!("cache dir: {e}"))?;
    let ext = opts.target.as_ref().map(|t| t.exe_ext).unwrap_or("");
    let cached_bin = cache_dir.join(format!("bin-{cache_key}{ext}"));
    let out_path = if materialize_output {
        opts.output
            .clone()
            .unwrap_or_else(|| derive_output_path(&opts.input, opts.target.as_ref()))
    } else {
        cached_bin.clone()
    };

    let cache_hit = cached_bin.is_file();
    if !cache_hit {
        let suffix = next_temp_suffix();
        let src_file = cache_dir.join(format!("src-{cache_key}-{suffix}.rs"));
        let tmp_bin = cache_dir.join(format!("bin-{cache_key}-{suffix}.tmp{ext}"));
        fs::write(&src_file, &wrapped).map_err(|e| format!("write cache rs: {e}"))?;
        let mut cmd = Command::new("rustc");
        cmd.arg("--edition=2024")
            .arg("--crate-type=bin")
            .arg("--crate-name=blazar_bin")
            .args(["-C", "overflow-checks=on"])
            .arg("-o")
            .arg(&tmp_bin)
            .arg(&src_file);
        if let Err(e) = attach_blazar_simd_if_needed(
            &mut cmd,
            &wrapped,
            &cache_dir,
            opts.target.as_ref(),
            opts.release,
        ) {
            let _ = fs::remove_file(&src_file);
            return Err(e);
        }
        if let Some(t) = &opts.target {
            cmd.arg("--target").arg(&t.triple);
            if t.static_crt {
                cmd.args(["-C", "target-feature=+crt-static"]);
            }
        }
        if strip_symbols {
            cmd.args(["-C", "strip=symbols"]);
        }
        if opts.release {
            cmd.args(["-C", "opt-level=3", "-C", "lto=thin"]);
        } else {
            cmd.args(["-C", "opt-level=0", "-C", "debuginfo=0"]);
            if use_cranelift {
                cmd.args(["-Z", "codegen-backend=cranelift"]);
            }
        }
        let output = cmd.output();
        let _ = fs::remove_file(&src_file);
        let output = output.map_err(|e| {
            let _ = fs::remove_file(&tmp_bin);
            format!("failed to invoke `rustc`: {e}")
        })?;
        if !output.status.success() {
            let _ = fs::remove_file(&tmp_bin);
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("rustc build failed:\n{stderr}"));
        }
        atomic_publish_file(&tmp_bin, &cached_bin)?;
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("output dir: {e}"))?;
    }
    if cached_bin != out_path {
        atomic_copy_file(&cached_bin, &out_path)?;
    }
    Ok(BuildReport {
        output_path: out_path,
        cache_hit,
        cache_key,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

pub fn run_program(input: &Path, fast: bool, extra_args: &[String]) -> Result<(), String> {
    run_program_with_enforcement(input, fast, extra_args, false, true, false)
}

pub fn run_program_with_enforcement(
    input: &Path,
    fast: bool,
    extra_args: &[String],
    release: bool,
    enforce_contracts: bool,
    enforce_budgets: bool,
) -> Result<(), String> {
    if fast {
        crate::stdlib::set_interp_cli_args(Some(extra_args.to_vec()));
        let res = interp::run_main_project_with_options(
            input,
            true,
            enforce_contracts,
            enforce_budgets,
        );
        crate::stdlib::set_interp_cli_args(None);
        let _ = res?;
        return Ok(());
    }
    let cache_dir = default_cache_dir();
    let opts = BuildOptions {
        input: input.to_path_buf(),
        output: None,
        target: None,
        release,
        fast_codegen: !release,
        cache_dir: Some(cache_dir),
    };
    let report = build_binary_inner(&opts, false, enforce_contracts, enforce_budgets)?;
    let status = Command::new(&report.output_path)
        .args(extra_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .map_err(|e| format!("failed to run `{}`: {e}", report.output_path.display()))?;
    if !status.success() {
        return Err(format!(
            "program exited with status {}",
            status.code().unwrap_or(1)
        ));
    }
    Ok(())
}

pub fn run_tests(
    input: &Path,
    fast: bool,
    filter: Option<&str>,
) -> Result<Vec<interp::TestRunResult>, String> {
    let opts = crate::testing::TestOptions {
        fast,
        filter: filter.map(String::from),
        ..crate::testing::TestOptions::default()
    };
    let report = run_tests_with_options(input, &opts)?;
    Ok(report
        .tests
        .iter()
        .filter(|t| t.verdict != crate::testing::TestVerdict::Skipped)
        .map(crate::testing::TestCaseReport::to_legacy)
        .collect())
}

/// Strip only leading `#![forbid(unsafe_code)]` crate attributes emitted at the top of generated
/// Rust sources, never modifying `#![forbid(unsafe_code)]` inside user string literals.
pub(crate) fn strip_leading_forbid_unsafe(mut src: &str) -> &str {
    loop {
        let trimmed = src.trim_start_matches([' ', '\t', '\r', '\n']);
        if let Some(rest) = trimmed.strip_prefix("#![forbid(unsafe_code)]") {
            src = rest;
        } else {
            return src;
        }
    }
}

fn run_command_with_timeout(
    cmd: &mut Command,
    timeout_ms: u64,
) -> Result<(Vec<u8>, Vec<u8>, Option<std::process::ExitStatus>, bool), String> {
    use std::io::Read as _;
    use std::process::Stdio;
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to execute test binary: {e}"))?;
    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = out_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });
    let err_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut r) = err_pipe.take() {
            let _ = r.read_to_end(&mut buf);
        }
        buf
    });

    let deadline = if timeout_ms > 0 {
        Some(std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms))
    } else {
        None
    };

    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if let Some(dl) = deadline
                    && std::time::Instant::now() >= dl
                {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("wait on test binary: {e}"));
            }
        }
    };

    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok((stdout, stderr, status, timed_out))
}

pub fn run_tests_with_options(
    input: &Path,
    opts: &crate::testing::TestOptions,
) -> Result<crate::testing::TestSuiteReport, String> {
    // Validate replay token up front in both modes so invalid tokens fail cleanly.
    if let Some(tok) = &opts.replay {
        if tok.trim().starts_with("bs1_") {
            crate::sched::decode_sched_replay_token(tok)?;
        } else {
            crate::testing::decode_replay_token(tok)?;
        }
    }
    if !opts.fast
        && (opts.det_sched
            || opts.replay.as_deref().is_some_and(|t| t.trim().starts_with("bs1_")))
    {
        return Err(
            "`--det-sched` and `bs1_` schedule replay are supported only in `--fast` (interpreter) mode; `--compiled` lowers to native OS threads".into(),
        );
    }
    if opts.fast {
        let program = crate::check_program_path(input)?;
        return crate::testing::run_tests_interp_with_options(&program.generics.mono, opts);
    }
    let program = crate::check_program_path(input)?;
    let filter = opts.filter.as_deref();
    let mut selected: Vec<(String, String)> = Vec::new();
    let mut skipped_names: Vec<String> = Vec::new();
    for (idx, t) in program.generics.mono.tests.iter().enumerate() {
        if filter.is_none_or(|f| t.name.contains(f)) {
            selected.push((t.name.clone(), format!("__blz_test_{idx}")));
        } else {
            skipped_names.push(t.name.clone());
        }
    }
    for f in &program.generics.mono.functions {
        if f.mangled_name.starts_with("test_") && f.params.is_empty() {
            if filter.is_none_or(|flt| f.mangled_name.contains(flt)) {
                selected.push((f.mangled_name.clone(), f.mangled_name.clone()));
            } else {
                skipped_names.push(f.mangled_name.clone());
            }
        }
    }
    if selected.is_empty() {
        let skipped = skipped_names
            .into_iter()
            .map(|name| crate::testing::TestCaseReport {
                name,
                verdict: crate::testing::TestVerdict::Skipped,
                cases_run: 0,
                duration_us: 0,
                replay_token: None,
                error: None,
                stdout: Vec::new(),
                schedule_trace: Vec::new(),
            })
            .collect();
        return Ok(crate::testing::TestSuiteReport::from_cases(
            "compiled",
            opts.seed,
            opts.cases.max(1),
            skipped,
        ));
    }
    let has_budgets = crate::program_has_budgets(&program);
    let raw_body = crate::emit_checked_program_with_options(
        &program,
        crate::EmitOptions {
            include_tests: true,
            include_benches: false,
            enforce_contracts: true,
            enforce_budgets: true,
            budget_external_alloc: has_budgets,
            verify_asm_parity: true,
        },
    );
    let body = strip_leading_forbid_unsafe(&raw_body);
    let uses_testing = body.contains("mod __blz_std_testing");
    let mut harness = String::with_capacity(body.len() + 6144);
    if has_budgets {
        harness.push_str("#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
        harness.push_str(BLZ_BUDGET_GLOBAL_ALLOC_RT);
        harness.push_str("#[forbid(unsafe_code)]\nmod __blz_t {\n");
    } else {
        harness.push_str("#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
        harness.push_str("mod __blz_t {\n");
    }
    harness.push_str(body);
    harness.push_str(
        r#"
    fn __blz_panic_msg(payload: Box<dyn ::std::any::Any + Send>) -> String {
        let raw = if let Some(s) = payload.downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = payload.downcast_ref::<String>() {
            s.clone()
        } else {
            "panic / assertion failed".to_string()
        };
        raw.replace('\t', " ").replace('\n', " | ").replace('\r', "")
    }
    fn __blz_failure_sig(msg: &str) -> (u8, String) {
        let lower = msg.to_ascii_lowercase();
        let kind: u8 = if lower.starts_with("timeout:") || lower.contains("timed out") {
            3
        } else if lower.starts_with("assertion failed")
            || lower.starts_with("assert_eq failed")
            || lower.starts_with("model invariant failed")
            || lower.starts_with("e-contract-001")
            || lower.starts_with("e-budget-001")
        {
            1
        } else if lower.contains("overflow")
            || lower.contains("divide by zero")
            || lower.contains("division by zero")
            || lower.contains("divisor of zero")
            || lower.contains("remainder by zero")
            || lower.contains("remainder of zero")
            || lower.contains("attempt to shift")
            || lower.contains("shift overflow")
            || lower.contains("index out of bounds")
            || lower.contains("stack overflow")
        {
            2
        } else {
            1
        };
        let first_line = msg.lines().next().unwrap_or(msg).trim();
        let prefix = if let Some((h, _)) = first_line.split_once(" (depth=") {
            h
        } else if let Some((h, _)) = first_line.split_once(':') {
            h
        } else {
            first_line
        };
        (kind, prefix.trim().to_string())
    }
"#,
    );
    if uses_testing {
        harness.push_str(
            r#"
    fn __blz_shrink_tape<F: FnMut(&[u8]) -> bool>(initial: &[u8], mut fails: F) -> Vec<u8> {
        let mut best = initial.to_vec();
        let mut steps = 0usize;
        if !best.is_empty() && steps < 256 {
            steps += 1;
            if fails(&[]) { return Vec::new(); }
        }
        let mut chunk = (best.len() / 2).max(1);
        while !best.is_empty() && steps < 256 {
            let mut removed = false;
            let mut pos = 0usize;
            while pos < best.len() && steps < 256 {
                let end = (pos + chunk).min(best.len());
                if pos == 0 && end == best.len() { break; }
                let mut cand = Vec::with_capacity(best.len() - (end - pos));
                cand.extend_from_slice(&best[..pos]);
                cand.extend_from_slice(&best[end..]);
                steps += 1;
                if fails(&cand) {
                    best = cand;
                    removed = true;
                } else {
                    pos += chunk;
                }
            }
            if !removed {
                if chunk == 1 { break; }
                chunk = (chunk / 2).max(1);
            } else {
                chunk = chunk.min(best.len().max(1));
            }
        }
        for idx in 0..best.len() {
            if steps >= 256 { break; }
            let orig = best[idx];
            if orig == 0 { continue; }
            best[idx] = 0;
            steps += 1;
            if fails(&best) { continue; }
            best[idx] = orig;
            let mut lo = 0u8;
            let mut hi = orig;
            while lo + 1 < hi && steps < 256 {
                let mid = lo + (hi - lo) / 2;
                best[idx] = mid;
                steps += 1;
                if fails(&best) { hi = mid; } else { lo = mid; best[idx] = hi; }
            }
            best[idx] = hi;
        }
        best
    }

    fn __blz_run_one<F: Fn() + ::std::panic::RefUnwindSafe>(
        idx: usize,
        nonce: &str,
        seed: u64,
        cases: u64,
        replay: Option<&[u8]>,
        f: F,
    ) -> bool {
        println!("\n{nonce}__BLZ_TEST_BEGIN\t{idx}");
        let _ = ::std::io::Write::flush(&mut ::std::io::stdout());
        let start = ::std::time::Instant::now();
        let total = if replay.is_some() { 1 } else { cases.max(1) };
        for c in 0..total {
            let bytes = match replay {
                Some(rb) => rb.to_vec(),
                None => __blz_std_testing::__blz_generate_case_bytes(seed, c, 256),
            };
            __blz_std_testing::__blz_reset(bytes);
            let res = ::std::panic::catch_unwind(|| f());
            let used = __blz_std_testing::__blz_was_used();
            match res {
                Ok(()) => {
                    if !used {
                        let us = start.elapsed().as_micros();
                        println!("\n{nonce}__BLZ_TEST_PASS\t{idx}\t{us}\t{}", c + 1);
                        let _ = ::std::io::Write::flush(&mut ::std::io::stdout());
                        return true;
                    }
                }
                Err(payload) => {
                    let msg = __blz_panic_msg(payload);
                    let orig_sig = __blz_failure_sig(&msg);
                    let tok = if used {
                        let consumed = __blz_std_testing::__blz_consumed();
                        let shrunk = if replay.is_some() {
                            consumed
                        } else {
                            __blz_shrink_tape(&consumed, |cand| {
                                __blz_std_testing::__blz_reset(cand.to_vec());
                                match ::std::panic::catch_unwind(|| f()) {
                                    Ok(()) => false,
                                    Err(p2) => __blz_failure_sig(&__blz_panic_msg(p2)) == orig_sig,
                                }
                            })
                        };
                        __blz_std_testing::__blz_encode_token(&shrunk)
                    } else {
                        String::new()
                    };
                    let us = start.elapsed().as_micros();
                    println!("\n{nonce}__BLZ_TEST_FAIL\t{idx}\t{us}\t{}\t{tok}\t{msg}", c + 1);
                    let _ = ::std::io::Write::flush(&mut ::std::io::stdout());
                    return false;
                }
            }
        }
        let us = start.elapsed().as_micros();
        println!("\n{nonce}__BLZ_TEST_PASS\t{idx}\t{us}\t{total}");
        let _ = ::std::io::Write::flush(&mut ::std::io::stdout());
        true
    }
"#,
        );
    }
    harness.push_str(
        "\n    pub fn __blz_run_all_tests() -> usize {\n        let __blz_nonce = ::std::env::var(\"BLAZAR_TEST_NONCE\").unwrap_or_default();\n",
    );
    if uses_testing {
        harness.push_str(
            "        let __blz_seed: u64 = ::std::env::var(\"BLAZAR_TEST_SEED\").ok().and_then(|s| s.parse().ok()).unwrap_or(0x5EED_B1A2);\n        let __blz_cases: u64 = ::std::env::var(\"BLAZAR_TEST_CASES\").ok().and_then(|s| s.parse().ok()).unwrap_or(1);\n        let __blz_replay: Option<Vec<u8>> = ::std::env::var(\"BLAZAR_TEST_REPLAY\").ok().filter(|s| !s.is_empty()).map(|t| __blz_std_testing::__blz_decode_token(&t).expect(\"valid replay token\"));\n",
        );
    }
    harness.push_str("        let mut failed = 0usize;\n");
    for (idx, (_display_name, fn_ident)) in selected.iter().enumerate() {
        if uses_testing {
            harness.push_str(&format!(
                "        if !__blz_run_one({idx}, &__blz_nonce, __blz_seed, __blz_cases, __blz_replay.as_deref(), || {{ let _ = {fn_ident}(); }}) {{ failed += 1; }}\n"
            ));
        } else {
            harness.push_str(&format!(
                "        {{\n            println!(\"\\n{{__blz_nonce}}__BLZ_TEST_BEGIN\\t{idx}\");\n            let _ = ::std::io::Write::flush(&mut ::std::io::stdout());\n            let __s = ::std::time::Instant::now();\n            let __r = ::std::panic::catch_unwind(|| {{ let _ = {fn_ident}(); }});\n            let __us = __s.elapsed().as_micros();\n            match __r {{\n                Ok(()) => println!(\"\\n{{__blz_nonce}}__BLZ_TEST_PASS\\t{idx}\\t{{__us}}\\t1\"),\n                Err(__p) => {{ failed += 1; let __m = __blz_panic_msg(__p); println!(\"\\n{{__blz_nonce}}__BLZ_TEST_FAIL\\t{idx}\\t{{__us}}\\t1\\t\\t{{__m}}\"); }}\n            }}\n            let _ = ::std::io::Write::flush(&mut ::std::io::stdout());\n        }}\n"
            ));
        }
    }
    harness.push_str("        failed\n    }\n}\nfn main() { if __blz_t::__blz_run_all_tests() > 0 { ::std::process::exit(1); } }\n");

    let simd_src = harness
        .contains("::blazar_simd::")
        .then_some(blazar_simd_fingerprint());
    let key = test_cache_key(&harness, simd_src);
    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("cache dir: {e}"))?;
    let exe = std::env::consts::EXE_SUFFIX;
    let bin = cache_dir.join(format!("test-{key}{exe}"));
    if !bin.is_file() {
        let suffix = next_temp_suffix();
        let rs = cache_dir.join(format!("test-{key}-{suffix}.rs"));
        let tmp_bin = cache_dir.join(format!("test-{key}-{suffix}.tmp{exe}"));
        fs::write(&rs, &harness).map_err(|e| format!("write test harness: {e}"))?;
        let mut cmd = Command::new("rustc");
        cmd.args([
            "--edition=2024",
            "--crate-type=bin",
            "--crate-name=blazar_test",
            "-C",
            "opt-level=0",
            "-C",
            "debuginfo=0",
            "-C",
            "overflow-checks=on",
            "-o",
        ])
        .arg(&tmp_bin)
        .arg(&rs);
        if let Err(e) = attach_blazar_simd_if_needed(&mut cmd, &harness, &cache_dir, None, false) {
            let _ = fs::remove_file(&rs);
            return Err(e);
        }
        let out = cmd.output();
        let _ = fs::remove_file(&rs);
        let out = out.map_err(|e| {
            let _ = fs::remove_file(&tmp_bin);
            format!("failed to invoke `rustc`: {e}")
        })?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp_bin);
            return Err(format!(
                "rustc test build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        atomic_publish_file(&tmp_bin, &bin)?;
    }
    let nonce = format!("blz-{}-", next_temp_suffix());
    let begin_prefix = format!("{nonce}__BLZ_TEST_BEGIN\t");
    let pass_prefix = format!("{nonce}__BLZ_TEST_PASS\t");
    let fail_prefix = format!("{nonce}__BLZ_TEST_FAIL\t");
    let mut cmd = Command::new(&bin);
    cmd.env("BLAZAR_TEST_NONCE", &nonce)
        .env("BLAZAR_TEST_SEED", opts.seed.to_string())
        .env("BLAZAR_TEST_CASES", opts.cases.max(1).to_string());
    if let Some(tok) = &opts.replay {
        cmd.env("BLAZAR_TEST_REPLAY", tok);
    } else {
        cmd.env_remove("BLAZAR_TEST_REPLAY");
    }
    let (raw_stdout, raw_stderr, status_opt, timed_out) =
        run_command_with_timeout(&mut cmd, opts.timeout_ms)?;
    let stdout = String::from_utf8_lossy(&raw_stdout);
    let mut seen: Vec<Option<crate::testing::TestCaseReport>> = vec![None; selected.len()];
    let mut last_started: Option<usize> = None;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(&begin_prefix) {
            if let Ok(idx) = rest.trim().parse::<usize>()
                && idx < selected.len()
            {
                last_started = Some(idx);
            }
        } else if let Some(rest) = line.strip_prefix(&pass_prefix) {
            let mut parts = rest.splitn(3, '\t');
            if let Some(idx) = parts.next().and_then(|s| s.parse::<usize>().ok())
                && idx < selected.len()
                && seen[idx].is_none()
            {
                let us: u128 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let cases_run: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
                seen[idx] = Some(crate::testing::TestCaseReport {
                    name: selected[idx].0.clone(),
                    verdict: crate::testing::TestVerdict::Passed,
                    cases_run,
                    duration_us: us,
                    replay_token: None,
                    error: None,
                    stdout: Vec::new(),
                schedule_trace: Vec::new(),
                });
            }
        } else if let Some(rest) = line.strip_prefix(&fail_prefix) {
            let mut parts = rest.splitn(5, '\t');
            if let Some(idx) = parts.next().and_then(|s| s.parse::<usize>().ok())
                && idx < selected.len()
                && seen[idx].is_none()
            {
                let us: u128 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let cases_run: u64 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(1);
                let tok = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let msg = parts
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("panic / assertion failed")
                    .to_string();
                let verdict = crate::testing::classify_error_verdict(&msg);
                seen[idx] = Some(crate::testing::TestCaseReport {
                    name: selected[idx].0.clone(),
                    verdict,
                    cases_run,
                    duration_us: us,
                    replay_token: tok,
                    error: Some(msg),
                    stdout: Vec::new(),
                schedule_trace: Vec::new(),
                });
            }
        }
    }

    let status_desc = match status_opt {
        Some(st) => format_exit_status(&st),
        None => format!("timed out after {}ms", opts.timeout_ms),
    };
    let stderr_note = format_stderr_note(&raw_stderr);
    let mut missing_seen = false;
    let mut results = Vec::with_capacity(selected.len() + skipped_names.len());
    for (idx, slot) in seen.into_iter().enumerate() {
        if let Some(r) = slot {
            results.push(r);
        } else if timed_out {
            let is_culprit = last_started == Some(idx) || (!missing_seen && last_started.is_none());
            missing_seen = true;
            if is_culprit {
                results.push(crate::testing::TestCaseReport {
                    name: selected[idx].0.clone(),
                    verdict: crate::testing::TestVerdict::Timeout,
                    cases_run: 1,
                    duration_us: u128::from(opts.timeout_ms) * 1000,
                    replay_token: None,
                    error: Some(format!("timeout: test timed out after {}ms", opts.timeout_ms)),
                    stdout: Vec::new(),
                    schedule_trace: Vec::new(),
                });
            } else {
                results.push(crate::testing::TestCaseReport {
                    name: selected[idx].0.clone(),
                    verdict: crate::testing::TestVerdict::Skipped,
                    cases_run: 0,
                    duration_us: 0,
                    replay_token: None,
                    error: Some("not run (earlier test timed out)".to_string()),
                    stdout: Vec::new(),
                schedule_trace: Vec::new(),
                });
            }
        } else {
            let (verdict, err_msg) = if !missing_seen {
                missing_seen = true;
                (
                    crate::testing::TestVerdict::Crashed,
                    format!(
                        "test binary terminated before completing test ({status_desc}){stderr_note}"
                    ),
                )
            } else {
                (
                    crate::testing::TestVerdict::Crashed,
                    "not run (test binary terminated early)".to_string(),
                )
            };
            results.push(crate::testing::TestCaseReport {
                name: selected[idx].0.clone(),
                verdict,
                cases_run: 0,
                duration_us: 0,
                replay_token: None,
                error: Some(err_msg),
                stdout: Vec::new(),
                schedule_trace: Vec::new(),
            });
        }
    }

    if !missing_seen && let Some(st) = status_opt {
        let any_failed = results
            .iter()
            .any(|r| r.verdict != crate::testing::TestVerdict::Passed);
        if !any_failed && !st.success() {
            return Err(format!(
                "test binary exited unsuccessfully ({status_desc}) after all {} test(s) reported PASS{stderr_note}",
                results.len()
            ));
        }
        if any_failed && st.code().is_none() {
            return Err(format!(
                "test binary crashed ({status_desc}) after running tests{stderr_note}"
            ));
        }
    }

    for skipped_name in skipped_names {
        results.push(crate::testing::TestCaseReport {
            name: skipped_name,
            verdict: crate::testing::TestVerdict::Skipped,
            cases_run: 0,
            duration_us: 0,
            replay_token: None,
            error: None,
            stdout: Vec::new(),
                schedule_trace: Vec::new(),
        });
    }

    Ok(crate::testing::TestSuiteReport::from_cases(
        "compiled",
        opts.seed,
        opts.cases.max(1),
        results,
    ))
}

pub fn run_benches(
    input: &Path,
    fast: bool,
    filter: Option<&str>,
    fixed_iters: Option<u64>,
) -> Result<Vec<interp::BenchRunResult>, String> {
    if fast {
        return interp::run_benches_project(input, filter, fixed_iters);
    }
    let program = crate::check_program_path(input)?;
    let mut selected: Vec<(String, String)> = Vec::new();
    for (idx, b) in program.generics.mono.benches.iter().enumerate() {
        if filter.is_none_or(|f| b.name.contains(f)) {
            selected.push((b.name.clone(), format!("__blz_bench_{idx}")));
        }
    }
    for f in &program.generics.mono.functions {
        if f.mangled_name.starts_with("bench_")
            && f.params.is_empty()
            && filter.is_none_or(|flt| f.mangled_name.contains(flt))
        {
            selected.push((f.mangled_name.clone(), f.mangled_name.clone()));
        }
    }
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let has_budgets = crate::program_has_budgets(&program);
    let raw_body = crate::emit_checked_program_with_options(
        &program,
        crate::EmitOptions {
            include_tests: false,
            include_benches: true,
            enforce_contracts: true,
            enforce_budgets: true,
            budget_external_alloc: has_budgets,
            verify_asm_parity: false,
        },
    );
    let body = strip_leading_forbid_unsafe(&raw_body);
    let mut harness = String::with_capacity(body.len() + 3584);
    if has_budgets {
        harness.push_str("#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
        harness.push_str(BLZ_BUDGET_GLOBAL_ALLOC_RT);
        harness.push_str("#[forbid(unsafe_code)]\nmod __blz_b {\n");
    } else {
        harness.push_str(
            "#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\nmod __blz_b {\n",
        );
    }
    harness.push_str(body);
    harness.push_str(
        "\n    pub fn __blz_run_all_benches(fixed_iters: Option<u64>) {\n        let __blz_nonce = ::std::env::var(\"BLAZAR_BENCH_NONCE\").unwrap_or_default();\n",
    );
    for (idx, (_name, fn_ident)) in selected.iter().enumerate() {
        harness.push_str(&format!(
            "        {{\n\
             \x20           ::std::hint::black_box({fn_ident}());\n\
             \x20           let __iters: u64 = if let Some(n) = fixed_iters {{\n\
             \x20               n.max(1)\n\
             \x20           }} else {{\n\
             \x20               let mut n: u64 = 1;\n\
             \x20               let target = ::std::time::Duration::from_millis(100);\n\
             \x20               loop {{\n\
             \x20                   let t0 = ::std::time::Instant::now();\n\
             \x20                   for _ in 0..n {{ ::std::hint::black_box({fn_ident}()); }}\n\
             \x20                   if t0.elapsed() >= target || n >= 10_000_000 {{ break; }}\n\
             \x20                   n = n.saturating_mul(2);\n\
             \x20               }}\n\
             \x20               n\n\
             \x20           }};\n\
             \x20           let __s = ::std::time::Instant::now();\n\
             \x20           for _ in 0..__iters {{ ::std::hint::black_box({fn_ident}()); }}\n\
             \x20           let __ns = __s.elapsed().as_nanos();\n\
             \x20           println!(\"\\n{{__blz_nonce}}__BLZ_BENCH\\t{idx}\\t{{}}\\t{{}}\", __iters, __ns);\n\
             \x20           let _ = ::std::io::Write::flush(&mut ::std::io::stdout());\n\
             \x20       }}\n"
        ));
    }
    harness.push_str("    }\n}\nfn main() {\n    let fixed = ::std::env::args().nth(1).and_then(|s| s.parse::<u64>().ok());\n    __blz_b::__blz_run_all_benches(fixed);\n}\n");

    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let simd_src = harness
        .contains("::blazar_simd::")
        .then_some(blazar_simd_fingerprint());
    let key = bench_cache_key(&harness, simd_src);
    let exe = std::env::consts::EXE_SUFFIX;
    let bin_path = cache_dir.join(format!("bench_{key}{exe}"));
    if !bin_path.is_file() {
        let suffix = next_temp_suffix();
        let rs_path = cache_dir.join(format!("bench_{key}-{suffix}.rs"));
        let tmp_bin = cache_dir.join(format!("bench_{key}-{suffix}.tmp{exe}"));
        fs::write(&rs_path, &harness).map_err(|e| format!("write bench harness: {e}"))?;
        let mut cmd = Command::new("rustc");
        cmd.args([
            "--edition",
            "2024",
            "--crate-name=blazar_bench",
            "-C",
            "opt-level=3",
            "-C",
            "overflow-checks=on",
            "-A",
            "warnings",
            "-o",
        ])
        .arg(&tmp_bin)
        .arg(&rs_path);
        if let Err(e) = attach_blazar_simd_if_needed(&mut cmd, &harness, &cache_dir, None, true) {
            let _ = fs::remove_file(&rs_path);
            return Err(e);
        }
        let out = cmd.output();
        let _ = fs::remove_file(&rs_path);
        let out = out.map_err(|e| {
            let _ = fs::remove_file(&tmp_bin);
            format!("failed to invoke `rustc`: {e}")
        })?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp_bin);
            return Err(format!(
                "rustc bench build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        atomic_publish_file(&tmp_bin, &bin_path)?;
    }
    let nonce = format!("blz-{}-", next_temp_suffix());
    let bench_prefix = format!("{nonce}__BLZ_BENCH\t");
    let mut cmd = Command::new(&bin_path);
    cmd.env("BLAZAR_BENCH_NONCE", &nonce);
    if let Some(n) = fixed_iters {
        cmd.arg(n.to_string());
    }
    let run_out = cmd
        .output()
        .map_err(|e| format!("failed to execute bench binary: {e}"))?;
    if !run_out.status.success() {
        return Err(format!(
            "benchmark binary failed ({}){}",
            format_exit_status(&run_out.status),
            format_stderr_note(&run_out.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let mut seen: Vec<Option<interp::BenchRunResult>> = vec![None; selected.len()];
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(&bench_prefix) {
            let mut parts = rest.splitn(3, '\t');
            if let Some(idx) = parts.next().and_then(|s| s.parse::<usize>().ok())
                && idx < selected.len()
                && seen[idx].is_none()
            {
                let iters = parts
                    .next()
                    .and_then(|s| s.parse::<u64>().ok())
                    .unwrap_or(1)
                    .max(1);
                let total_ns = parts
                    .next()
                    .and_then(|s| s.parse::<u128>().ok())
                    .unwrap_or(0);
                let ns_per_op = total_ns as f64 / iters as f64;
                seen[idx] = Some(interp::BenchRunResult {
                    name: selected[idx].0.clone(),
                    iters,
                    total_ns,
                    ns_per_op,
                });
            }
        }
    }
    let mut results = Vec::with_capacity(selected.len());
    for (idx, slot) in seen.into_iter().enumerate() {
        let Some(r) = slot else {
            return Err(format!(
                "benchmark `{}` did not emit a timing record before process exit",
                selected[idx].0
            ));
        };
        results.push(r);
    }
    Ok(results)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModTidyReport {
    pub manifest_path: PathBuf,
    pub lock_path: PathBuf,
    pub lock_changed: bool,
    pub wrote_lock: bool,
    pub package_count: usize,
    pub unused_deps: Vec<String>,
}

fn find_manifest_for_tidy(path: &Path) -> Result<PathBuf, String> {
    if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some("blazar.toml") {
        return Ok(path.to_path_buf());
    }
    let start_dir = if path.is_dir() {
        path.to_path_buf()
    } else {
        path.parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf()
    };
    let mut cur = start_dir.as_path();
    loop {
        let cand = cur.join("blazar.toml");
        if cand.is_file() {
            return Ok(cand);
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent;
    }
    Err(format!(
        "no `blazar.toml` found at or above `{}`",
        path.display()
    ))
}

fn collect_used_dep_roots(dir: &Path, out: &mut ::std::collections::BTreeSet<String>) {
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "target" || name == "node_modules" {
            continue;
        }
        if p.is_dir() {
            collect_used_dep_roots(&p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("blz")
            && let Ok(src) = fs::read_to_string(&p)
        {
            for line in src.lines() {
                let t = line.trim();
                let rest = t
                    .strip_prefix("pub use ")
                    .or_else(|| t.strip_prefix("use "));
                if let Some(after) = rest {
                    let root = after
                        .split("::")
                        .next()
                        .unwrap_or("")
                        .trim_end_matches(';')
                        .trim();
                    if !root.is_empty() && root != "std" && root != "crate" && root != "self" {
                        out.insert(root.to_string());
                    }
                }
            }
        }
    }
}

pub fn mod_tidy(path: &Path, check_only: bool) -> Result<ModTidyReport, String> {
    let manifest_path = find_manifest_for_tidy(path)?;
    let manifest = crate::modules::parse_manifest(&manifest_path)
        .map_err(|d| format!("{}: {}", d.code, d.message))?;
    let resolved = crate::modules::resolve_manifest(&manifest_path)
        .map_err(|d| format!("{}: {}", d.code, d.message))?;
    let project_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let mut used = ::std::collections::BTreeSet::new();
    collect_used_dep_roots(project_dir, &mut used);
    let unused_deps: Vec<String> = manifest
        .dependencies
        .keys()
        .filter(|dep| !used.contains(*dep))
        .cloned()
        .collect();

    let lock_path = project_dir.join("blazar.lock");
    let existing = fs::read_to_string(&lock_path).ok();
    let lock_changed = existing.as_deref() != Some(resolved.lockfile.as_str());
    let mut wrote_lock = false;
    if lock_changed && !check_only {
        fs::write(&lock_path, &resolved.lockfile)
            .map_err(|e| format!("failed to write `{}`: {e}", lock_path.display()))?;
        wrote_lock = true;
    }
    Ok(ModTidyReport {
        manifest_path,
        lock_path,
        lock_changed,
        wrote_lock,
        package_count: resolved.packages.len(),
        unused_deps,
    })
}

