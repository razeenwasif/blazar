#![forbid(unsafe_code)]

use std::{
    env, fs,
    io::{self, Write},
    process::ExitCode,
};

fn metrics(words: &mut std::str::SplitWhitespace<'_>) -> Result<[[u64; 3]; 3], String> {
    let invalid = "expected three (positive elapsed ns, peak heap bytes, allocations) triples";
    let mut rows = [[0_u64; 3]; 3];
    for row in &mut rows {
        for value in row.iter_mut() {
            *value = words.next().ok_or(invalid)?.parse().map_err(|_| invalid)?;
        }
        if row[0] == 0 {
            return Err(invalid.into());
        }
    }
    Ok(rows)
}

#[derive(Clone, Copy)]
struct Risk {
    time: u64,
    best: u64,
    heap: u64,
    allocations: u64,
}

impl Risk {
    fn compare(&self, other: &Self) -> std::cmp::Ordering {
        // Positive denominators; each cross product fits in u128.
        (u128::from(self.time) * u128::from(other.best))
            .cmp(&(u128::from(other.time) * u128::from(self.best)))
            .then(self.heap.cmp(&other.heap))
            .then(self.allocations.cmp(&other.allocations))
    }
}

fn robust(mut words: std::str::SplitWhitespace<'_>) -> Result<&'static str, String> {
    let count = words
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n >= 2)
        .ok_or("expected at least two traces")?;
    let mut risks = [Risk {
        time: 0,
        best: 1,
        heap: 0,
        allocations: 0,
    }; 3];
    for _ in 0..count {
        let rows = metrics(&mut words)?;
        let best = rows.iter().map(|r| r[0]).min().unwrap();
        for (risk, [time, heap, allocations]) in risks.iter_mut().zip(rows) {
            let current = Risk {
                time,
                best,
                heap,
                allocations,
            };
            // Maximize each dimension independently, not just on the slowest trace.
            let worst = std::cmp::max_by(*risk, current, Risk::compare);
            *risk = Risk {
                heap: risk.heap.max(heap),
                allocations: risk.allocations.max(allocations),
                ..worst
            };
        }
    }
    if words.next().is_some() {
        return Err("extra robust profile data".into());
    }
    Ok(risks
        .into_iter()
        .zip(["owned", "whole", "fields"])
        .min_by(|a, b| a.0.compare(&b.0))
        .unwrap()
        .1)
}

fn select(source: &str, profile: &str) -> Result<&'static str, String> {
    let bad = "expected blazar-v1 <owned> <whole> <fields> allocation counts then exact source";
    let (header, original) = profile.split_once('\n').ok_or(bad)?;
    if source != original {
        return Err("snapshot profile source mismatch".into());
    }
    let mut words = header.split_whitespace();
    let version = words.next();
    if version == Some("blazar-v3") {
        return robust(words);
    }
    if version == Some("blazar-v2") {
        let rows = metrics(&mut words)?;
        if words.next().is_some() {
            return Err("extra balanced profile data".into());
        }
        let fastest = rows.iter().map(|r| r[0]).min().unwrap();
        // Widen before multiplying to keep the inclusive cutoff exact.
        return rows
            .into_iter()
            .zip(["owned", "whole", "fields"])
            .filter(|([ns, _, _], _)| u128::from(*ns) * 100 <= u128::from(fastest) * 105)
            .min_by_key(|([ns, bytes, allocs], _)| (*bytes, *allocs, *ns))
            .map(|(_, name)| name)
            .ok_or_else(|| "no balanced candidate".into());
    }
    if version != Some("blazar-v1") {
        return Err(bad.into());
    }
    let mut costs = [0_u64; 3];
    for cost in &mut costs {
        *cost = words.next().ok_or(bad)?.parse().map_err(|_| bad)?;
    }
    if words.next().is_some() {
        return Err(bad.into());
    }
    let [a, b, c] = costs;
    Ok(if a <= b && a <= c {
        "owned"
    } else if b <= c {
        "whole"
    } else {
        "fields"
    })
}

fn run_fmt(args: &[std::ffi::OsString]) -> Result<(), String> {
    let usage = "usage: blazar fmt [--check] <file.blz | - | --stdin>...";
    let mut check_only = false;
    let mut files = Vec::new();
    for arg in args {
        if arg == "--check" {
            check_only = true;
        } else {
            files.push(arg);
        }
    }
    if files.is_empty() {
        return Err(usage.into());
    }
    let mut unformatted = Vec::new();
    for path in files {
        if path == "-" || path == "--stdin" {
            use std::io::Read as _;
            let mut src = String::new();
            io::stdin()
                .read_to_string(&mut src)
                .map_err(|e| format!("stdin: {e}"))?;
            let formatted = blazar::fmt::format_source(&src);
            if check_only {
                if formatted != src {
                    unformatted.push("<stdin>".to_string());
                }
            } else {
                io::stdout()
                    .lock()
                    .write_all(formatted.as_bytes())
                    .map_err(|e| e.to_string())?;
            }
            continue;
        }
        let meta =
            fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{}: refusing to format symlink",
                path.to_string_lossy()
            ));
        }
        let src =
            fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
        let formatted = blazar::fmt::format_source(&src);
        if check_only {
            if formatted != src {
                unformatted.push(path.to_string_lossy().into_owned());
            }
        } else if formatted != src {
            if blazar::compile(&src).is_ok() && blazar::compile(&formatted).is_err() {
                return Err(format!(
                    "{}: internal formatter safety check failed (formatted output did not compile)",
                    path.to_string_lossy()
                ));
            }
            fs::write(path, formatted).map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
        }
    }
    if !unformatted.is_empty() {
        return Err(format!(
            "unformatted Blazar file(s): {}",
            unformatted.join(", ")
        ));
    }
    Ok(())
}

fn emit_json_diagnostics(diags: &[blazar::json::JsonValue]) -> Result<(), String> {
    let payload = blazar::json::JsonValue::Array(diags.to_vec()).to_json_string();
    let mut out = io::stdout().lock();
    out.write_all(payload.as_bytes())
        .and_then(|()| out.write_all(b"\n"))
        .map_err(|e| e.to_string())
}

fn diag_json_obj(file: &str, line: usize, code: &str, message: &str) -> blazar::json::JsonValue {
    blazar::json::JsonValue::from_obj([
        ("file", blazar::json::JsonValue::from(file)),
        ("line", blazar::json::JsonValue::from(line)),
        ("code", blazar::json::JsonValue::from(code)),
        ("severity", blazar::json::JsonValue::from("error")),
        ("message", blazar::json::JsonValue::from(message)),
    ])
}

fn run_init(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut dir = std::path::PathBuf::from(".");
    let mut name: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        if a == "--name" {
            i += 1;
            name = Some(
                args.get(i)
                    .ok_or("expected package name after `--name`")?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if !a.starts_with('-') {
            dir = std::path::PathBuf::from(&args[i]);
        } else {
            return Err(format!("unknown flag `{a}` for `blazar init`"));
        }
        i += 1;
    }
    let manifest = blazar::toolchain::init_project(&dir, name.as_deref())?;
    println!("initialized Blazar project at {}", manifest.display());
    Ok(())
}

fn run_build(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut output: Option<std::path::PathBuf> = None;
    let mut target_flag: Option<String> = None;
    let mut release = false;
    let mut fast_codegen = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "-o" | "--out" | "--output" => {
                i += 1;
                output = Some(std::path::PathBuf::from(
                    args.get(i).ok_or("expected path after `-o`/`--out`")?,
                ));
            }
            "--target" => {
                i += 1;
                target_flag = Some(
                    args.get(i)
                        .ok_or("expected target after `--target`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--release" => release = true,
            "--fast-codegen" => fast_codegen = true,
            s if s.starts_with('-') => {
                return Err(format!("unknown flag `{s}` for `blazar build`"));
            }
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let target = blazar::toolchain::resolve_target(target_flag.as_deref())?;
    let report = blazar::toolchain::build_binary(&blazar::toolchain::BuildOptions {
        input,
        output,
        target,
        release,
        fast_codegen,
        cache_dir: None,
    })?;
    let mode = if report.cache_hit {
        "cached"
    } else {
        "compiled"
    };
    println!(
        "built {} ({mode}, {}ms)",
        report.output_path.display(),
        report.elapsed_ms
    );
    Ok(())
}

fn run_exec(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut fast = false;
    let mut extra_args = Vec::new();
    let mut passthrough = false;
    for arg in args {
        let s = arg.to_string_lossy();
        if passthrough {
            extra_args.push(s.into_owned());
            continue;
        }
        match s.as_ref() {
            "--" => passthrough = true,
            "--fast" => fast = true,
            "--compiled" => fast = false,
            f if f.starts_with('-') => return Err(format!("unknown flag `{f}` for `blazar run`")),
            _ => raw_input = Some(std::path::PathBuf::from(arg)),
        }
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    blazar::toolchain::run_program(&input, fast, &extra_args)
}

fn run_test(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut fast = true;
    let mut filter: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "--fast" => fast = true,
            "--compiled" => fast = false,
            "--filter" | "-run" => {
                i += 1;
                filter = Some(
                    args.get(i)
                        .ok_or("expected filter pattern")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}` for `blazar test`")),
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let results = blazar::toolchain::run_tests(&input, fast, filter.as_deref())?;
    if results.is_empty() {
        println!("no tests found in {}", input.display());
        return Ok(());
    }
    let mut failed = 0usize;
    for r in &results {
        println!("=== RUN   {}", r.name);
        for line in &r.stdout {
            println!("    {line}");
        }
        let ms = (r.duration_us as f64) / 1000.0;
        if r.passed {
            println!("--- PASS: {} ({ms:.2}ms)", r.name);
        } else {
            failed += 1;
            println!("--- FAIL: {} ({ms:.2}ms)", r.name);
            if let Some(err) = &r.error {
                println!("    {err}");
            }
        }
    }
    let mode = if fast { "interp" } else { "compiled" };
    if failed > 0 {
        println!("FAIL ({failed}/{} failed, mode={mode})", results.len());
        return Err(format!("{failed} test(s) failed"));
    }
    println!(
        "PASS ({}/{} passed, mode={mode})",
        results.len(),
        results.len()
    );
    Ok(())
}

fn run_bench(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut fast = false;
    let mut filter: Option<String> = None;
    let mut fixed_iters: Option<u64> = None;
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "--fast" => fast = true,
            "--compiled" => fast = false,
            "--json" => json_mode = true,
            "--filter" => {
                i += 1;
                filter = Some(
                    args.get(i)
                        .ok_or("expected substring after `--filter`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--iters" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--iters`")?
                    .to_string_lossy();
                let n = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid `--iters` value `{raw}`"))?;
                if n == 0 {
                    return Err("`--iters` must be >= 1".into());
                }
                fixed_iters = Some(n);
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown flag `{s}` for `blazar bench`"));
            }
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let results = blazar::toolchain::run_benches(&input, fast, filter.as_deref(), fixed_iters)?;
    if json_mode {
        let mode = if fast { "fast" } else { "compiled" };
        print!("{{\"mode\":\"{mode}\",\"benchmarks\":[");
        for (idx, r) in results.iter().enumerate() {
            if idx > 0 {
                print!(",");
            }
            let esc = r.name.replace('\\', "\\\\").replace('"', "\\\"");
            print!(
                "{{\"name\":\"{esc}\",\"iters\":{},\"total_ns\":{},\"ns_per_op\":{}}}",
                r.iters, r.total_ns, r.ns_per_op
            );
        }
        println!("]}}");
        return Ok(());
    }
    if results.is_empty() {
        println!("0 benchmarks matched.");
        return Ok(());
    }
    let mode = if fast { "fast" } else { "compiled -O3" };
    for r in &results {
        println!(
            "bench {:<32} {:>10} iters {:>10.1} ns/op ({:.2}ms total)",
            r.name,
            r.iters,
            r.ns_per_op,
            r.total_ns as f64 / 1_000_000.0
        );
    }
    println!("bench result: {} benchmark(s) ran ({mode})", results.len());
    Ok(())
}

fn run_mod(args: &[std::ffi::OsString]) -> Result<(), String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err("usage: blazar mod tidy [--check] [path]".into());
    };
    if sub != "tidy" {
        return Err(format!(
            "unknown `blazar mod` subcommand `{}` (supported: tidy)",
            sub.to_string_lossy()
        ));
    }
    let mut check_only = false;
    let mut raw_path: Option<std::path::PathBuf> = None;
    for arg in rest {
        let s = arg.to_string_lossy();
        match s.as_ref() {
            "--check" => check_only = true,
            f if f.starts_with('-') => {
                return Err(format!("unknown flag `{f}` for `blazar mod tidy`"));
            }
            _ => raw_path = Some(std::path::PathBuf::from(arg)),
        }
    }
    let target = raw_path.unwrap_or_else(|| std::path::PathBuf::from("."));
    let report = blazar::toolchain::mod_tidy(&target, check_only)?;
    for dep in &report.unused_deps {
        eprintln!(
            "warning: dependency `{dep}` in `{}` is not imported by any `.blz` file",
            report.manifest_path.display()
        );
    }
    if check_only && report.lock_changed {
        return Err(format!(
            "`{}` is out of date (run `blazar mod tidy` to update)",
            report.lock_path.display()
        ));
    }
    let lock_status = if report.wrote_lock {
        "updated"
    } else if report.lock_changed {
        "out of date"
    } else {
        "up to date"
    };
    println!(
        "mod tidy: {} package(s), {} {lock_status}, {} unused dep(s)",
        report.package_count,
        report.lock_path.display(),
        report.unused_deps.len()
    );
    Ok(())
}

fn run_vet(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut json_out = false;
    for arg in args {
        let s = arg.to_string_lossy();
        if s == "--json" {
            json_out = true;
        } else if s.starts_with('-') {
            return Err(format!("unknown flag `{s}` for `blazar vet`"));
        } else {
            raw_input = Some(std::path::PathBuf::from(arg));
        }
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let warnings = blazar::vet::vet_path(&input)?;
    if json_out {
        let items: Vec<_> = warnings
            .iter()
            .map(|w| {
                blazar::json::JsonValue::from_obj([
                    ("file", blazar::json::JsonValue::from(w.file.as_str())),
                    ("line", blazar::json::JsonValue::from(w.line)),
                    ("code", blazar::json::JsonValue::from(w.code)),
                    ("severity", blazar::json::JsonValue::from("warning")),
                    ("message", blazar::json::JsonValue::from(w.message.as_str())),
                ])
            })
            .collect();
        emit_json_diagnostics(&items)?;
    } else {
        for w in &warnings {
            eprintln!("{w}");
        }
    }
    if !warnings.is_empty() {
        return Err(format!("vet found {} warning(s)", warnings.len()));
    }
    Ok(())
}

fn run_version(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut json_out = false;
    for a in args {
        if a == "--json" {
            json_out = true;
        } else {
            return Err(format!(
                "unknown flag `{}` for `blazar version`",
                a.to_string_lossy()
            ));
        }
    }
    if json_out {
        let obj = blazar::json::JsonValue::from_obj([
            (
                "version",
                blazar::json::JsonValue::from(blazar::compat::BLAZAR_VERSION),
            ),
            (
                "edition",
                blazar::json::JsonValue::from(blazar::compat::SUPPORTED_EDITION),
            ),
            (
                "compat_min",
                blazar::json::JsonValue::from(blazar::compat::COMPAT_MIN),
            ),
            ("os", blazar::json::JsonValue::from(std::env::consts::OS)),
            (
                "arch",
                blazar::json::JsonValue::from(std::env::consts::ARCH),
            ),
        ]);
        println!("{}", obj.to_json_string());
    } else {
        println!(
            "blazar {} (edition {}, compat >= {}, {}/{})",
            blazar::compat::BLAZAR_VERSION,
            blazar::compat::SUPPORTED_EDITION,
            blazar::compat::COMPAT_MIN,
            std::env::consts::OS,
            std::env::consts::ARCH,
        );
    }
    Ok(())
}

fn run_fix(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut check_only = false;
    let mut json_out = false;
    let mut target: Option<std::path::PathBuf> = None;
    for a in args {
        let s = a.to_string_lossy();
        match s.as_ref() {
            "--check" => check_only = true,
            "--json" => json_out = true,
            f if f.starts_with('-') => return Err(format!("unknown flag `{f}` for `blazar fix`")),
            _ => target = Some(std::path::PathBuf::from(a)),
        }
    }
    let path = target.unwrap_or_else(|| std::path::PathBuf::from("."));
    let report = blazar::fix::fix_path(&path, check_only)?;
    if json_out {
        let items: Vec<_> = report
            .actions
            .iter()
            .map(|a| {
                blazar::json::JsonValue::from_obj([
                    ("file", blazar::json::JsonValue::from(a.file.as_str())),
                    ("line", blazar::json::JsonValue::from(a.line)),
                    ("code", blazar::json::JsonValue::from(a.code)),
                    ("message", blazar::json::JsonValue::from(a.message.as_str())),
                ])
            })
            .collect();
        emit_json_diagnostics(&items)?;
    } else {
        for a in &report.actions {
            println!("{}:{}: {}: {}", a.file, a.line, a.code, a.message);
        }
        if report.actions.is_empty() {
            println!("blazar fix: no changes needed");
        } else if !check_only {
            println!(
                "blazar fix: applied {} fix(es) across {} file(s)",
                report.actions.len(),
                report.files_modified.len()
            );
        }
    }
    if check_only && !report.actions.is_empty() {
        return Err(format!(
            "{} fix(es) available (re-run without `--check` to apply)",
            report.actions.len()
        ));
    }
    Ok(())
}

fn run_doc(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut format = "text";
    let mut target: Option<String> = None;
    for a in args {
        let s = a.to_string_lossy();
        match s.as_ref() {
            "--markdown" | "--md" => format = "md",
            "--json" => format = "json",
            f if f.starts_with('-') => return Err(format!("unknown flag `{f}` for `blazar doc`")),
            _ => target = Some(s.into_owned()),
        }
    }
    let pkg = match target.as_deref() {
        None | Some("std") => blazar::doc::doc_std_overview(),
        Some(spec) if spec.starts_with("std::") => {
            blazar::doc::doc_std_module(spec.strip_prefix("std::").unwrap())?
        }
        Some(p) => blazar::doc::doc_path(std::path::Path::new(p))?,
    };
    let rendered = match format {
        "md" => blazar::doc::format_markdown(&pkg),
        "json" => blazar::doc::format_json(&pkg),
        _ => blazar::doc::format_text(&pkg),
    };
    print!("{rendered}");
    if !rendered.ends_with('\n') {
        println!();
    }
    Ok(())
}

fn run_upgrade(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut opts = blazar::upgrade::UpgradeOptions::from_env()?;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        match s.as_ref() {
            "-h" | "--help" => {
                println!(
                    "usage: blazar upgrade [--check] [--version <X.Y.Z>] [--repo <owner/name>] [--base-url <url>] [--install-dir <dir>] [--force] [--json]"
                );
                return Ok(());
            }
            "--check" => opts.check_only = true,
            "--force" => opts.force = true,
            "--json" => json_out = true,
            "--version" => {
                i += 1;
                opts.target_version = Some(
                    args.get(i)
                        .ok_or("expected version after `--version`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--repo" => {
                i += 1;
                opts.repo = args
                    .get(i)
                    .ok_or("expected owner/name after `--repo`")?
                    .to_string_lossy()
                    .into_owned();
            }
            "--base-url" => {
                i += 1;
                opts.base_url = Some(
                    args.get(i)
                        .ok_or("expected URL after `--base-url`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--install-dir" => {
                i += 1;
                opts.install_dir = Some(std::path::PathBuf::from(
                    args.get(i)
                        .ok_or("expected directory after `--install-dir`")?,
                ));
            }
            other => {
                return Err(format!("unknown flag `{other}` for `blazar upgrade`"));
            }
        }
        i += 1;
    }

    let outcome = blazar::upgrade::execute_upgrade(&opts)?;
    if json_out {
        println!("{}", outcome.to_json().to_json_string());
    } else {
        match outcome {
            blazar::upgrade::UpgradeOutcome::UpToDate { current, latest } => {
                println!("blazar {current} is already up to date (latest: {latest})");
            }
            blazar::upgrade::UpgradeOutcome::UpdateAvailable {
                current,
                latest,
                archive,
            } => {
                println!("update available: blazar {current} -> {latest} ({archive})");
            }
            blazar::upgrade::UpgradeOutcome::Upgraded {
                from,
                to,
                install_path,
                sha256,
                ..
            } => {
                println!(
                    "upgraded blazar {from} -> {to} at {} (sha256: {})",
                    install_path.display(),
                    &sha256[..16]
                );
            }
        }
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let usage = "usage: blazar <version [--json] | upgrade [--check] [--version VER] [--repo OWNER/REPO] [--install-dir DIR] [--force] [--json] | init [dir] | fix [--check] [--json] [path] | doc [--markdown|--json] [std|std::mod|path] | build [path] [-o FILE] [--target os/arch] [--release] [--fast-codegen] | run [path] [--fast] [-- args...] | test [path] [--fast|--compiled] [--filter SUBSTR] | bench [path] [--compiled|--fast] [--filter SUBSTR] [--iters N] [--json] | mod tidy [--check] [path] | vet [--json] [path] | lsp | fmt [--check] <files...> | check [--json] <file.blz> | check-project [--json] <root.blz|blazar.toml> | emit-project <root.blz|blazar.toml> | lock-project <blazar.toml> | emit|emit-tokio <file.blz> [--no-opt | --profile FILE | --layout owned|whole|fields|adaptive]>";
    let Some((command, rest)) = args.split_first() else {
        return Err(usage.into());
    };
    if command == "init" {
        return run_init(rest);
    }
    if command == "build" {
        return run_build(rest);
    }
    if command == "run" {
        return run_exec(rest);
    }
    if command == "test" {
        return run_test(rest);
    }
    if command == "bench" {
        return run_bench(rest);
    }
    if command == "mod" {
        return run_mod(rest);
    }
    if command == "vet" {
        return run_vet(rest);
    }
    if command == "fix" {
        return run_fix(rest);
    }
    if command == "doc" {
        return run_doc(rest);
    }
    if command == "version" || command == "--version" || command == "-V" {
        return run_version(rest);
    }
    if command == "upgrade" {
        return run_upgrade(rest);
    }
    if command == "lsp" {
        if !rest.is_empty() {
            return Err("usage: blazar lsp".into());
        }
        let code = blazar::lsp::LspServer::run_stdio().map_err(|e| e.to_string())?;
        if code != 0 {
            return Err(format!("lsp exited with code {code}"));
        }
        return Ok(());
    }
    if command == "fmt" {
        return run_fmt(rest);
    }
    let [path, options @ ..] = rest else {
        return Err(usage.into());
    };
    if command == "lock-project" {
        if !options.is_empty() {
            return Err("usage: blazar lock-project <blazar.toml>".into());
        }
        match blazar::generate_lockfile(std::path::Path::new(path)) {
            Ok(lock) => {
                io::stdout()
                    .lock()
                    .write_all(lock.as_bytes())
                    .map_err(|e| e.to_string())?;
                return Ok(());
            }
            Err(e) => return Err(format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message)),
        }
    }
    if matches!(command.to_str(), Some("check-project" | "emit-project")) {
        let (target_path, json_out) = if command == "check-project" && path == "--json" {
            let [p] = options else {
                return Err("usage: blazar check-project [--json] <root.blz|blazar.toml>".into());
            };
            (p, true)
        } else if command == "check-project" && options.len() == 1 && options[0] == "--json" {
            (path, true)
        } else if options.is_empty() {
            (path, false)
        } else {
            return Err(
                "usage: blazar <check-project [--json]|emit-project> <root.blz|blazar.toml>".into(),
            );
        };
        match blazar::compile_project(std::path::Path::new(target_path)) {
            Ok(rust) => {
                if json_out {
                    emit_json_diagnostics(&[])?;
                } else if command == "emit-project" {
                    io::stdout()
                        .lock()
                        .write_all(rust.as_bytes())
                        .map_err(|e| e.to_string())?;
                }
                return Ok(());
            }
            Err(e) => {
                if json_out {
                    let obj = diag_json_obj(&e.file, e.line, e.code, &e.message);
                    emit_json_diagnostics(&[obj])?;
                    return Err(String::new());
                }
                return Err(format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message));
            }
        }
    }
    if command == "check" {
        let (target_path, json_out) = if path == "--json" {
            let [p] = options else {
                return Err("usage: blazar check [--json] <file.blz>".into());
            };
            (p, true)
        } else if options.len() == 1 && options[0] == "--json" {
            (path, true)
        } else if options.is_empty() {
            (path, false)
        } else {
            return Err(usage.into());
        };
        let source = fs::read_to_string(target_path)
            .map_err(|err| format!("{}: {err}", target_path.to_string_lossy()))?;
        return match blazar::compile(&source) {
            Ok(_) => {
                if json_out {
                    emit_json_diagnostics(&[])?;
                }
                Ok(())
            }
            Err(e) => {
                if json_out {
                    let obj =
                        diag_json_obj(&target_path.to_string_lossy(), e.line, e.code, &e.message);
                    emit_json_diagnostics(&[obj])?;
                    Err(String::new())
                } else {
                    Err(format!(
                        "{}:{}: {}: {}",
                        target_path.to_string_lossy(),
                        e.line,
                        e.code,
                        e.message
                    ))
                }
            }
        };
    }
    let token = match command.to_str() {
        Some("emit") => blazar::TokenBinding::Fixture,
        Some("emit-tokio") => blazar::TokenBinding::Tokio,
        _ => return Err(usage.into()),
    };
    let source =
        fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.to_string_lossy()))?;
    let mut optimize = true;
    let choice = match options {
        [] => None,
        [flag] if flag == "--no-opt" => {
            optimize = false;
            None
        }
        [flag, path] if flag == "--profile" => {
            let profile =
                fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
            Some(select(&source, &profile)?)
        }
        [flag, name] if flag == "--layout" => Some(name.to_str().ok_or(usage)?),
        _ => return Err(usage.into()),
    };
    let rust = if let Some(choice) = choice {
        let generated = blazar::compile_guided(&source, token, choice)
            .map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
        eprintln!("snapshot layout: {choice}");
        generated
    } else {
        blazar::compile_with_token_and_opt(&source, token, optimize)
            .map(|(rs, _)| rs)
            .map_err(|e| {
                format!(
                    "{}:{}: {}: {}",
                    path.to_string_lossy(),
                    e.line,
                    e.code,
                    e.message
                )
            })?
    };
    io::stdout()
        .lock()
        .write_all(rust.as_bytes())
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !err.is_empty() {
                eprintln!("{err}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ties_and_extremes() {
        for (costs, winner) in [
            ("0 0 0", "owned"),
            ("2 1 1", "whole"),
            ("18446744073709551615 2 1", "fields"),
        ] {
            assert_eq!(
                select("s", &format!("blazar-v1 {costs}\ns")).unwrap(),
                winner
            );
        }
    }

    #[test]
    fn balanced_cutoff_and_ties() {
        for (metrics, winner) in [
            ("100 9 0 105 8 2 106 0 0", "whole"),
            ("101 2 4 100 2 5 105 2 3", "fields"),
            ("101 2 4 100 2 4 100 2 4", "whole"),
            ("1 0 0 1 0 0 1 0 0", "owned"),
            (
                "18446744073709551615 1 2 18446744073709551614 2 1 18446744073709551615 3 3",
                "owned",
            ),
        ] {
            assert_eq!(
                select("s", &format!("blazar-v2 {metrics}\ns")).unwrap(),
                winner
            );
        }
    }

    #[test]
    fn minimax_ratios_and_ties() {
        let a = "1 1 1 2 2 2 5 3 3";
        let b = "3000 1 1 2100 2 2 1000 3 3";
        for traces in [format!("2 {a} {b}"), format!("3 {b} {a} {b}")] {
            assert_eq!(
                select("s", &format!("blazar-v3 {traces}\ns")).unwrap(),
                "whole"
            );
        }
        for (rows, name) in [
            ("2 1 1 1 9 2 1 2 1  1 8 1 2 1 1 2 3 1", "fields"),
            ("2 1 1 1 1 1 1 1 1  1 1 9 2 1 2 2 1 3", "whole"),
            ("1 1 1 1 1 1 1 1 1  1 1 1 1 1 1 1 1 1", "owned"),
            (
                "18446744073709551615 0 0 18446744073709551614 1 1 18446744073709551615 0 0  1 0 0 1 0 0 1 0 0",
                "whole",
            ),
        ] {
            assert_eq!(
                select("s", &format!("blazar-v3 2 {rows}\ns")).unwrap(),
                name
            );
        }
    }

    #[test]
    fn reject_bad_or_stale_profiles() {
        let row = "1 2 3 4 5 6 7 8 9";
        for data in [
            format!("1 {row}"),
            format!("2 {row}"),
            format!("2 {row} {row} 0"),
            format!("2 {row} 0 2 3 4 5 6 7 8 9"),
            "0".into(),
        ] {
            assert!(select("s", &format!("blazar-v3 {data}\ns")).is_err());
        }
        assert!(select("s", &format!("blazar-v3 2 {row} {row}\nx")).is_err());
        for profile in [
            "blazar-v1 1 2 3\ns ",
            "blazar-v2 1 2 3\ns",
            "blazar-v2 1 2 3 0 2 3 1 2 3\ns",
            "blazar-v2 1 2 3 1 2 3 1 2 3 4\ns",
            "blazar-v2 1 2 3 1 2 3 1 2 3\nx",
            "blazar-v1 1 2\ns",
            "blazar-v1 1 2 3 4\ns",
            "blazar-v1 -1 2 3\ns",
            "blazar-v1 18446744073709551616 2 3\ns",
        ] {
            assert!(select("s", profile).is_err());
        }
    }

    #[test]
    fn reject_ambiguous_or_invalid_input() {
        for source in [
            "",
            "snapshot fields S { a: bool }",
            "snapshot S { a: bool } snapshot T { b: bool }",
            "snapshot S { a: CancellationToken }",
        ] {
            assert!(
                blazar::compile_guided(source, blazar::TokenBinding::Fixture, "owned").is_err()
            );
        }
    }
}
