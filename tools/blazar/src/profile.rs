//! Wave E4A (`T1.7` part 2): Unified `blazar profile` consolidating:
//! - Multi-sample benchmark summaries (median, p95, min, max `ns/op`)
//! - `--against <baseline.json | baseline.blz | baseline/blazar.toml>` comparative profiling
//!   with paired rotating A/B (`AB, BA, ...`) execution and median + p95 deltas
//! - `--alloc` heap allocation & peak-byte profiling (`#![forbid(unsafe_code)]` exact counters
//!   in `--fast` mode; opt-in harness-side tracking allocator outside emitted user modules in
//!   `--compiled` mode so all emitted Blazar code stays `#![forbid(unsafe_code)]`)
//! - `--self-profile` compiler phase breakdown (`parse`, `resolve`, `check`, `opt`, `emit`, `rustc`)

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use crate::cache::{
    atomic_publish_file, bench_cache_key, default_cache_dir, next_temp_suffix,
};
use crate::interp::AllocStats;
use crate::json::{self, JsonValue};
use crate::toolchain::{attach_blazar_simd_if_needed, blazar_simd_fingerprint};

#[derive(Debug, Clone)]
pub struct ProfileOptions {
    pub fast: bool,
    pub filter: Option<String>,
    pub fixed_iters: Option<u64>,
    pub runs: usize,
    pub alloc: bool,
    pub self_profile: bool,
    pub against: Option<PathBuf>,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        Self {
            fast: false,
            filter: None,
            fixed_iters: None,
            runs: 5,
            alloc: false,
            self_profile: false,
            against: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct BenchmarkProfile {
    pub name: String,
    pub iters: u64,
    pub samples: usize,
    pub median_ns_per_op: f64,
    pub p95_ns_per_op: f64,
    pub min_ns_per_op: f64,
    pub max_ns_per_op: f64,
    pub alloc: Option<AllocStats>,
}

#[derive(Debug, Clone)]
pub struct AgainstDelta {
    pub name: String,
    pub baseline_median_ns: f64,
    pub candidate_median_ns: f64,
    pub delta_median_pct: f64,
    pub baseline_p95_ns: f64,
    pub candidate_p95_ns: f64,
    pub delta_p95_pct: f64,
    pub speedup: f64,
    pub paired_rotating: bool,
}

#[derive(Debug, Clone, Default)]
pub struct SelfProfileReport {
    pub parse_us: u128,
    pub resolve_us: u128,
    pub check_us: u128,
    pub opt_us: u128,
    pub emit_us: u128,
    pub rustc_us: u128,
    pub total_us: u128,
    pub rustc_cache_hit: bool,
}

#[derive(Debug, Clone)]
pub struct ProfileReport {
    pub schema_version: u64,
    pub mode: &'static str,
    pub benchmarks: Vec<BenchmarkProfile>,
    pub comparisons: Vec<AgainstDelta>,
    pub missing_from_candidate: Vec<String>,
    pub missing_from_baseline: Vec<String>,
    pub self_profile: Option<SelfProfileReport>,
}

impl ProfileReport {
    pub fn to_json(&self) -> JsonValue {
        let benches = self
            .benchmarks
            .iter()
            .map(|b| {
                let mut fields = vec![
                    ("name", JsonValue::from(b.name.as_str())),
                    ("iters", JsonValue::Int(b.iters as i64)),
                    ("samples", JsonValue::Int(b.samples as i64)),
                    ("median_ns_per_op", JsonValue::Float(b.median_ns_per_op)),
                    ("p95_ns_per_op", JsonValue::Float(b.p95_ns_per_op)),
                    ("min_ns_per_op", JsonValue::Float(b.min_ns_per_op)),
                    ("max_ns_per_op", JsonValue::Float(b.max_ns_per_op)),
                ];
                if let Some(a) = b.alloc {
                    fields.push((
                        "alloc",
                        JsonValue::from_obj([
                            ("heap_allocs", JsonValue::Int(a.heap_allocs as i64)),
                            ("buffer_copies", JsonValue::Int(a.buffer_copies as i64)),
                            ("alloc_bytes", JsonValue::Int(a.alloc_bytes as i64)),
                            ("peak_bytes", JsonValue::Int(a.peak_bytes as i64)),
                        ]),
                    ));
                }
                JsonValue::from_obj(fields)
            })
            .collect();
        let comps = self
            .comparisons
            .iter()
            .map(|c| {
                JsonValue::from_obj([
                    ("name", JsonValue::from(c.name.as_str())),
                    ("baseline_median_ns", JsonValue::Float(c.baseline_median_ns)),
                    (
                        "candidate_median_ns",
                        JsonValue::Float(c.candidate_median_ns),
                    ),
                    ("delta_median_pct", JsonValue::Float(c.delta_median_pct)),
                    ("baseline_p95_ns", JsonValue::Float(c.baseline_p95_ns)),
                    ("candidate_p95_ns", JsonValue::Float(c.candidate_p95_ns)),
                    ("delta_p95_pct", JsonValue::Float(c.delta_p95_pct)),
                    ("speedup", JsonValue::Float(c.speedup)),
                    ("paired_rotating", JsonValue::Bool(c.paired_rotating)),
                ])
            })
            .collect();
        let missing_cand: Vec<JsonValue> = self
            .missing_from_candidate
            .iter()
            .map(|s| JsonValue::from(s.as_str()))
            .collect();
        let missing_base: Vec<JsonValue> = self
            .missing_from_baseline
            .iter()
            .map(|s| JsonValue::from(s.as_str()))
            .collect();
        let self_prof = match &self.self_profile {
            Some(sp) => JsonValue::from_obj([
                ("parse_us", JsonValue::Int(sp.parse_us as i64)),
                ("resolve_us", JsonValue::Int(sp.resolve_us as i64)),
                ("check_us", JsonValue::Int(sp.check_us as i64)),
                ("opt_us", JsonValue::Int(sp.opt_us as i64)),
                ("emit_us", JsonValue::Int(sp.emit_us as i64)),
                ("rustc_us", JsonValue::Int(sp.rustc_us as i64)),
                ("total_us", JsonValue::Int(sp.total_us as i64)),
                ("rustc_cache_hit", JsonValue::Bool(sp.rustc_cache_hit)),
            ]),
            None => JsonValue::Null,
        };
        JsonValue::from_obj([
            ("schema_version", JsonValue::Int(self.schema_version as i64)),
            ("mode", JsonValue::from(self.mode)),
            ("benchmarks", JsonValue::Array(benches)),
            ("comparisons", JsonValue::Array(comps)),
            ("missing_from_candidate", JsonValue::Array(missing_cand)),
            ("missing_from_baseline", JsonValue::Array(missing_base)),
            ("self_profile", self_prof),
        ])
    }
}

pub fn run_profile(input: &Path, opts: &ProfileOptions) -> Result<ProfileReport, String> {
    let mode = if opts.fast { "fast" } else { "compiled" };
    let self_profile = if opts.self_profile {
        Some(run_self_profile(input, !opts.fast)?)
    } else {
        None
    };

    let runs = opts.runs.max(1);

    if let Some(against_path) = &opts.against {
        let is_json = against_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("json"));
        if is_json {
            let baseline_map = load_baseline_json(against_path, mode)?;
            let candidate = sample_benchmarks(input, opts, runs)?;
            let (comparisons, missing_from_candidate, missing_from_baseline) =
                compare_against_map(&baseline_map, &candidate, false);
            return Ok(ProfileReport {
                schema_version: 1,
                mode,
                benchmarks: candidate,
                comparisons,
                missing_from_candidate,
                missing_from_baseline,
                self_profile,
            });
        }
        // Paired rotating A/B comparison (`AB, BA, AB, BA, ...`) against a baseline Blazar target!
        let resolved_base = crate::toolchain::resolve_input_path(Some(against_path))?;
        let (baseline_profs, candidate_profs) =
            sample_paired_rotating(&resolved_base, input, opts, runs)?;
        let baseline_map: BTreeMap<String, (f64, f64)> = baseline_profs
            .iter()
            .map(|b| (b.name.clone(), (b.median_ns_per_op, b.p95_ns_per_op)))
            .collect();
        let (comparisons, missing_from_candidate, missing_from_baseline) =
            compare_against_map(&baseline_map, &candidate_profs, true);
        return Ok(ProfileReport {
            schema_version: 1,
            mode,
            benchmarks: candidate_profs,
            comparisons,
            missing_from_candidate,
            missing_from_baseline,
            self_profile,
        });
    }

    let benchmarks = sample_benchmarks(input, opts, runs)?;

    Ok(ProfileReport {
        schema_version: 1,
        mode,
        benchmarks,
        comparisons: Vec::new(),
        missing_from_candidate: Vec::new(),
        missing_from_baseline: Vec::new(),
        self_profile,
    })
}

fn run_self_profile(input: &Path, include_rustc: bool) -> Result<SelfProfileReport, String> {
    let total_start = Instant::now();
    let is_manifest = input.file_name().and_then(|s| s.to_str()) == Some("blazar.toml");
    let has_enclosing = crate::modules::find_enclosing_manifest(input).is_some();

    let (parse_us, resolve_us, check_us, opt_us, emit_us, emitted_rs) =
        if !is_manifest && !has_enclosing {
            let src =
                fs::read_to_string(input).map_err(|e| format!("{}: {e}", input.display()))?;
            let has_mods = src.lines().any(|l| {
                let t = l.trim_start();
                t.starts_with("mod ")
                    || t.starts_with("pub mod ")
                    || t.starts_with("pub use ")
                    || (t.starts_with("use ") && !t.starts_with("use std::"))
            });
            if !has_mods {
                let (p, c, o, e, rs) = crate::self_profile_single_source(&src)?;
                (p, 0, c, o, e, rs)
            } else {
                profile_project_phases(input)?
            }
        } else {
            profile_project_phases(input)?
        };

    let mut rustc_us = 0u128;
    let rustc_cache_hit = false;
    if include_rustc {
        // Time ONLY rustc on the already-emitted Rust source (never re-parsing/re-checking!).
        let tmp_dir = crate::testing::create_exclusive_temp_dir("blazar-selfprof")?;
        let has_main = emitted_rs.contains("\nfn main(")
            || emitted_rs.contains("\npub fn main(")
            || emitted_rs.starts_with("fn main(")
            || emitted_rs.starts_with("pub fn main(");
        let rs_file = tmp_dir.join("selfprof.rs");
        let out_file = tmp_dir.join(if has_main { "selfprof.bin" } else { "selfprof.rlib" });
        let write_res = fs::write(&rs_file, &emitted_rs)
            .map_err(|e| format!("write self-profile rs: {e}"));
        if let Err(e) = write_res {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
        let cache_dir = default_cache_dir();
        let _ = fs::create_dir_all(&cache_dir);
        let mut cmd = Command::new("rustc");
        cmd.args([
            "--edition=2024",
            if has_main {
                "--crate-type=bin"
            } else {
                "--crate-type=lib"
            },
            "--crate-name=blazar_selfprof",
            "-C",
            "overflow-checks=on",
            "-A",
            "warnings",
            "-o",
        ])
        .arg(&out_file)
        .arg(&rs_file);
        if let Err(e) = attach_blazar_simd_if_needed(&mut cmd, &emitted_rs, &cache_dir, None, false) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return Err(e);
        }
        let t_rustc = Instant::now();
        let out = cmd.output();
        rustc_us = t_rustc.elapsed().as_micros();
        let _ = fs::remove_dir_all(&tmp_dir);
        let out = out.map_err(|e| format!("invoke rustc for self-profile: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "rustc self-profile check failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }

    Ok(SelfProfileReport {
        parse_us,
        resolve_us,
        check_us,
        opt_us,
        emit_us,
        rustc_us,
        total_us: total_start.elapsed().as_micros(),
        rustc_cache_hit,
    })
}

fn profile_project_phases(
    input: &Path,
) -> Result<(u128, u128, u128, u128, u128, String), String> {
    let mut db = crate::query::QueryDb::new();
    let entry = if input.file_name().and_then(|s| s.to_str()) == Some("blazar.toml") {
        let m = crate::modules::parse_manifest(input)
            .map_err(|d| format!("{}:{}: {}: {}", d.file, d.line, d.code, d.message))?;
        input
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(&m.entry)
    } else {
        input.to_path_buf()
    };

    let t_parse = Instant::now();
    let _ = db
        .parse_module(&entry)
        .map_err(|ds| format!("{}:{}: {}: {}", ds[0].file, ds[0].line, ds[0].code, ds[0].message))?;
    let parse_us = t_parse.elapsed().as_micros();

    let t_res = Instant::now();
    let _ = db
        .module_interface(&entry)
        .map_err(|ds| format!("{}:{}: {}: {}", ds[0].file, ds[0].line, ds[0].code, ds[0].message))?;
    let resolve_us = t_res.elapsed().as_micros();

    let t_check = Instant::now();
    let checked = db.check_module(&entry);
    if !checked.is_ok() {
        let d = &checked.diagnostics[0];
        return Err(format!("{}:{}: {}: {}", d.file, d.line, d.code, d.message));
    }
    let check_us = t_check.elapsed().as_micros();

    let t_opt = Instant::now();
    let _plan = db
        .mono_plan(input)
        .map_err(|ds| format!("{}:{}: {}: {}", ds[0].file, ds[0].line, ds[0].code, ds[0].message))?;
    let opt_us = t_opt.elapsed().as_micros();

    let t_emit = Instant::now();
    let (emitted, _) = db
        .emit_rust(input)
        .map_err(|ds| format!("{}:{}: {}: {}", ds[0].file, ds[0].line, ds[0].code, ds[0].message))?;
    let emit_us = t_emit.elapsed().as_micros();

    Ok((
        parse_us,
        resolve_us,
        check_us,
        opt_us,
        emit_us,
        emitted.to_string(),
    ))
}

fn sample_benchmarks(
    input: &Path,
    opts: &ProfileOptions,
    runs: usize,
) -> Result<Vec<BenchmarkProfile>, String> {
    let mut samples_by_name: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut iters_by_name: BTreeMap<String, u64> = BTreeMap::new();
    let mut alloc_by_name: BTreeMap<String, AllocStats> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    for _ in 0..runs {
        let run_res = run_one_bench_sample(input, opts)?;
        for (bench, alloc) in run_res {
            if !samples_by_name.contains_key(&bench.name) {
                order.push(bench.name.clone());
            }
            samples_by_name
                .entry(bench.name.clone())
                .or_default()
                .push(bench.ns_per_op);
            iters_by_name.insert(bench.name.clone(), bench.iters);
            if let Some(a) = alloc {
                alloc_by_name.insert(bench.name.clone(), a);
            }
        }
    }

    Ok(summarize_samples(
        &order,
        &samples_by_name,
        &iters_by_name,
        &alloc_by_name,
    ))
}

fn sample_paired_rotating(
    baseline: &Path,
    candidate: &Path,
    opts: &ProfileOptions,
    pairs: usize,
) -> Result<(Vec<BenchmarkProfile>, Vec<BenchmarkProfile>), String> {
    let mut base_samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut base_iters: BTreeMap<String, u64> = BTreeMap::new();
    let mut base_alloc: BTreeMap<String, AllocStats> = BTreeMap::new();
    let mut base_order: Vec<String> = Vec::new();

    let mut cand_samples: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut cand_iters: BTreeMap<String, u64> = BTreeMap::new();
    let mut cand_alloc: BTreeMap<String, AllocStats> = BTreeMap::new();
    let mut cand_order: Vec<String> = Vec::new();

    let record = |res: Vec<(crate::interp::BenchRunResult, Option<AllocStats>)>,
                      samples: &mut BTreeMap<String, Vec<f64>>,
                      iters: &mut BTreeMap<String, u64>,
                      allocs: &mut BTreeMap<String, AllocStats>,
                      order: &mut Vec<String>| {
        for (b, a) in res {
            if !samples.contains_key(&b.name) {
                order.push(b.name.clone());
            }
            samples.entry(b.name.clone()).or_default().push(b.ns_per_op);
            iters.insert(b.name.clone(), b.iters);
            if let Some(al) = a {
                allocs.insert(b.name.clone(), al);
            }
        }
    };

    // Interleaved rotating order (AB, BA, AB, BA, ...) to cancel thermal / drift bias.
    for pair_idx in 0..pairs {
        if pair_idx % 2 == 0 {
            let b_res = run_one_bench_sample(baseline, opts)?;
            record(
                b_res,
                &mut base_samples,
                &mut base_iters,
                &mut base_alloc,
                &mut base_order,
            );
            let c_res = run_one_bench_sample(candidate, opts)?;
            record(
                c_res,
                &mut cand_samples,
                &mut cand_iters,
                &mut cand_alloc,
                &mut cand_order,
            );
        } else {
            let c_res = run_one_bench_sample(candidate, opts)?;
            record(
                c_res,
                &mut cand_samples,
                &mut cand_iters,
                &mut cand_alloc,
                &mut cand_order,
            );
            let b_res = run_one_bench_sample(baseline, opts)?;
            record(
                b_res,
                &mut base_samples,
                &mut base_iters,
                &mut base_alloc,
                &mut base_order,
            );
        }
    }

    Ok((
        summarize_samples(&base_order, &base_samples, &base_iters, &base_alloc),
        summarize_samples(&cand_order, &cand_samples, &cand_iters, &cand_alloc),
    ))
}

fn summarize_samples(
    order: &[String],
    samples_by_name: &BTreeMap<String, Vec<f64>>,
    iters_by_name: &BTreeMap<String, u64>,
    alloc_by_name: &BTreeMap<String, AllocStats>,
) -> Vec<BenchmarkProfile> {
    let mut out = Vec::with_capacity(order.len());
    for name in order {
        let mut xs = samples_by_name[name].clone();
        xs.sort_by(|a, b| a.total_cmp(b));
        let n = xs.len();
        let median = if n % 2 == 1 {
            xs[n / 2]
        } else {
            (xs[n / 2 - 1] + xs[n / 2]) / 2.0
        };
        let p95_idx = ((n as f64) * 0.95).ceil() as usize;
        let p95 = xs[p95_idx.saturating_sub(1).min(n - 1)];
        out.push(BenchmarkProfile {
            name: name.clone(),
            iters: iters_by_name[name],
            samples: n,
            median_ns_per_op: median,
            p95_ns_per_op: p95,
            min_ns_per_op: xs[0],
            max_ns_per_op: xs[n - 1],
            alloc: alloc_by_name.get(name).copied(),
        });
    }
    out
}

fn load_baseline_json(
    path: &Path,
    expected_mode: &str,
) -> Result<BTreeMap<String, (f64, f64)>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("read baseline JSON `{}`: {e}", path.display()))?;
    let val = json::parse(&raw)
        .map_err(|e| format!("parse baseline JSON `{}`: {e}", path.display()))?;
    if let Some(base_mode) = val.get("mode").and_then(JsonValue::as_str)
        && base_mode != expected_mode
    {
        return Err(format!(
            "baseline JSON `{}` has mode `{base_mode}`, cannot compare against `{expected_mode}` run",
            path.display()
        ));
    }
    let arr = val
        .get("benchmarks")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("baseline JSON `{}` missing `benchmarks` array", path.display()))?;
    let mut map = BTreeMap::new();
    for item in arr {
        let Some(name) = item.get("name").and_then(JsonValue::as_str) else {
            continue;
        };
        let median = json_num(item.get("median_ns_per_op"))
            .or_else(|| json_num(item.get("ns_per_op")))
            .ok_or_else(|| {
                format!(
                    "baseline benchmark `{name}` in `{}` is missing `median_ns_per_op`/`ns_per_op`",
                    path.display()
                )
            })?;
        if !median.is_finite() || median <= 0.0 {
            return Err(format!(
                "baseline benchmark `{name}` in `{}` has invalid non-positive median ({median})",
                path.display()
            ));
        }
        let p95 = json_num(item.get("p95_ns_per_op"))
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(median);
        map.insert(name.to_string(), (median, p95));
    }
    Ok(map)
}

fn json_num(v: Option<&JsonValue>) -> Option<f64> {
    match v? {
        JsonValue::Float(f) => Some(*f),
        JsonValue::Int(i) => Some(*i as f64),
        _ => None,
    }
}

fn compare_against_map(
    baseline: &BTreeMap<String, (f64, f64)>,
    candidate: &[BenchmarkProfile],
    paired_rotating: bool,
) -> (Vec<AgainstDelta>, Vec<String>, Vec<String>) {
    let mut out = Vec::new();
    let mut seen_cand = std::collections::BTreeSet::new();
    let mut missing_from_baseline = Vec::new();
    for c in candidate {
        seen_cand.insert(c.name.as_str());
        if let Some(&(base_med, base_p95)) = baseline.get(&c.name) {
            if base_med <= 0.0 || !base_med.is_finite() {
                continue;
            }
            let cand_med = c.median_ns_per_op.max(1e-9);
            let delta_med = ((cand_med - base_med) / base_med) * 100.0;
            let delta_p95 = if base_p95 > 0.0 && base_p95.is_finite() {
                ((c.p95_ns_per_op - base_p95) / base_p95) * 100.0
            } else {
                0.0
            };
            let speedup = base_med / cand_med;
            out.push(AgainstDelta {
                name: c.name.clone(),
                baseline_median_ns: base_med,
                candidate_median_ns: c.median_ns_per_op,
                delta_median_pct: delta_med,
                baseline_p95_ns: base_p95,
                candidate_p95_ns: c.p95_ns_per_op,
                delta_p95_pct: delta_p95,
                speedup,
                paired_rotating,
            });
        } else {
            missing_from_baseline.push(c.name.clone());
        }
    }
    let missing_from_candidate: Vec<String> = baseline
        .keys()
        .filter(|k| !seen_cand.contains(k.as_str()))
        .cloned()
        .collect();
    (out, missing_from_candidate, missing_from_baseline)
}

fn run_one_bench_sample(
    input: &Path,
    opts: &ProfileOptions,
) -> Result<Vec<(crate::interp::BenchRunResult, Option<AllocStats>)>, String> {
    if opts.fast {
        let rows = crate::interp::run_benches_project_with_alloc(
            input,
            opts.filter.as_deref(),
            opts.fixed_iters,
        )?;
        return Ok(rows
            .into_iter()
            .map(|(b, a)| (b, opts.alloc.then_some(a)))
            .collect());
    }
    if !opts.alloc {
        let rows = crate::toolchain::run_benches(
            input,
            false,
            opts.filter.as_deref(),
            opts.fixed_iters,
        )?;
        return Ok(rows.into_iter().map(|b| (b, None)).collect());
    }
    run_compiled_benches_with_alloc(input, opts.filter.as_deref(), opts.fixed_iters)
}

/// Compiled `--alloc` profiling: keeps emitted Blazar user code 100% `#![forbid(unsafe_code)]`
/// inside `mod __blz_b` while wrapping the outer benchmark harness with a counting `GlobalAlloc`.
fn run_compiled_benches_with_alloc(
    input: &Path,
    filter: Option<&str>,
    fixed_iters: Option<u64>,
) -> Result<Vec<(crate::interp::BenchRunResult, Option<AllocStats>)>, String> {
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

    let raw_body = crate::emit_checked_program_with_benches(&program);
    let body = crate::toolchain::strip_leading_forbid_unsafe(&raw_body);
    let mut harness = String::with_capacity(body.len() + 5120);
    harness.push_str(
        r#"#![allow(dead_code, unused_variables, unused_mut, unused_parens, unused_assignments)]
use ::std::alloc::{GlobalAlloc, Layout, System};
use ::std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct __BlzCountingAlloc;
static __BLZ_TRACK: AtomicBool = AtomicBool::new(false);
static __BLZ_ALLOCS: AtomicU64 = AtomicU64::new(0);
static __BLZ_BYTES: AtomicU64 = AtomicU64::new(0);
static __BLZ_LIVE: AtomicU64 = AtomicU64::new(0);
static __BLZ_PEAK: AtomicU64 = AtomicU64::new(0);

#[inline]
fn __blz_note_alloc(sz: u64) {
    __BLZ_ALLOCS.fetch_add(1, Ordering::Relaxed);
    __BLZ_BYTES.fetch_add(sz, Ordering::Relaxed);
    let live = __BLZ_LIVE.fetch_add(sz, Ordering::Relaxed) + sz;
    let mut peak = __BLZ_PEAK.load(Ordering::Relaxed);
    while live > peak {
        match __BLZ_PEAK.compare_exchange_weak(peak, live, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(cur) => peak = cur,
        }
    }
}

unsafe impl GlobalAlloc for __BlzCountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && __BLZ_TRACK.load(Ordering::Relaxed) {
            __blz_note_alloc(layout.size() as u64);
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() && __BLZ_TRACK.load(Ordering::Relaxed) {
            __blz_note_alloc(layout.size() as u64);
        }
        ptr
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if !new_ptr.is_null() && __BLZ_TRACK.load(Ordering::Relaxed) {
            let old_sz = layout.size() as u64;
            let new_sz = new_size as u64;
            __BLZ_ALLOCS.fetch_add(1, Ordering::Relaxed);
            __BLZ_BYTES.fetch_add(new_sz, Ordering::Relaxed);
            let live = if new_sz >= old_sz {
                let d = new_sz - old_sz;
                __BLZ_LIVE.fetch_add(d, Ordering::Relaxed) + d
            } else {
                let d = old_sz - new_sz;
                __BLZ_LIVE
                    .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| Some(cur.saturating_sub(d)))
                    .unwrap_or(0)
                    .saturating_sub(d)
            };
            let mut peak = __BLZ_PEAK.load(Ordering::Relaxed);
            while live > peak {
                match __BLZ_PEAK.compare_exchange_weak(peak, live, Ordering::Relaxed, Ordering::Relaxed) {
                    Ok(_) => break,
                    Err(cur) => peak = cur,
                }
            }
        }
        new_ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if __BLZ_TRACK.load(Ordering::Relaxed) {
            let sz = layout.size() as u64;
            let _ = __BLZ_LIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| Some(cur.saturating_sub(sz)));
        }
        unsafe { System.dealloc(ptr, layout); }
    }
}

#[global_allocator]
static __BLZ_GLOBAL_ALLOC: __BlzCountingAlloc = __BlzCountingAlloc;

mod __blz_b {
    #![forbid(unsafe_code)]
"#,
    );
    harness.push_str(body);
    // H4 fix: emit a `pub` dispatcher inside `mod __blz_b` so non-`pub` `fn bench_*` items are callable!
    harness.push_str("\n    pub fn __blz_run_bench(idx: usize) {\n        match idx {\n");
    for (idx, (_name, fn_ident)) in selected.iter().enumerate() {
        harness.push_str(&format!(
            "            {idx} => {{ ::std::hint::black_box({fn_ident}()); }}\n"
        ));
    }
    harness.push_str("            _ => {}\n        }\n    }\n}\n\nfn main() {\n    let fixed = ::std::env::args().nth(1).and_then(|s| s.parse::<u64>().ok());\n    let nonce = ::std::env::var(\"BLAZAR_BENCH_NONCE\").unwrap_or_default();\n");
    for idx in 0..selected.len() {
        harness.push_str(&format!(
            "    {{\n\
             \x20       __blz_b::__blz_run_bench({idx});\n\
             \x20       let iters: u64 = if let Some(n) = fixed {{\n\
             \x20           n.max(1)\n\
             \x20       }} else {{\n\
             \x20           let mut n: u64 = 1;\n\
             \x20           loop {{\n\
             \x20               let p0 = ::std::time::Instant::now();\n\
             \x20               for _ in 0..n {{ __blz_b::__blz_run_bench({idx}); }}\n\
             \x20               let el = p0.elapsed().as_nanos();\n\
             \x20               if el >= 20_000_000 || n >= 10_000_000 {{ break; }}\n\
             \x20               n = n.saturating_mul(4).min(10_000_000);\n\
             \x20           }}\n\
             \x20           n\n\
             \x20       }};\n\
             \x20       let t0 = ::std::time::Instant::now();\n\
             \x20       for _ in 0..iters {{ __blz_b::__blz_run_bench({idx}); }}\n\
             \x20       let ns = t0.elapsed().as_nanos().max(1);\n\
             \x20       __BLZ_ALLOCS.store(0, Ordering::SeqCst);\n\
             \x20       __BLZ_BYTES.store(0, Ordering::SeqCst);\n\
             \x20       __BLZ_LIVE.store(0, Ordering::SeqCst);\n\
             \x20       __BLZ_PEAK.store(0, Ordering::SeqCst);\n\
             \x20       __BLZ_TRACK.store(true, Ordering::SeqCst);\n\
             \x20       __blz_b::__blz_run_bench({idx});\n\
             \x20       __BLZ_TRACK.store(false, Ordering::SeqCst);\n\
             \x20       let allocs = __BLZ_ALLOCS.load(Ordering::SeqCst);\n\
             \x20       let bytes = __BLZ_BYTES.load(Ordering::SeqCst);\n\
             \x20       let peak = __BLZ_PEAK.load(Ordering::SeqCst);\n\
             \x20       println!(\"\\n{{nonce}}__BLZ_PROF\\t{idx}\\t{{iters}}\\t{{ns}}\\t{{allocs}}\\t{{bytes}}\\t{{peak}}\");\n\
             \x20       let _ = ::std::io::Write::flush(&mut ::std::io::stdout());\n\
             \x20   }}\n"
        ));
    }
    harness.push_str("}\n");

    let cache_dir = default_cache_dir();
    fs::create_dir_all(&cache_dir).map_err(|e| format!("create cache dir: {e}"))?;
    let simd_src = harness
        .contains("::blazar_simd::")
        .then_some(blazar_simd_fingerprint());
    let key = bench_cache_key(&harness, simd_src);
    let exe = std::env::consts::EXE_SUFFIX;
    let bin_path = cache_dir.join(format!("prof_alloc_{key}{exe}"));
    if !bin_path.is_file() {
        let suffix = next_temp_suffix();
        let rs_path = cache_dir.join(format!("prof_alloc_{key}-{suffix}.rs"));
        let tmp_bin = cache_dir.join(format!("prof_alloc_{key}-{suffix}.tmp{exe}"));
        fs::write(&rs_path, &harness).map_err(|e| format!("write alloc bench harness: {e}"))?;
        let mut cmd = Command::new("rustc");
        cmd.args([
            "--edition=2024",
            "--crate-name=blazar_prof_alloc",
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
            format!("invoke rustc for alloc profile: {e}")
        })?;
        if !out.status.success() {
            let _ = fs::remove_file(&tmp_bin);
            return Err(format!(
                "rustc alloc profile build failed:\n{}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        atomic_publish_file(&tmp_bin, &bin_path)?;
    }

    let nonce = format!("blz-{}-", next_temp_suffix());
    let prefix = format!("{nonce}__BLZ_PROF\t");
    let mut cmd = Command::new(&bin_path);
    cmd.env("BLAZAR_BENCH_NONCE", &nonce);
    if let Some(n) = fixed_iters {
        cmd.arg(n.to_string());
    }
    let out = cmd
        .output()
        .map_err(|e| format!("execute alloc profile binary: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "alloc profile binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut rows = vec![None; selected.len()];
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix(&prefix) {
            let parts: Vec<&str> = rest.split('\t').collect();
            if parts.len() == 6
                && let Some(idx) = parts[0].parse::<usize>().ok()
                && idx < selected.len()
            {
                let iters = parts[1].parse::<u64>().unwrap_or(1).max(1);
                let total_ns = parts[2].parse::<u128>().unwrap_or(0);
                let heap_allocs = parts[3].parse::<u64>().unwrap_or(0);
                let alloc_bytes = parts[4].parse::<u64>().unwrap_or(0);
                let peak_bytes = parts[5].parse::<u64>().unwrap_or(0);
                rows[idx] = Some((
                    crate::interp::BenchRunResult {
                        name: selected[idx].0.clone(),
                        iters,
                        total_ns,
                        ns_per_op: (total_ns as f64) / (iters as f64),
                    },
                    Some(AllocStats {
                        heap_allocs,
                        buffer_copies: 0,
                        alloc_bytes,
                        peak_bytes,
                    }),
                ));
            }
        }
    }
    let mut out_rows = Vec::with_capacity(selected.len());
    for (idx, slot) in rows.into_iter().enumerate() {
        let Some(r) = slot else {
            return Err(format!(
                "alloc profile benchmark `{}` did not emit a record",
                selected[idx].0
            ));
        };
        out_rows.push(r);
    }
    Ok(out_rows)
}
