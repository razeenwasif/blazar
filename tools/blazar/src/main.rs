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

fn render_errors(path: &std::path::Path, errors: &[blazar::ModuleDiagnostic]) -> String {
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    blazar::format_diagnostics_terminal(errors, &|file| {
        let name = std::path::Path::new(file);
        let resolved = if name.is_absolute() || name == path || name.starts_with(dir) {
            name.to_owned()
        } else {
            dir.join(name)
        };
        fs::read_to_string(resolved).ok()
    })
}

// Keep the stable file:line: CODE: prefix on emit and lock commands.
fn legacy_error(path: &std::path::Path, e: blazar::ModuleDiagnostic) -> String {
    let header = format!("{}:{}: {}: {}", e.file, e.line, e.code, e.message);
    let rendered = render_errors(path, &[e]);
    match rendered.split_once('\n') {
        Some((_, body)) => format!("{header}\n{body}"),
        None => header,
    }
}

fn report(
    path: &std::path::Path,
    errors: &[blazar::ModuleDiagnostic],
    json: bool,
) -> Result<(), String> {
    if json {
        emit_json_diagnostics(
            &errors
                .iter()
                .map(blazar::ModuleDiagnostic::to_json)
                .collect::<Vec<_>>(),
        )?;
    }
    if errors.is_empty() {
        Ok(())
    } else if json {
        Err(String::new())
    } else {
        Err(render_errors(path, errors))
    }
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
    let mut enforce_contracts = false;
    let mut enforce_budgets = false;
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
            "--enforce-contracts" => enforce_contracts = true,
            "--enforce-budgets" => enforce_budgets = true,
            s if s.starts_with('-') => {
                return Err(format!("unknown flag `{s}` for `blazar build`"));
            }
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let target = blazar::toolchain::resolve_target(target_flag.as_deref())?;
    let active_contracts = !release || enforce_contracts;
    let report = blazar::toolchain::build_binary_with_enforcement(
        &blazar::toolchain::BuildOptions {
            input,
            output,
            target,
            release,
            fast_codegen,
            cache_dir: None,
        },
        active_contracts,
        enforce_budgets,
    )?;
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
    let mut explicit_compiled = false;
    let mut release = false;
    let mut enforce_contracts = false;
    let mut enforce_budgets = false;
    let mut det_sched = false;
    let mut sched_trace = false;
    let mut sched_policy = blazar::sched::SchedPolicy::Pct;
    let mut sched_seed = blazar::testing::DEFAULT_SEED;
    let mut sched_case: u64 = 0;
    let mut extra_args = Vec::new();
    let mut passthrough = false;
    let mut i = 0;
    while i < args.len() {
        let s = args[i].to_string_lossy();
        if passthrough { extra_args.push(s.into_owned()); i += 1; continue; }
        match s.as_ref() {
            "--" => passthrough = true,
            "--fast" => fast = true,
            "--compiled" => { fast = false; explicit_compiled = true; }
            "--release" => release = true,
            "--enforce-contracts" => enforce_contracts = true,
            "--enforce-budgets" => enforce_budgets = true,
            "--det-sched" => { det_sched = true; fast = true; }
            "--sched-trace" => { sched_trace = true; det_sched = true; fast = true; }
            "--sched-policy" => {
                i += 1;
                let v = args.get(i).ok_or("expected policy after `--sched-policy`")?.to_string_lossy();
                sched_policy = blazar::sched::SchedPolicy::parse(&v)?;
                det_sched = true; fast = true;
            }
            "--seed" => {
                i += 1;
                let v = args.get(i).ok_or("expected integer after `--seed`")?.to_string_lossy();
                sched_seed = v.parse::<u64>().map_err(|_| format!("invalid `--seed` value `{v}`"))?;
            }
            "--replay-sched" => {
                i += 1;
                let v = args.get(i).ok_or("expected `bs1_` token after `--replay-sched`")?.to_string_lossy();
                let r = blazar::sched::decode_sched_replay_token(&v)?;
                sched_policy = r.policy; sched_seed = r.seed; sched_case = r.case_idx;
                det_sched = true; fast = true;
            }
            f if f.starts_with('-') => return Err(format!("unknown flag `{f}` for `blazar run`")),
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    if det_sched && explicit_compiled {
        return Err("`--det-sched` is supported only in `--fast` (interpreter) mode".into());
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let active_contracts = !release || enforce_contracts;
    if det_sched {
        let sched = blazar::sched::DetScheduler::new(sched_policy, sched_seed, sched_case);
        let run_res = blazar::interp::run_main_project_with_scheduler(&input, true, &extra_args, active_contracts, enforce_budgets, sched);
        match run_res {
            Ok((_, trace)) => {
                if sched_trace { for l in trace { eprintln!("  [sched] {l}"); } }
                return Ok(());
            }
            Err((err, trace)) => {
                let tok = blazar::sched::encode_sched_replay_token(sched_policy, sched_seed, sched_case, &[]);
                for l in trace { eprintln!("  [sched] {l}"); }
                let args_suffix = if extra_args.is_empty() { String::new() } else { format!(" -- {}", extra_args.join(" ")) };
                return Err(format!("{err}\n  replay: blazar run --fast --replay-sched {tok} {}{args_suffix}", input.display()));
            }
        }
    }
    blazar::toolchain::run_program_with_enforcement(&input, fast, &extra_args, release, active_contracts, enforce_budgets)
}

fn run_test(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut opts = blazar::testing::TestOptions::default();
    let mut json_out = false;
    let mut mutate = false;
    let mut max_mutants: usize = blazar::testing::MAX_MUTANTS_DEFAULT;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "--fast" => opts.fast = true,
            "--compiled" => opts.fast = false,
            "--json" => json_out = true,
            "--mutate" => mutate = true,
            "--det-sched" => opts.det_sched = true,
            "--sched-trace" => { opts.sched_trace = true; opts.det_sched = true; }
            "--sched-policy" => {
                i += 1;
                let v = args.get(i).ok_or("expected policy after `--sched-policy`")?.to_string_lossy();
                opts.sched_policy = blazar::sched::SchedPolicy::parse(&v)?;
                opts.det_sched = true;
            }
            "--filter" | "-run" => {
                i += 1;
                opts.filter = Some(
                    args.get(i)
                        .ok_or("expected filter pattern")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--seed" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--seed`")?
                    .to_string_lossy();
                opts.seed = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid `--seed` value `{raw}`"))?;
            }
            "--cases" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--cases`")?
                    .to_string_lossy();
                let n = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid `--cases` value `{raw}`"))?;
                if n == 0 {
                    return Err("`--cases` must be >= 1".into());
                }
                opts.cases = n;
            }
            "--timeout-ms" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--timeout-ms`")?
                    .to_string_lossy();
                let n = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid `--timeout-ms` value `{raw}`"))?;
                if n == 0 {
                    return Err("`--timeout-ms` must be >= 1".into());
                }
                opts.timeout_ms = n;
            }
            "--replay" => {
                i += 1;
                opts.replay = Some(
                    args.get(i)
                        .ok_or("expected replay token after `--replay`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--mutate-file" => {
                i += 1;
                opts.mutate_file = Some(
                    args.get(i)
                        .ok_or("expected filename after `--mutate-file`")?
                        .to_string_lossy()
                        .into_owned(),
                );
            }
            "--max-mutants" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--max-mutants`")?
                    .to_string_lossy();
                let n = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--max-mutants` value `{raw}`"))?;
                if n == 0 {
                    return Err("`--max-mutants` must be >= 1".into());
                }
                max_mutants = n;
            }
            s if s.starts_with('-') => return Err(format!("unknown flag `{s}` for `blazar test`")),
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    if mutate {
        let report = blazar::testing::run_mutation_testing(&input, &opts, max_mutants)?;
        if json_out {
            println!("{}", report.to_json().to_json_string());
        } else {
            let trunc_note = if report.truncated {
                format!(" [truncated at --max-mutants {max_mutants}]")
            } else {
                String::new()
            };
            println!(
                "mutate: {}/{} killed, {} survived, {} skipped ({:.1}% kill rate, {} file(s)){trunc_note}",
                report.killed,
                report.killed + report.survived,
                report.survived,
                report.skipped,
                report.kill_rate() * 100.0,
                report.files_scanned.len()
            );
            for o in &report.outcomes {
                if !o.killed && !o.skipped {
                    println!(
                        "  SURVIVED {}:{} [{}] `{}` -> `{}`",
                        o.site.file, o.site.line, o.site.kind, o.site.original, o.site.replacement
                    );
                }
            }
        }
        if report.survived > 0 {
            return Err(format!("{} mutant(s) survived", report.survived));
        }
        return Ok(());
    }

    let report = blazar::toolchain::run_tests_with_options(&input, &opts)?;
    if json_out {
        println!("{}", report.to_json().to_json_string());
        if report.has_failures() {
            return Err(format!(
                "{} test(s) failed ({} failed, {} crashed, {} timeout)",
                report.failed + report.crashed + report.timeout,
                report.failed,
                report.crashed,
                report.timeout
            ));
        }
        return Ok(());
    }
    let executed: Vec<_> = report
        .tests
        .iter()
        .filter(|t| t.verdict != blazar::testing::TestVerdict::Skipped)
        .collect();
    if executed.is_empty() {
        println!("no tests found in {}", input.display());
        return Ok(());
    }
    for r in &executed {
        println!("=== RUN   {}", r.name);
        for line in &r.stdout {
            println!("    {line}");
        }
        let ms = (r.duration_us as f64) / 1000.0;
        match r.verdict {
            blazar::testing::TestVerdict::Passed => {
                if r.cases_run > 1 {
                    println!("--- PASS: {} ({} cases, {ms:.2}ms)", r.name, r.cases_run);
                } else {
                    println!("--- PASS: {} ({ms:.2}ms)", r.name);
                }
            }
            blazar::testing::TestVerdict::Failed => {
                println!("--- FAIL: {} ({ms:.2}ms)", r.name);
                if let Some(err) = &r.error {
                    println!("    {err}");
                }
                if let Some(tok) = &r.replay_token {
                    let mode_flag = if opts.fast { "" } else { "--compiled " };
                    println!(
                        "    replay: blazar test {} {mode_flag}--filter {:?} --replay {tok}",
                        input.display(),
                        r.name
                    );
                }
            }
            blazar::testing::TestVerdict::Crashed => {
                println!("--- CRASH: {} ({ms:.2}ms)", r.name);
                if let Some(err) = &r.error {
                    println!("    {err}");
                }
                if let Some(tok) = &r.replay_token {
                    let mode_flag = if opts.fast { "" } else { "--compiled " };
                    println!(
                        "    replay: blazar test {} {mode_flag}--filter {:?} --replay {tok}",
                        input.display(),
                        r.name
                    );
                }
            }
            blazar::testing::TestVerdict::Timeout => {
                println!("--- TIMEOUT: {} ({ms:.2}ms)", r.name);
                if let Some(err) = &r.error {
                    println!("    {err}");
                }
            }
            blazar::testing::TestVerdict::Skipped => {}
        }
    }
    let failed_total = report.failed + report.crashed + report.timeout;
    if failed_total > 0 {
        println!(
            "FAIL ({failed_total}/{} failed, mode={})",
            executed.len(),
            report.mode
        );
        return Err(format!("{failed_total} test(s) failed"));
    }
    println!(
        "PASS ({}/{} passed, mode={})",
        report.passed,
        executed.len(),
        report.mode
    );
    Ok(())
}

fn run_profile(args: &[std::ffi::OsString]) -> Result<(), String> {
    let mut raw_input: Option<std::path::PathBuf> = None;
    let mut opts = blazar::profile::ProfileOptions::default();
    let mut json_mode = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].to_string_lossy();
        match a.as_ref() {
            "--fast" => opts.fast = true,
            "--compiled" => opts.fast = false,
            "--alloc" => opts.alloc = true,
            "--self-profile" => opts.self_profile = true,
            "--json" => json_mode = true,
            "--filter" => {
                i += 1;
                opts.filter = Some(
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
                opts.fixed_iters = Some(n);
            }
            "--runs" => {
                i += 1;
                let raw = args
                    .get(i)
                    .ok_or("expected integer after `--runs`")?
                    .to_string_lossy();
                let n = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid `--runs` value `{raw}`"))?;
                if n == 0 {
                    return Err("`--runs` must be >= 1".into());
                }
                opts.runs = n;
            }
            "--against" => {
                i += 1;
                opts.against = Some(std::path::PathBuf::from(
                    args.get(i).ok_or("expected path after `--against`")?,
                ));
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown flag `{s}` for `blazar profile`"));
            }
            _ => raw_input = Some(std::path::PathBuf::from(&args[i])),
        }
        i += 1;
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let report = blazar::profile::run_profile(&input, &opts)?;
    if json_mode {
        println!("{}", report.to_json().to_json_string());
        return Ok(());
    }
    if let Some(sp) = &report.self_profile {
        println!(
            "self-profile: parse={:.2}ms resolve={:.2}ms check={:.2}ms opt={:.2}ms emit={:.2}ms rustc={:.2}ms total={:.2}ms (cache_hit={})",
            sp.parse_us as f64 / 1000.0,
            sp.resolve_us as f64 / 1000.0,
            sp.check_us as f64 / 1000.0,
            sp.opt_us as f64 / 1000.0,
            sp.emit_us as f64 / 1000.0,
            sp.rustc_us as f64 / 1000.0,
            sp.total_us as f64 / 1000.0,
            sp.rustc_cache_hit,
        );
    }
    if report.benchmarks.is_empty() && report.self_profile.is_none() {
        println!("0 benchmarks matched.");
        return Ok(());
    }
    for b in &report.benchmarks {
        if let Some(a) = b.alloc {
            println!(
                "profile {:<28} {:>3}x{:>7} median {:>9.1} ns/op  p95 {:>9.1} ns/op  allocs={} copies={} bytes={} peak={}",
                b.name,
                b.samples,
                b.iters,
                b.median_ns_per_op,
                b.p95_ns_per_op,
                a.heap_allocs,
                a.buffer_copies,
                a.alloc_bytes,
                a.peak_bytes,
            );
        } else {
            println!(
                "profile {:<28} {:>3}x{:>7} median {:>9.1} ns/op  p95 {:>9.1} ns/op  [min {:.1}, max {:.1}]",
                b.name,
                b.samples,
                b.iters,
                b.median_ns_per_op,
                b.p95_ns_per_op,
                b.min_ns_per_op,
                b.max_ns_per_op,
            );
        }
    }
    for c in &report.comparisons {
        let tag = if c.paired_rotating {
            "paired AB/BA"
        } else {
            "baseline json"
        };
        println!(
            "against {:<28} median {:>+.1}% ({:.1} -> {:.1} ns/op, {:.2}x)  p95 {:>+.1}% [{tag}]",
            c.name,
            c.delta_median_pct,
            c.baseline_median_ns,
            c.candidate_median_ns,
            c.speedup,
            c.delta_p95_pct,
        );
    }
    if !report.missing_from_candidate.is_empty() {
        eprintln!(
            "warning: baseline benchmark(s) missing from candidate: {}",
            report.missing_from_candidate.join(", ")
        );
    }
    if !report.missing_from_baseline.is_empty() {
        eprintln!(
            "warning: candidate benchmark(s) not present in baseline: {}",
            report.missing_from_baseline.join(", ")
        );
    }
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
    let mut strict_caps = false;
    for arg in args {
        let s = arg.to_string_lossy();
        if s == "--json" {
            json_out = true;
        } else if s == "--strict-caps" {
            strict_caps = true;
        } else if s.starts_with('-') {
            return Err(format!("unknown flag `{s}` for `blazar vet`"));
        } else {
            raw_input = Some(std::path::PathBuf::from(arg));
        }
    }
    let input = blazar::toolchain::resolve_input_path(raw_input.as_deref())?;
    let warnings =
        blazar::vet::vet_path_with_options(&input, blazar::vet::VetOptions { strict_caps })
            .map_err(|original| {
                // Vet also reports non-compiler failures. Enrich only errors that
                // correspond to the original diagnostic, keeping vet's exit contract.
                if json_out {
                    return original;
                }
                let same_error = |d: &blazar::ModuleDiagnostic| {
                    original == format!("{}:{}: {}: {}", d.file, d.line, d.code, d.message)
                };
                // Entry paths and manifests can report a sibling module. Resolve
                // using the project before considering a standalone source.
                if let Err(ds) = blazar::check_project_all(&input)
                    && let Some(d) = ds.into_iter().find(same_error)
                {
                    return legacy_error(&input, d);
                }
                if !input.ends_with("blazar.toml")
                    && let Ok(src) = fs::read_to_string(&input)
                    && let Err(ds) = blazar::check_source_all(&src)
                    && let Some(d) = ds.into_iter().find(|d| {
                        original
                            == format!("{}:{}: {}: {}", input.display(), d.line, d.code, d.message)
                    })
                {
                    let rendered = d.format_rich(None, Some(&src));
                    if let Some((_, body)) = rendered.split_once('\n') {
                        return format!("{original}\n{body}");
                    }
                }
                original
            })?;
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
    let usage = "usage: blazar <version [--json] | upgrade [--check] [--version VER] [--repo OWNER/REPO] [--install-dir DIR] [--force] [--json] | init [dir] | fix [--check] [--json] [path] | doc [--markdown|--json] [std|std::mod|path] | build [path] [-o FILE] [--target os/arch] [--release] [--fast-codegen] | run [path] [--fast] [--det-sched] [--sched-policy pct|random|rr] [--sched-trace] [--seed N] [--replay-sched TOK] [-- args...] | test [path] [--fast|--compiled] [--det-sched] [--sched-policy pct|random|rr] [--sched-trace] [--filter SUBSTR] [--seed N] [--cases N] [--timeout-ms N] [--replay TOKEN] [--json] [--mutate] [--max-mutants N] | bench [path] [--compiled|--fast] [--filter SUBSTR] [--iters N] [--json] | profile [path] [--compiled|--fast] [--filter SUBSTR] [--iters N] [--runs K] [--alloc] [--self-profile] [--against PATH] [--json] | mod tidy [--check] [path] | vet [--json] [--strict-caps] [path] | lsp | fmt [--check] <files...> | check [--json] <file.blz> | check-project [--json] <root.blz|blazar.toml> | emit-project <root.blz|blazar.toml> | lock-project <blazar.toml> | emit|emit-tokio <file.blz> [--no-opt | --profile FILE | --layout owned|whole|fields|adaptive]>";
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
    if command == "profile" {
        return run_profile(rest);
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
            Err(e) => return Err(legacy_error(std::path::Path::new(path), e)),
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
        let target = std::path::Path::new(target_path);
        if command == "check-project" {
            let errors = blazar::check_project_all(target).err().unwrap_or_default();
            return report(target, &errors, json_out);
        }
        let rust = blazar::compile_project(target).map_err(|e| legacy_error(target, e))?;
        return io::stdout()
            .lock()
            .write_all(rust.as_bytes())
            .map_err(|e| e.to_string());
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
        let target = std::path::Path::new(target_path);
        let errors = blazar::check_file_all(target, &source)
            .err()
            .unwrap_or_default();
        return report(target, &errors, json_out);
    }
    let token = match command.to_str() {
        Some("emit") => blazar::TokenBinding::Fixture,
        Some("emit-tokio") => blazar::TokenBinding::Tokio,
        _ => return Err(usage.into()),
    };
    let source =
        fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.to_string_lossy()))?;
    let mut optimize = true;
    let mut enforce_contracts = false;
    let mut choice: Option<String> = None;
    let mut oi = 0usize;
    while oi < options.len() {
        let flag = options[oi].to_string_lossy();
        match flag.as_ref() {
            "--no-opt" => optimize = false,
            "--enforce-contracts" => enforce_contracts = true,
            "--enforce-budgets" => {
                return Err(
                    "`--enforce-budgets` is not supported on `blazar emit` because standalone emitted Rust stays `#![forbid(unsafe_code)]`; use `blazar test`, `blazar bench`, `blazar build --enforce-budgets`, or `blazar run --enforce-budgets`"
                        .into(),
                );
            }
            "--profile" => {
                oi += 1;
                let p = options.get(oi).ok_or(usage)?;
                let profile =
                    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.to_string_lossy()))?;
                choice = Some(select(&source, &profile)?.to_string());
            }
            "--layout" => {
                oi += 1;
                let name = options.get(oi).ok_or(usage)?.to_str().ok_or(usage)?;
                choice = Some(name.to_string());
            }
            _ => return Err(usage.into()),
        }
        oi += 1;
    }
    let rust = if let Some(choice) = choice.as_deref() {
        let generated = blazar::compile_guided(&source, token, choice)
            .map_err(|e| format!("{}: {e}", path.to_string_lossy()))?;
        eprintln!("snapshot layout: {choice}");
        generated
    } else {
        blazar::compile_file_with_emit_options(
            std::path::Path::new(path),
            &source,
            token,
            optimize,
            blazar::EmitOptions {
                include_tests: false,
                include_benches: false,
                enforce_contracts,
                enforce_budgets: false,
                budget_external_alloc: false,
                verify_asm_parity: false,
            },
        )
        .map(|(rs, _)| rs)
        .map_err(|e| legacy_error(std::path::Path::new(path), e))?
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
