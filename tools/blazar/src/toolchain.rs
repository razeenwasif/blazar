//! Phase 1A: Go-style unified toolchain (`init`, `build`, `run`, `test`),
//! single-binary cross-compilation (`--target os/arch` / `BLAZAR_OS` + `BLAZAR_ARCH`),
//! direct `rustc` driver, and zero-dep SHA-256 content-addressed build cache.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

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
        "[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n"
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

fn default_cache_dir() -> PathBuf {
    if let Ok(custom) = env::var("BLAZAR_CACHE_DIR") {
        return PathBuf::from(custom);
    }
    env::temp_dir().join("blazar-build-cache-v1")
}

fn rustc_version_fingerprint() -> String {
    Command::new("rustc")
        .arg("--version")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|| "rustc-unknown".into())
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

fn wrap_executable_source(emitted_rs: &str, has_main_fn: bool) -> Result<String, String> {
    if !has_main_fn {
        return Err("cannot build executable: no `fn main()` found".into());
    }
    // Emitted Blazar code defines `pub fn main() ...` or `fn main() ...` (or returns a value).
    // If `main` returns a non-unit value, wrap inside a tiny module so Rust's `fn main()` accepts it cleanly!
    let mut wrapped = String::with_capacity(emitted_rs.len() + 256);
    wrapped.push_str("#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
    wrapped.push_str("mod __blz_app {\n");
    let body = emitted_rs.replace("#![forbid(unsafe_code)]", "");
    wrapped.push_str(&body);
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

pub fn build_binary(opts: &BuildOptions) -> Result<BuildReport, String> {
    let start = Instant::now();
    let program = crate::check_program_path(&opts.input)?;
    let has_main = program
        .generics
        .mono
        .functions
        .iter()
        .any(|f| f.mangled_name == "main");
    let emitted = crate::emit_checked_program(&program);
    let wrapped = wrap_executable_source(&emitted, has_main)?;

    let triple_label = opts
        .target
        .as_ref()
        .map(|t| t.triple.as_str())
        .unwrap_or("host");
    if let Some(t) = &opts.target {
        ensure_target_installed(&t.triple)?;
    }

    let profile_tag = format!(
        "rel={},fast={},target={},rustc={}",
        opts.release,
        opts.fast_codegen,
        triple_label,
        rustc_version_fingerprint()
    );
    let key_input = format!("blazar-bin-v1\n{profile_tag}\n{wrapped}");
    let cache_key = sha256_hex(key_input.as_bytes());

    let cache_dir = opts.cache_dir.clone().unwrap_or_else(default_cache_dir);
    fs::create_dir_all(&cache_dir).map_err(|e| format!("cache dir: {e}"))?;
    let ext = opts.target.as_ref().map(|t| t.exe_ext).unwrap_or("");
    let cached_bin = cache_dir.join(format!("bin-{cache_key}{ext}"));
    let out_path = opts
        .output
        .clone()
        .unwrap_or_else(|| derive_output_path(&opts.input, opts.target.as_ref()));

    let cache_hit = cached_bin.is_file();
    if !cache_hit {
        let src_file = cache_dir.join(format!("src-{cache_key}.rs"));
        fs::write(&src_file, &wrapped).map_err(|e| format!("write cache rs: {e}"))?;
        let mut cmd = Command::new("rustc");
        cmd.arg("--edition=2024")
            .arg("--crate-type=bin")
            .arg("-o")
            .arg(&cached_bin)
            .arg(&src_file);
        if let Some(t) = &opts.target {
            cmd.arg("--target").arg(&t.triple);
            if t.static_crt {
                cmd.args(["-C", "target-feature=+crt-static"]);
            }
            if opts.release && t.strip_symbols {
                cmd.args(["-C", "strip=symbols"]);
            }
        } else if opts.release {
            cmd.args(["-C", "strip=symbols"]);
        }
        if opts.release {
            cmd.args(["-C", "opt-level=3", "-C", "lto=thin"]);
        } else {
            cmd.args(["-C", "opt-level=0", "-C", "debuginfo=0"]);
            if opts.fast_codegen && rustc_supports_cranelift() {
                cmd.args(["-Z", "codegen-backend=cranelift"]);
            }
        }
        let output = cmd
            .output()
            .map_err(|e| format!("failed to invoke `rustc`: {e}"))?;
        let _ = fs::remove_file(&src_file);
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("rustc build failed:\n{stderr}"));
        }
    }

    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|e| format!("output dir: {e}"))?;
    }
    if cached_bin != out_path {
        fs::copy(&cached_bin, &out_path)
            .map_err(|e| format!("copy binary to `{}`: {e}", out_path.display()))?;
    }
    Ok(BuildReport {
        output_path: out_path,
        cache_hit,
        cache_key,
        elapsed_ms: start.elapsed().as_millis(),
    })
}

pub fn run_program(input: &Path, fast: bool, extra_args: &[String]) -> Result<(), String> {
    if fast {
        crate::stdlib::set_interp_cli_args(Some(extra_args.to_vec()));
        let res = interp::run_main_project(input, true);
        crate::stdlib::set_interp_cli_args(None);
        let _ = res?;
        return Ok(());
    }
    let cache_dir = default_cache_dir();
    let opts = BuildOptions {
        input: input.to_path_buf(),
        output: Some(cache_dir.join("blazar-run-scratch")),
        target: None,
        release: false,
        fast_codegen: true,
        cache_dir: Some(cache_dir.clone()),
    };
    let report = build_binary(&opts)?;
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
    if fast {
        return interp::run_tests_project(input, filter);
    }
    let program = crate::check_program_path(input)?;
    let mut selected: Vec<(String, String)> = Vec::new();
    for (idx, t) in program.generics.mono.tests.iter().enumerate() {
        if filter.is_none_or(|f| t.name.contains(f)) {
            selected.push((t.name.clone(), format!("__blz_test_{idx}")));
        }
    }
    for f in &program.generics.mono.functions {
        if f.mangled_name.starts_with("test_")
            && f.params.is_empty()
            && filter.is_none_or(|flt| f.mangled_name.contains(flt))
        {
            selected.push((f.mangled_name.clone(), f.mangled_name.clone()));
        }
    }
    if selected.is_empty() {
        return Ok(Vec::new());
    }
    let body =
        crate::emit_checked_program_with_tests(&program).replace("#![forbid(unsafe_code)]", "");
    let mut harness = String::with_capacity(body.len() + 1024);
    harness.push_str("#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\n");
    harness.push_str("mod __blz_t {\n");
    harness.push_str(&body);
    harness.push_str(
        "\n    pub fn __blz_run_all_tests() -> usize {\n        let mut failed = 0usize;\n",
    );
    for (display_name, fn_ident) in &selected {
        let escaped = display_name.replace('\\', "\\\\").replace('"', "\\\"");
        harness.push_str(&format!(
            "        {{\n            let __s = ::std::time::Instant::now();\n            let __r = ::std::panic::catch_unwind(|| {{ let _ = {fn_ident}(); }});\n            let __us = __s.elapsed().as_micros();\n            match __r {{\n                Ok(()) => println!(\"__BLZ_TEST_PASS\\t{escaped}\\t{{__us}}\"),\n                Err(_) => {{ failed += 1; println!(\"__BLZ_TEST_FAIL\\t{escaped}\\t{{__us}}\"); }}\n            }}\n        }}\n"
        ));
    }
    harness.push_str("        failed\n    }\n}\nfn main() { if __blz_t::__blz_run_all_tests() > 0 { ::std::process::exit(1); } }\n");

    let key = sha256_hex(
        format!("blazar-test-v1\n{}\n{harness}", rustc_version_fingerprint()).as_bytes(),
    );
    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("cache dir: {e}"))?;
    let bin = cache_dir.join(format!("test-{key}"));
    if !bin.is_file() {
        let rs = cache_dir.join(format!("test-{key}.rs"));
        fs::write(&rs, &harness).map_err(|e| format!("write test harness: {e}"))?;
        let out = Command::new("rustc")
            .args([
                "--edition=2024",
                "--crate-type=bin",
                "-C",
                "opt-level=0",
                "-C",
                "debuginfo=0",
                "-o",
            ])
            .arg(&bin)
            .arg(&rs)
            .output()
            .map_err(|e| format!("failed to invoke `rustc`: {e}"))?;
        let _ = fs::remove_file(&rs);
        if !out.status.success() {
            return Err(format!(
                "rustc test build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let out = Command::new(&bin)
        .output()
        .map_err(|e| format!("failed to execute test binary: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut results = Vec::new();
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("__BLZ_TEST_PASS\t") {
            let mut parts = rest.rsplitn(2, '\t');
            let us: u128 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let name = parts.next().unwrap_or("").to_string();
            results.push(interp::TestRunResult {
                name,
                passed: true,
                error: None,
                duration_us: us,
                stdout: Vec::new(),
            });
        } else if let Some(rest) = line.strip_prefix("__BLZ_TEST_FAIL\t") {
            let mut parts = rest.rsplitn(2, '\t');
            let us: u128 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            let name = parts.next().unwrap_or("").to_string();
            results.push(interp::TestRunResult {
                name,
                passed: false,
                error: Some("panic / assertion failed".into()),
                duration_us: us,
                stdout: Vec::new(),
            });
        }
    }
    Ok(results)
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
    let body =
        crate::emit_checked_program_with_benches(&program).replace("#![forbid(unsafe_code)]", "");
    let mut harness = String::with_capacity(body.len() + 1536);
    harness.push_str(
        "#![forbid(unsafe_code)]\n#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]\nmod __blz_b {\n",
    );
    harness.push_str(&body);
    harness.push_str("\n    pub fn __blz_run_all_benches(fixed_iters: Option<u64>) {\n");
    for (name, fn_ident) in &selected {
        let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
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
             \x20           println!(\"__BLZ_BENCH\\t{escaped}\\t{{}}\\t{{}}\", __iters, __ns);\n\
             \x20       }}\n"
        ));
    }
    harness.push_str("    }\n}\nfn main() {\n    let fixed = ::std::env::args().nth(1).and_then(|s| s.parse::<u64>().ok());\n    __blz_b::__blz_run_all_benches(fixed);\n}\n");

    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let key = sha256_hex(
        format!(
            "blazar-bench-v1\n{}\n{harness}",
            rustc_version_fingerprint()
        )
        .as_bytes(),
    );
    let rs_path = cache_dir.join(format!("bench_{key}.rs"));
    let bin_path = cache_dir.join(format!("bench_{key}"));
    if !bin_path.exists() {
        fs::write(&rs_path, &harness).map_err(|e| format!("write bench harness: {e}"))?;
        let out = Command::new("rustc")
            .args([
                "--edition",
                "2024",
                "-C",
                "opt-level=3",
                "-A",
                "warnings",
                "-o",
            ])
            .arg(&bin_path)
            .arg(&rs_path)
            .output()
            .map_err(|e| format!("failed to invoke `rustc`: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "rustc bench build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let mut cmd = Command::new(&bin_path);
    if let Some(n) = fixed_iters {
        cmd.arg(n.to_string());
    }
    let run_out = cmd
        .output()
        .map_err(|e| format!("failed to execute bench binary: {e}"))?;
    if !run_out.status.success() {
        return Err(format!(
            "benchmark binary failed:\n{}",
            String::from_utf8_lossy(&run_out.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&run_out.stdout);
    let mut results = Vec::new();
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("__BLZ_BENCH\t") {
            let mut parts = rest.splitn(3, '\t');
            let name = parts.next().unwrap_or("").to_string();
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
            results.push(interp::BenchRunResult {
                name,
                iters,
                total_ns,
                ns_per_op,
            });
        }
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

/// Zero-dependency FIPS 180-4 SHA-256 hex digest for content-addressed build caching.
pub fn sha256_hex(input: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (input.len() as u64) * 8;
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[4 * i],
                chunk[4 * i + 1],
                chunk[4 * i + 2],
                chunk[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    let mut out = String::with_capacity(64);
    for word in h {
        out.push_str(&format!("{word:08x}"));
    }
    out
}
