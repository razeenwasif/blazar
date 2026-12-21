//! Phase 3c: Multi-file modules, visibility enforcement, cycle detection,
//! `blazar.toml` / `blazar.lock` reproducible dependency resolution, and
//! deterministic cross-module linking into the Phase 3b generics/monomorphization pipeline.
//!
//! Diagnostics:
//! - `E-MOD-001`: missing/ambiguous module file, duplicate `mod`, reserved prefix, or unresolved item
//! - `E-MOD-002`: invalid `super::` past crate root or malformed module path
//! - `E-MOD-003`: duplicate import binding in the same module
//! - `E-CYCLE-001`: circular module or package dependency
//! - `E-VIS-001`: private module, item, re-export, or struct field access violation
//! - `E-DEP-001`: manifest/dependency error, conflicting package name, undeclared dep, or lockfile mismatch

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::Diagnostic;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModuleDiagnostic {
    pub file: String,
    pub code: &'static str,
    pub line: usize,
    pub message: String,
}

impl ModuleDiagnostic {
    fn new(
        file: impl Into<String>,
        code: &'static str,
        line: usize,
        msg: impl Into<String>,
    ) -> Self {
        Self {
            file: file.into(),
            code,
            line,
            message: msg.into(),
        }
    }

    fn from_compiler(file: impl Into<String>, d: Diagnostic) -> Self {
        Self {
            file: file.into(),
            code: d.code,
            line: d.line,
            message: d.message,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestDep {
    pub name: String,
    pub path: String,
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub entry: String,
    pub blazar: Option<String>,
    pub edition: Option<String>,
    pub profile: Option<String>,
    pub features: BTreeSet<String>,
    pub dependencies: BTreeMap<String, ManifestDep>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockedPackage {
    pub name: String,
    pub version: String,
    pub checksum: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProject {
    pub root_package: String,
    pub packages: BTreeMap<String, LockedPackage>,
    pub lockfile: String,
}

#[derive(Debug, Clone)]
struct ModDecl {
    public: bool,
    name: String,
    line: usize,
}

#[derive(Debug, Clone)]
struct UseDecl {
    public: bool,
    path: Vec<String>,
    alias: Option<String>,
    line: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemKind {
    Fn,
    Struct,
    Enum,
    Trait,
}

#[derive(Debug, Clone)]
struct ExportedItem {
    public: bool,
    kind: ItemKind,
    /// For structs: field name -> is_pub
    fields: BTreeMap<String, bool>,
}

#[derive(Debug, Clone)]
struct ParsedModule {
    pkg: String,
    path_segs: Vec<String>,
    file: String,
    mods: Vec<ModDecl>,
    uses: Vec<UseDecl>,
    items: BTreeMap<String, ExportedItem>,
    body_source: String,
}

#[derive(Debug, Clone)]
struct ResolvedSymbol {
    mangled_name: String,
    kind: ItemKind,
    public: bool,
}

fn parent_dir_or_dot(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

// ---------------------------------------------------------------- Public API

pub fn compile_modules(
    root_file: &str,
    files: &BTreeMap<String, String>,
) -> Result<String, ModuleDiagnostic> {
    compile_modules_with_opt(root_file, files, true)
}

pub fn compile_modules_unoptimized(
    root_file: &str,
    files: &BTreeMap<String, String>,
) -> Result<String, ModuleDiagnostic> {
    compile_modules_with_opt(root_file, files, false)
}

fn compile_modules_with_opt(
    root_file: &str,
    files: &BTreeMap<String, String>,
    optimize: bool,
) -> Result<String, ModuleDiagnostic> {
    let mut pkg_files = BTreeMap::new();
    pkg_files.insert("crate".to_string(), (root_file.to_string(), files.clone()));
    let deps = BTreeMap::new();
    compile_package_graph_with_opt("crate", &pkg_files, &deps, optimize)
}

pub(crate) fn check_project_program(path: &Path) -> Result<crate::Program, ModuleDiagnostic> {
    if path.file_name().and_then(|n| n.to_str()) == Some("blazar.toml") {
        let (root_pkg, pkg_files, pkg_deps, _) = load_manifest_graph(path)?;
        Ok(compile_package_graph_core(&root_pkg, &pkg_files, &pkg_deps, true)?.0)
    } else {
        let dir = parent_dir_or_dot(path);
        let root_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
            ModuleDiagnostic::new(
                path.display().to_string(),
                "E-MOD-001",
                1,
                "invalid root file path",
            )
        })?;
        let files = collect_blz_files(dir)?;
        let mut pkg_files = BTreeMap::new();
        pkg_files.insert("__root".to_string(), (root_name.to_string(), files));
        let mut pkg_deps = BTreeMap::new();
        pkg_deps.insert("__root".to_string(), BTreeMap::new());
        Ok(compile_package_graph_core("__root", &pkg_files, &pkg_deps, true)?.0)
    }
}

pub fn compile_project(path: &Path) -> Result<String, ModuleDiagnostic> {
    compile_project_with_opt(path, true)
}

pub fn compile_project_unoptimized(path: &Path) -> Result<String, ModuleDiagnostic> {
    compile_project_with_opt(path, false)
}

fn compile_project_with_opt(path: &Path, optimize: bool) -> Result<String, ModuleDiagnostic> {
    if path.file_name().and_then(|n| n.to_str()) == Some("blazar.toml") {
        let (root_pkg, pkg_files, pkg_deps, _) = load_manifest_graph(path)?;
        compile_package_graph_with_opt(&root_pkg, &pkg_files, &pkg_deps, optimize)
    } else {
        let dir = parent_dir_or_dot(path);
        let root_name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
            ModuleDiagnostic::new(
                path.display().to_string(),
                "E-MOD-001",
                1,
                "invalid root file path",
            )
        })?;
        let files = collect_blz_files(dir)?;
        compile_modules_with_opt(root_name, &files, optimize)
    }
}

pub fn resolve_manifest(manifest_path: &Path) -> Result<ResolvedProject, ModuleDiagnostic> {
    let (root_pkg, _, _, resolved) = load_manifest_graph(manifest_path)?;
    let lockfile = format_lockfile(&resolved);
    Ok(ResolvedProject {
        root_package: root_pkg,
        packages: resolved,
        lockfile,
    })
}

pub fn generate_lockfile(manifest_path: &Path) -> Result<String, ModuleDiagnostic> {
    let (_, _, _, resolved) = load_manifest_graph_inner(manifest_path, false)?;
    Ok(format_lockfile(&resolved))
}

// ---------------------------------------------------------------- Manifest & Lockfile

pub(crate) fn parse_manifest(path: &Path) -> Result<Manifest, ModuleDiagnostic> {
    let file_str = path.display().to_string();
    let text = fs::read_to_string(path).map_err(|e| {
        ModuleDiagnostic::new(
            &file_str,
            "E-DEP-001",
            1,
            format!("cannot read manifest: {e}"),
        )
    })?;
    let mut section = String::new();
    let mut name = None;
    let mut version = None;
    let mut entry = None;
    let mut blazar_ver = None;
    let mut edition = None;
    let mut profile = None;
    let mut features = BTreeSet::new();
    let mut dependencies = BTreeMap::new();

    for (idx, raw_line) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].trim().to_string();
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(ModuleDiagnostic::new(
                &file_str,
                "E-DEP-001",
                line_no,
                format!("invalid manifest line: `{line}`"),
            ));
        };
        let key = k.trim();
        let val = v.trim();
        match section.as_str() {
            "package" => {
                let s = unquote(val).ok_or_else(|| {
                    ModuleDiagnostic::new(&file_str, "E-DEP-001", line_no, "expected quoted string")
                })?;
                match key {
                    "name" => name = Some(s),
                    "version" => version = Some(s),
                    "entry" => entry = Some(s),
                    "blazar" => {
                        if let Err(msg) = crate::compat::check_blazar_version(&s) {
                            return Err(ModuleDiagnostic::new(
                                &file_str,
                                "E-COMPAT-001",
                                line_no,
                                msg,
                            ));
                        }
                        blazar_ver = Some(s);
                    }
                    "edition" => {
                        if let Err(msg) = crate::compat::check_edition(&s) {
                            return Err(ModuleDiagnostic::new(
                                &file_str,
                                "E-COMPAT-002",
                                line_no,
                                msg,
                            ));
                        }
                        edition = Some(s);
                    }
                    "profile" => {
                        if let Err(msg) = crate::compat::Profile::parse(&s) {
                            return Err(ModuleDiagnostic::new(
                                &file_str,
                                "E-COMPAT-002",
                                line_no,
                                msg,
                            ));
                        }
                        profile = Some(s);
                    }
                    _ => {}
                }
            }
            "features" => {
                if val == "true" {
                    features.insert(key.to_string());
                } else if val != "false" {
                    return Err(ModuleDiagnostic::new(
                        &file_str,
                        "E-COMPAT-002",
                        line_no,
                        format!("feature flag `{key}` must be `true` or `false`"),
                    ));
                }
            }
            "dependencies" => {
                if dependencies.contains_key(key) {
                    return Err(ModuleDiagnostic::new(
                        &file_str,
                        "E-DEP-001",
                        line_no,
                        format!("duplicate dependency `{key}`"),
                    ));
                }
                let dep = parse_dep_inline(key, val, &file_str, line_no)?;
                dependencies.insert(key.to_string(), dep);
            }
            _ => {}
        }
    }

    let name = name.ok_or_else(|| {
        ModuleDiagnostic::new(&file_str, "E-DEP-001", 1, "missing `[package].name`")
    })?;
    let version = version.unwrap_or_else(|| "0.1.0".to_string());
    let entry = entry.unwrap_or_else(|| "main.blz".to_string());

    Ok(Manifest {
        name,
        version,
        entry,
        blazar: blazar_ver,
        edition,
        profile,
        features,
        dependencies,
    })
}

fn parse_dep_inline(
    name: &str,
    val: &str,
    file: &str,
    line: usize,
) -> Result<ManifestDep, ModuleDiagnostic> {
    if !val.starts_with('{') || !val.ends_with('}') {
        return Err(ModuleDiagnostic::new(
            file,
            "E-DEP-001",
            line,
            format!("dependency `{name}` must be an inline table `{{ path = \"...\" }}`"),
        ));
    }
    let inner = &val[1..val.len() - 1];
    let mut dep_path = None;
    let mut dep_ver = None;
    for part in inner.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let Some((k, v)) = p.split_once('=') else {
            return Err(ModuleDiagnostic::new(
                file,
                "E-DEP-001",
                line,
                format!("invalid field `{p}` in dependency `{name}`"),
            ));
        };
        let s = unquote(v.trim()).ok_or_else(|| {
            ModuleDiagnostic::new(file, "E-DEP-001", line, "expected quoted string")
        })?;
        match k.trim() {
            "path" => dep_path = Some(s),
            "version" => dep_ver = Some(s),
            _ => {}
        }
    }
    let path = dep_path.ok_or_else(|| {
        ModuleDiagnostic::new(
            file,
            "E-DEP-001",
            line,
            format!("dependency `{name}` missing `path`"),
        )
    })?;
    Ok(ManifestDep {
        name: name.to_string(),
        path,
        version: dep_ver,
    })
}

fn unquote(s: &str) -> Option<String> {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        Some(s[1..s.len() - 1].to_string())
    } else {
        None
    }
}

fn collect_blz_files(root_dir: &Path) -> Result<BTreeMap<String, String>, ModuleDiagnostic> {
    let mut out = BTreeMap::new();
    collect_blz_recursive(root_dir, root_dir, &mut out)?;
    Ok(out)
}

fn collect_blz_recursive(
    base: &Path,
    cur: &Path,
    out: &mut BTreeMap<String, String>,
) -> Result<(), ModuleDiagnostic> {
    let entries = fs::read_dir(cur).map_err(|e| {
        ModuleDiagnostic::new(cur.display().to_string(), "E-MOD-001", 1, e.to_string())
    })?;
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|d| d.path())).collect();
    paths.sort();
    for p in paths {
        if let Ok(meta) = p.symlink_metadata()
            && meta.file_type().is_symlink()
        {
            return Err(ModuleDiagnostic::new(
                p.display().to_string(),
                "E-MOD-001",
                1,
                "symlinks are not permitted in Blazar package trees",
            ));
        }
        if p.is_dir() {
            collect_blz_recursive(base, &p, out)?;
        } else if p.extension().and_then(|s| s.to_str()) == Some("blz") {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&p).map_err(|e| {
                ModuleDiagnostic::new(p.display().to_string(), "E-MOD-001", 1, e.to_string())
            })?;
            out.insert(rel, text);
        }
    }
    Ok(())
}

/// Deterministic 64-bit FNV-1a content digest binding manifest semantics + sorted `.blz` files.
fn compute_package_checksum(
    manifest_text: &str,
    version: &str,
    files: &BTreeMap<String, String>,
) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(0x100000001b3);
        }
    };
    feed(manifest_text.as_bytes());
    feed(b"\0");
    feed(version.as_bytes());
    feed(b"\0");
    for (k, v) in files {
        feed(k.as_bytes());
        feed(b"\0");
        feed(v.as_bytes());
        feed(b"\0");
    }
    format!("fnv1a64:{hash:016x}")
}

fn format_lockfile(pkgs: &BTreeMap<String, LockedPackage>) -> String {
    let mut out = String::from("# Generated by Blazar Phase 3c. Deterministic lockfile.\n");
    for pkg in pkgs.values() {
        out.push_str("\n[[package]]\n");
        out.push_str(&format!("name = \"{}\"\n", pkg.name));
        out.push_str(&format!("version = \"{}\"\n", pkg.version));
        out.push_str(&format!("checksum = \"{}\"\n", pkg.checksum));
    }
    out
}

fn parse_lockfile(path: &Path) -> Result<BTreeMap<String, LockedPackage>, ModuleDiagnostic> {
    let file_str = path.display().to_string();
    let text = fs::read_to_string(path).map_err(|e| {
        ModuleDiagnostic::new(
            &file_str,
            "E-DEP-001",
            1,
            format!("cannot read lockfile: {e}"),
        )
    })?;
    let mut pkgs = BTreeMap::new();
    let mut in_pkg = false;
    let mut cur_name: Option<String> = None;
    let mut cur_ver: Option<String> = None;
    let mut cur_sum: Option<String> = None;

    let flush = |pkgs: &mut BTreeMap<String, LockedPackage>,
                 in_pkg: &mut bool,
                 cn: &mut Option<String>,
                 cv: &mut Option<String>,
                 cs: &mut Option<String>,
                 line: usize|
     -> Result<(), ModuleDiagnostic> {
        if !*in_pkg {
            return Ok(());
        }
        *in_pkg = false;
        let (Some(n), Some(v), Some(s)) = (cn.take(), cv.take(), cs.take()) else {
            return Err(ModuleDiagnostic::new(
                &file_str,
                "E-DEP-001",
                line,
                "incomplete `[[package]]` record in `blazar.lock`",
            ));
        };
        if pkgs.contains_key(&n) {
            return Err(ModuleDiagnostic::new(
                &file_str,
                "E-DEP-001",
                line,
                format!("duplicate package `{n}` in `blazar.lock`"),
            ));
        }
        pkgs.insert(
            n.clone(),
            LockedPackage {
                name: n,
                version: v,
                checksum: s,
            },
        );
        Ok(())
    };

    for (idx, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if line == "[[package]]" {
            flush(
                &mut pkgs,
                &mut in_pkg,
                &mut cur_name,
                &mut cur_ver,
                &mut cur_sum,
                idx + 1,
            )?;
            in_pkg = true;
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(ModuleDiagnostic::new(
                &file_str,
                "E-DEP-001",
                idx + 1,
                format!("invalid lockfile line: `{line}`"),
            ));
        };
        let s = unquote(v.trim()).ok_or_else(|| {
            ModuleDiagnostic::new(&file_str, "E-DEP-001", idx + 1, "expected quoted string")
        })?;
        match k.trim() {
            "name" => cur_name = Some(s),
            "version" => cur_ver = Some(s),
            "checksum" => cur_sum = Some(s),
            _ => {}
        }
    }
    flush(
        &mut pkgs,
        &mut in_pkg,
        &mut cur_name,
        &mut cur_ver,
        &mut cur_sum,
        1,
    )?;
    Ok(pkgs)
}

type PackageFilesMap = BTreeMap<String, (String, BTreeMap<String, String>)>;
type PackageDepsMap = BTreeMap<String, BTreeMap<String, String>>;

fn load_manifest_graph(
    manifest_path: &Path,
) -> Result<
    (
        String,
        PackageFilesMap,
        PackageDepsMap,
        BTreeMap<String, LockedPackage>,
    ),
    ModuleDiagnostic,
> {
    load_manifest_graph_inner(manifest_path, true)
}

fn load_manifest_graph_inner(
    manifest_path: &Path,
    verify_lock: bool,
) -> Result<
    (
        String,
        PackageFilesMap,
        PackageDepsMap,
        BTreeMap<String, LockedPackage>,
    ),
    ModuleDiagnostic,
> {
    let mut pkg_files: PackageFilesMap = BTreeMap::new();
    let mut pkg_deps: PackageDepsMap = BTreeMap::new();
    let mut locked: BTreeMap<String, LockedPackage> = BTreeMap::new();
    let mut stack: Vec<(PathBuf, String)> = Vec::new();
    let mut visited: BTreeSet<PathBuf> = BTreeSet::new();
    let mut seen_pkg_paths: BTreeMap<String, PathBuf> = BTreeMap::new();

    let root_manifest = parse_manifest(manifest_path)?;
    let root_name = root_manifest.name.clone();

    load_pkg_recursive(
        manifest_path,
        &mut stack,
        &mut visited,
        &mut seen_pkg_paths,
        &mut pkg_files,
        &mut pkg_deps,
        &mut locked,
    )?;

    if verify_lock {
        let lock_path = parent_dir_or_dot(manifest_path).join("blazar.lock");
        if lock_path.exists() {
            let expected = parse_lockfile(&lock_path)?;
            for name in expected.keys() {
                if !locked.contains_key(name) {
                    return Err(ModuleDiagnostic::new(
                        lock_path.display().to_string(),
                        "E-DEP-001",
                        1,
                        format!(
                            "stale package `{name}` in `blazar.lock` is not in dependency graph"
                        ),
                    ));
                }
            }
            for (name, actual) in &locked {
                let Some(exp) = expected.get(name) else {
                    return Err(ModuleDiagnostic::new(
                        lock_path.display().to_string(),
                        "E-DEP-001",
                        1,
                        format!("package `{name}` missing from `blazar.lock`"),
                    ));
                };
                if exp.version != actual.version || exp.checksum != actual.checksum {
                    return Err(ModuleDiagnostic::new(
                        lock_path.display().to_string(),
                        "E-DEP-001",
                        1,
                        format!(
                            "lockfile mismatch for package `{name}`: expected {} ({}), found {} ({})",
                            exp.version, exp.checksum, actual.version, actual.checksum
                        ),
                    ));
                }
            }
        }
    }

    Ok((root_name, pkg_files, pkg_deps, locked))
}

#[allow(clippy::too_many_arguments)]
fn load_pkg_recursive(
    manifest_path: &Path,
    stack: &mut Vec<(PathBuf, String)>,
    visited: &mut BTreeSet<PathBuf>,
    seen_pkg_paths: &mut BTreeMap<String, PathBuf>,
    pkg_files: &mut PackageFilesMap,
    pkg_deps: &mut PackageDepsMap,
    locked: &mut BTreeMap<String, LockedPackage>,
) -> Result<(), ModuleDiagnostic> {
    let canon = fs::canonicalize(manifest_path).unwrap_or_else(|_| manifest_path.to_path_buf());
    let m = parse_manifest(manifest_path)?;
    if let Some(prev_path) = seen_pkg_paths.get(&m.name)
        && prev_path != &canon
    {
        return Err(ModuleDiagnostic::new(
            manifest_path.display().to_string(),
            "E-DEP-001",
            1,
            format!(
                "conflicting package name `{}` from `{}` and `{}`",
                m.name,
                prev_path.display(),
                canon.display()
            ),
        ));
    }
    if let Some(pos) = stack.iter().position(|(p, _)| p == &canon) {
        let mut cycle: Vec<String> = stack[pos..].iter().map(|(_, n)| n.clone()).collect();
        cycle.push(m.name.clone());
        return Err(ModuleDiagnostic::new(
            manifest_path.display().to_string(),
            "E-CYCLE-001",
            1,
            format!("circular package dependency: {}", cycle.join(" -> ")),
        ));
    }
    if visited.contains(&canon) {
        return Ok(());
    }
    seen_pkg_paths.insert(m.name.clone(), canon.clone());
    stack.push((canon.clone(), m.name.clone()));

    let pkg_dir = parent_dir_or_dot(manifest_path);
    let files = collect_blz_files(pkg_dir)?;
    if !files.contains_key(&m.entry) {
        return Err(ModuleDiagnostic::new(
            manifest_path.display().to_string(),
            "E-DEP-001",
            1,
            format!(
                "entry file `{}` not found for package `{}`",
                m.entry, m.name
            ),
        ));
    }
    let raw_manifest = fs::read_to_string(manifest_path).unwrap_or_default();
    let checksum = compute_package_checksum(&raw_manifest, &m.version, &files);
    let mut dep_alias_map = BTreeMap::new();

    for (dep_alias, dep) in &m.dependencies {
        let dep_dir = pkg_dir.join(&dep.path);
        let dep_manifest_path = dep_dir.join("blazar.toml");
        if !dep_manifest_path.exists() {
            return Err(ModuleDiagnostic::new(
                manifest_path.display().to_string(),
                "E-DEP-001",
                1,
                format!(
                    "dependency `{dep_alias}` manifest not found at `{}`",
                    dep_manifest_path.display()
                ),
            ));
        }
        let dep_m = parse_manifest(&dep_manifest_path)?;
        if let Some(req_ver) = &dep.version
            && req_ver != &dep_m.version
        {
            return Err(ModuleDiagnostic::new(
                manifest_path.display().to_string(),
                "E-DEP-001",
                1,
                format!(
                    "dependency `{dep_alias}` version mismatch: required `{req_ver}`, found `{}`",
                    dep_m.version
                ),
            ));
        }
        dep_alias_map.insert(dep_alias.clone(), dep_m.name.clone());
        load_pkg_recursive(
            &dep_manifest_path,
            stack,
            visited,
            seen_pkg_paths,
            pkg_files,
            pkg_deps,
            locked,
        )?;
    }

    stack.pop();
    visited.insert(canon);
    if m.profile.as_deref() == Some("core") {
        for (rel, content) in &files {
            if let Err((line, msg)) = crate::compat::check_core_profile_source(content, &m.features)
            {
                return Err(ModuleDiagnostic::new(
                    pkg_dir.join(rel).display().to_string(),
                    "E-COMPAT-003",
                    line,
                    msg,
                ));
            }
        }
    }
    pkg_deps.insert(m.name.clone(), dep_alias_map);
    pkg_files.insert(m.name.clone(), (m.entry, files));
    locked.insert(
        m.name.clone(),
        LockedPackage {
            name: m.name,
            version: m.version,
            checksum,
        },
    );
    Ok(())
}

// ---------------------------------------------------------------- Module Parsing & Linking

fn compile_package_graph_with_opt(
    root_pkg: &str,
    pkg_files: &PackageFilesMap,
    pkg_deps: &PackageDepsMap,
    optimize: bool,
) -> Result<String, ModuleDiagnostic> {
    Ok(compile_package_graph_core(root_pkg, pkg_files, pkg_deps, optimize)?.1)
}

fn compile_package_graph_core(
    root_pkg: &str,
    pkg_files: &PackageFilesMap,
    pkg_deps: &PackageDepsMap,
    optimize: bool,
) -> Result<(crate::Program, String), ModuleDiagnostic> {
    let mut modules: BTreeMap<String, ParsedModule> = BTreeMap::new();
    let mut child_vis: BTreeMap<(String, String), bool> = BTreeMap::new();

    for (pkg_name, (entry_file, files)) in pkg_files {
        discover_module_tree(
            pkg_name,
            entry_file,
            &[],
            files,
            &mut modules,
            &mut child_vis,
        )?;
    }

    // Reject any user identifier using the reserved internal prefix `blzm<digits>_`
    for m in modules.values() {
        for tok in simple_tokens(&m.body_source) {
            if tok.text.starts_with("blzm")
                && let Some((head, _)) = tok.text[4..].split_once('_')
                && !head.is_empty()
                && head.bytes().all(|b| b.is_ascii_digit())
            {
                return Err(ModuleDiagnostic::new(
                    &m.file,
                    "E-MOD-001",
                    tok.line,
                    format!(
                        "identifier `{}` uses reserved internal module prefix",
                        tok.text
                    ),
                ));
            }
        }
    }

    let root_mod_id = mod_id(root_pkg, &[]);
    let mut mod_prefixes: BTreeMap<String, String> = BTreeMap::new();
    for (idx, id) in modules.keys().enumerate() {
        mod_prefixes.insert(id.clone(), format!("blzm{idx}_"));
    }

    // Root `pub fn` and `pub struct` entrypoints keep unmangled names; ALL other items
    // (including root private items!) get collision-proof `blzm<idx>_` prefixes so private
    // items cannot be reached without imports.
    let mut direct_symbols: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> = BTreeMap::new();
    for (id, m) in &modules {
        let prefix = &mod_prefixes[id];
        let mut syms = BTreeMap::new();
        for (name, item) in &m.items {
            let mangled = if id == &root_mod_id
                && item.public
                && matches!(item.kind, ItemKind::Fn | ItemKind::Struct | ItemKind::Enum)
            {
                name.clone()
            } else {
                format!("{prefix}{name}")
            };
            syms.insert(
                name.clone(),
                ResolvedSymbol {
                    mangled_name: mangled,
                    kind: item.kind,
                    public: item.public,
                },
            );
        }
        direct_symbols.insert(id.clone(), syms);
    }

    let mut mod_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for id in modules.keys() {
        mod_edges.insert(id.clone(), BTreeSet::new());
    }

    let mut exported_symbols = direct_symbols.clone();
    let mut module_imports: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> = BTreeMap::new();
    let mut resolved_use_targets: BTreeMap<String, Vec<(UseDecl, String, String)>> =
        BTreeMap::new();

    for (id, m) in &modules {
        let mut list = Vec::new();
        for u in &m.uses {
            let (target_mod, item_name) =
                resolve_use_target_module(m, u, &modules, &child_vis, pkg_deps)?;
            if target_mod != *id {
                mod_edges
                    .entry(id.clone())
                    .or_default()
                    .insert(target_mod.clone());
            }
            list.push((u.clone(), target_mod, item_name));
        }
        resolved_use_targets.insert(id.clone(), list);
    }

    let topo_order = topological_sort(&mod_edges, &modules)?;

    for id in &topo_order {
        let m = &modules[id];
        let mut imports: BTreeMap<String, ResolvedSymbol> = BTreeMap::new();
        for (u, target_mod, item_name) in &resolved_use_targets[id] {
            let Some(sym) = exported_symbols
                .get(target_mod)
                .and_then(|map| map.get(item_name))
                .cloned()
            else {
                return Err(ModuleDiagnostic::new(
                    &m.file,
                    "E-MOD-001",
                    u.line,
                    format!(
                        "unresolved import `{}`: item `{item_name}` not found in `{target_mod}`",
                        u.path.join("::")
                    ),
                ));
            };
            if target_mod != id && !sym.public {
                return Err(ModuleDiagnostic::new(
                    &m.file,
                    "E-VIS-001",
                    u.line,
                    format!("item `{item_name}` in module `{target_mod}` is private"),
                ));
            }
            let bind_name = u.alias.clone().unwrap_or_else(|| item_name.clone());
            if imports.contains_key(&bind_name) || m.items.contains_key(&bind_name) {
                return Err(ModuleDiagnostic::new(
                    &m.file,
                    "E-MOD-003",
                    u.line,
                    format!("duplicate binding `{bind_name}` in module `{id}`"),
                ));
            }
            if u.public {
                if !sym.public {
                    return Err(ModuleDiagnostic::new(
                        &m.file,
                        "E-VIS-001",
                        u.line,
                        format!("cannot re-export private item `{item_name}`"),
                    ));
                }
                let mut reexported = sym.clone();
                reexported.public = true;
                exported_symbols
                    .entry(id.clone())
                    .or_default()
                    .insert(bind_name.clone(), reexported);
            }
            imports.insert(bind_name, sym);
        }
        module_imports.insert(id.clone(), imports);
    }

    // Collect typed struct-field visibility & fn ownership metadata for Phase 3b checker
    let mut struct_field_vis: HashMap<String, (String, HashMap<String, bool>)> = HashMap::new();
    let mut fn_owner_mod: HashMap<String, String> = HashMap::new();
    for id in &topo_order {
        let m = &modules[id];
        for (local_name, sym) in &direct_symbols[id] {
            match sym.kind {
                ItemKind::Struct => {
                    let fvis: HashMap<String, bool> = m.items[local_name]
                        .fields
                        .iter()
                        .map(|(k, v)| (k.clone(), *v))
                        .collect();
                    struct_field_vis.insert(sym.mangled_name.clone(), (id.clone(), fvis));
                }
                ItemKind::Fn => {
                    fn_owner_mod.insert(sym.mangled_name.clone(), id.clone());
                }
                ItemKind::Enum | ItemKind::Trait => {}
            }
        }
    }

    let mut combined = String::new();
    for id in &topo_order {
        let m = &modules[id];
        let mut rename_map: HashMap<String, String> = HashMap::new();
        for (local_name, sym) in &direct_symbols[id] {
            if local_name != &sym.mangled_name {
                rename_map.insert(local_name.clone(), sym.mangled_name.clone());
            }
        }
        for (bind_name, sym) in &module_imports[id] {
            rename_map.insert(bind_name.clone(), sym.mangled_name.clone());
        }
        let rewritten = rewrite_module_source(&m.body_source, &rename_map, id == &root_mod_id);
        combined.push_str(&rewritten);
        combined.push('\n');
    }

    let checked_prog =
        crate::check_linked_unit(&combined, struct_field_vis, fn_owner_mod, optimize)
            .map_err(|d| ModuleDiagnostic::from_compiler(&modules[&root_mod_id].file, d))?;
    let mut emitted = crate::emit_checked_program(&checked_prog);

    // Expose root `pub use` re-exports under their public binding names in emitted Rust,
    // skipping generic templates that were monomorphized away under concrete mangled names.
    if let Some(root_uses) = resolved_use_targets.get(&root_mod_id) {
        let mut reexport_lines = String::new();
        for (u, target_mod, item_name) in root_uses {
            if u.public
                && let Some(sym) = exported_symbols
                    .get(target_mod)
                    .and_then(|map| map.get(item_name))
            {
                let bind_name = u.alias.as_deref().unwrap_or(item_name.as_str());
                if sym.mangled_name != bind_name && emitted_defines_item(&emitted, sym) {
                    reexport_lines.push_str("#[allow(unused_imports)]\n");
                    reexport_lines
                        .push_str(&format!("pub use {} as {bind_name};\n", sym.mangled_name));
                }
            }
        }
        if !reexport_lines.is_empty() {
            emitted.push('\n');
            emitted.push_str(&reexport_lines);
        }
    }
    Ok((checked_prog, emitted))
}

fn emitted_defines_item(emitted: &str, sym: &ResolvedSymbol) -> bool {
    let kw = match sym.kind {
        ItemKind::Fn => "fn ",
        ItemKind::Struct => "struct ",
        ItemKind::Enum => "enum ",
        ItemKind::Trait => "trait ",
    };
    let needle = format!("{kw}{}", sym.mangled_name);
    emitted.match_indices(&needle).any(|(pos, _)| {
        let after = pos + needle.len();
        match emitted.as_bytes().get(after) {
            None => true,
            Some(&b) => !(b.is_ascii_alphanumeric() || b == b'_'),
        }
    })
}

fn mod_id(pkg: &str, segs: &[String]) -> String {
    if segs.is_empty() {
        pkg.to_string()
    } else {
        format!("{pkg}::{}", segs.join("::"))
    }
}

fn discover_module_tree(
    pkg: &str,
    rel_file: &str,
    path_segs: &[String],
    files: &BTreeMap<String, String>,
    modules: &mut BTreeMap<String, ParsedModule>,
    child_vis: &mut BTreeMap<(String, String), bool>,
) -> Result<(), ModuleDiagnostic> {
    let Some(source) = files.get(rel_file) else {
        return Err(ModuleDiagnostic::new(
            rel_file,
            "E-MOD-001",
            1,
            format!("module file `{rel_file}` not found"),
        ));
    };
    let id = mod_id(pkg, path_segs);
    let parsed = parse_module_file(pkg, path_segs, rel_file, source)?;

    let mut seen_mods = HashSet::new();
    let mods_clone = parsed.mods.clone();
    modules.insert(id.clone(), parsed);

    let parent_dir = match rel_file.rsplit_once('/') {
        Some((d, _)) => format!("{d}/"),
        None => String::new(),
    };
    let is_mod_rs_or_root = path_segs.is_empty() || rel_file.ends_with("/mod.blz");
    let child_base = if is_mod_rs_or_root {
        parent_dir
    } else {
        let stem = rel_file.strip_suffix(".blz").unwrap_or(rel_file);
        format!("{stem}/")
    };

    for md in mods_clone {
        if !seen_mods.insert(md.name.clone()) {
            return Err(ModuleDiagnostic::new(
                rel_file,
                "E-MOD-001",
                md.line,
                format!("duplicate module declaration `mod {}`", md.name),
            ));
        }
        let direct = format!("{child_base}{}.blz", md.name);
        let nested = format!("{child_base}{}/mod.blz", md.name);
        let has_direct = files.contains_key(&direct);
        let has_nested = files.contains_key(&nested);
        if has_direct && has_nested {
            return Err(ModuleDiagnostic::new(
                rel_file,
                "E-MOD-001",
                md.line,
                format!(
                    "ambiguous module `{}`: both `{direct}` and `{nested}` exist",
                    md.name
                ),
            ));
        }
        let child_file = if has_direct {
            direct
        } else if has_nested {
            nested
        } else {
            return Err(ModuleDiagnostic::new(
                rel_file,
                "E-MOD-001",
                md.line,
                format!(
                    "module file for `mod {}` not found (expected `{direct}` or `{nested}`)",
                    md.name
                ),
            ));
        };
        let mut child_segs = path_segs.to_vec();
        child_segs.push(md.name.clone());
        let child_id = mod_id(pkg, &child_segs);
        child_vis.insert((id.clone(), child_id), md.public);
        discover_module_tree(pkg, &child_file, &child_segs, files, modules, child_vis)?;
    }

    Ok(())
}

fn resolve_use_target_module(
    from: &ParsedModule,
    u: &UseDecl,
    modules: &BTreeMap<String, ParsedModule>,
    child_vis: &BTreeMap<(String, String), bool>,
    pkg_deps: &PackageDepsMap,
) -> Result<(String, String), ModuleDiagnostic> {
    if u.path.len() < 2 {
        return Err(ModuleDiagnostic::new(
            &from.file,
            "E-MOD-002",
            u.line,
            format!(
                "`use` path `{}` must name a module and an item",
                u.path.join("::")
            ),
        ));
    }
    let item_name = u.path.last().unwrap().clone();
    let mod_segs = &u.path[..u.path.len() - 1];

    let (target_pkg, target_segs) = match mod_segs[0].as_str() {
        "crate" => (from.pkg.clone(), mod_segs[1..].to_vec()),
        "super" => {
            let mut cur = from.path_segs.clone();
            let mut idx = 0;
            while idx < mod_segs.len() && mod_segs[idx] == "super" {
                if cur.is_empty() {
                    return Err(ModuleDiagnostic::new(
                        &from.file,
                        "E-MOD-002",
                        u.line,
                        "`super::` cannot escape crate root",
                    ));
                }
                cur.pop();
                idx += 1;
            }
            cur.extend_from_slice(&mod_segs[idx..]);
            (from.pkg.clone(), cur)
        }
        first => {
            let mut rel = from.path_segs.clone();
            rel.extend_from_slice(mod_segs);
            let rel_id = mod_id(&from.pkg, &rel);
            if modules.contains_key(&rel_id) {
                (from.pkg.clone(), rel)
            } else if modules.contains_key(&mod_id(&from.pkg, mod_segs)) {
                (from.pkg.clone(), mod_segs.to_vec())
            } else if let Some(dep_pkg) = pkg_deps.get(&from.pkg).and_then(|d| d.get(first)) {
                (dep_pkg.clone(), mod_segs[1..].to_vec())
            } else {
                if !pkg_deps.is_empty() {
                    return Err(ModuleDiagnostic::new(
                        &from.file,
                        "E-DEP-001",
                        u.line,
                        format!("unknown module or undeclared dependency `{first}`"),
                    ));
                }
                return Err(ModuleDiagnostic::new(
                    &from.file,
                    "E-MOD-001",
                    u.line,
                    format!("unresolved module `{}`", mod_segs.join("::")),
                ));
            }
        }
    };

    let target_id = mod_id(&target_pkg, &target_segs);
    if !modules.contains_key(&target_id) {
        return Err(ModuleDiagnostic::new(
            &from.file,
            "E-MOD-001",
            u.line,
            format!("module `{target_id}` not found"),
        ));
    }

    let common = if from.pkg == target_pkg {
        from.path_segs
            .iter()
            .zip(target_segs.iter())
            .take_while(|(a, b)| a == b)
            .count()
    } else {
        0
    };
    for depth in common..target_segs.len() {
        let parent_id = mod_id(&target_pkg, &target_segs[..depth]);
        let child_id = mod_id(&target_pkg, &target_segs[..=depth]);
        let visible_to_descendant = from.pkg == target_pkg
            && from.path_segs.len() >= depth
            && from.path_segs[..depth] == target_segs[..depth];
        if !visible_to_descendant
            && !child_vis
                .get(&(parent_id.clone(), child_id.clone()))
                .copied()
                .unwrap_or(false)
        {
            return Err(ModuleDiagnostic::new(
                &from.file,
                "E-VIS-001",
                u.line,
                format!("module `{}` is private", target_segs[depth]),
            ));
        }
    }

    Ok((target_id, item_name))
}

fn topological_sort(
    edges: &BTreeMap<String, BTreeSet<String>>,
    modules: &BTreeMap<String, ParsedModule>,
) -> Result<Vec<String>, ModuleDiagnostic> {
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();

    fn dfs(
        node: &str,
        edges: &BTreeMap<String, BTreeSet<String>>,
        modules: &BTreeMap<String, ParsedModule>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), ModuleDiagnostic> {
        state.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(deps) = edges.get(node) {
            for dep in deps {
                match state.get(dep).copied().unwrap_or(0) {
                    1 => {
                        let pos = stack.iter().position(|n| n == dep).unwrap_or(0);
                        let mut cycle: Vec<String> = stack[pos..].to_vec();
                        cycle.push(dep.clone());
                        let file = modules.get(node).map(|m| m.file.as_str()).unwrap_or(node);
                        return Err(ModuleDiagnostic::new(
                            file,
                            "E-CYCLE-001",
                            1,
                            format!("circular module dependency: {}", cycle.join(" -> ")),
                        ));
                    }
                    0 => dfs(dep, edges, modules, state, stack, order)?,
                    _ => {}
                }
            }
        }
        stack.pop();
        state.insert(node.to_string(), 2);
        order.push(node.to_string());
        Ok(())
    }

    for id in edges.keys() {
        if state.get(id).copied().unwrap_or(0) == 0 {
            dfs(id, edges, modules, &mut state, &mut stack, &mut order)?;
        }
    }
    Ok(order)
}

// ---------------------------------------------------------------- Scanner & Hygienic Rewriter

#[derive(Debug, Clone)]
struct SimpleTok {
    text: String,
    line: usize,
}

fn simple_tokens(src: &str) -> Vec<SimpleTok> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut line = 1;
    let mut out = Vec::new();
    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            let mut cdepth = 1usize;
            while i < len && cdepth > 0 {
                if bytes[i] == b'\n' {
                    line += 1;
                    i += 1;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    cdepth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    cdepth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                    }
                    i += 1;
                }
            }
            if i < len {
                i += 1;
            }
            out.push(SimpleTok {
                text: src[start..i].to_string(),
                line,
            });
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(SimpleTok {
                text: src[start..i].to_string(),
                line,
            });
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            out.push(SimpleTok {
                text: src[start..i].to_string(),
                line,
            });
            continue;
        }
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            out.push(SimpleTok {
                text: "::".into(),
                line,
            });
            i += 2;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(SimpleTok {
            text: ch.to_string(),
            line,
        });
        i += ch.len_utf8();
    }
    out
}

fn parse_module_file(
    pkg: &str,
    path_segs: &[String],
    file: &str,
    source: &str,
) -> Result<ParsedModule, ModuleDiagnostic> {
    let mut mods = Vec::new();
    let mut uses = Vec::new();
    let mut body_lines = Vec::new();

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.split("//").next().unwrap_or("").trim();
        if trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ") {
            let public = trimmed.starts_with("pub ");
            let rest = trimmed
                .strip_prefix("pub mod ")
                .or_else(|| trimmed.strip_prefix("mod "))
                .unwrap()
                .trim();
            let Some(name) = rest.strip_suffix(';') else {
                return Err(ModuleDiagnostic::new(
                    file,
                    "E-MOD-001",
                    line_no,
                    "expected `;` after `mod` declaration",
                ));
            };
            mods.push(ModDecl {
                public,
                name: name.trim().to_string(),
                line: line_no,
            });
            body_lines.push(String::new());
            continue;
        }
        if trimmed.starts_with("use ") || trimmed.starts_with("pub use ") {
            let public = trimmed.starts_with("pub ");
            let rest = trimmed
                .strip_prefix("pub use ")
                .or_else(|| trimmed.strip_prefix("use "))
                .unwrap()
                .trim();
            if !public && rest.starts_with("std::") {
                let Some(spec) = rest.strip_suffix(';') else {
                    return Err(ModuleDiagnostic::new(
                        file,
                        "E-MOD-002",
                        line_no,
                        "expected `;` after `use` declaration",
                    ));
                };
                let after = spec.strip_prefix("std::").unwrap().trim();
                let mods_list: Vec<&str> = if let Some(inner) =
                    after.strip_prefix('{').and_then(|x| x.strip_suffix('}'))
                {
                    inner
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .collect()
                } else {
                    vec![after]
                };
                for m in mods_list {
                    if !crate::stdlib::is_std_module(m) {
                        return Err(ModuleDiagnostic::new(
                            file,
                            "E-STD-001",
                            line_no,
                            format!("unknown standard library module `std::{m}`"),
                        ));
                    }
                }
                body_lines.push(String::new());
                continue;
            }
            let Some(spec) = rest.strip_suffix(';') else {
                return Err(ModuleDiagnostic::new(
                    file,
                    "E-MOD-002",
                    line_no,
                    "expected `;` after `use` declaration",
                ));
            };
            parse_use_spec(public, spec.trim(), file, line_no, &mut uses)?;
            body_lines.push(String::new());
            continue;
        }
        body_lines.push(raw_line.to_string());
    }

    let body_source = body_lines.join("\n");
    let items = scan_top_level_items(file, &body_source)?;

    Ok(ParsedModule {
        pkg: pkg.to_string(),
        path_segs: path_segs.to_vec(),
        file: file.to_string(),
        mods,
        uses,
        items,
        body_source,
    })
}

fn parse_use_spec(
    public: bool,
    spec: &str,
    file: &str,
    line: usize,
    out: &mut Vec<UseDecl>,
) -> Result<(), ModuleDiagnostic> {
    if let Some((prefix, group)) = spec.split_once("::{") {
        let Some(inner) = group.strip_suffix('}') else {
            return Err(ModuleDiagnostic::new(
                file,
                "E-MOD-002",
                line,
                "unclosed `{` in grouped `use`",
            ));
        };
        let base: Vec<String> = prefix.split("::").map(|s| s.trim().to_string()).collect();
        for part in inner.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            let (name, alias) = if let Some((n, a)) = p.split_once(" as ") {
                (n.trim().to_string(), Some(a.trim().to_string()))
            } else {
                (p.to_string(), None)
            };
            let mut path = base.clone();
            path.push(name);
            out.push(UseDecl {
                public,
                path,
                alias,
                line,
            });
        }
    } else {
        let (path_str, alias) = if let Some((p, a)) = spec.split_once(" as ") {
            (p.trim(), Some(a.trim().to_string()))
        } else {
            (spec, None)
        };
        let path: Vec<String> = path_str
            .split("::")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if path.len() < 2 {
            return Err(ModuleDiagnostic::new(
                file,
                "E-MOD-002",
                line,
                format!("invalid `use` path `{spec}`"),
            ));
        }
        out.push(UseDecl {
            public,
            path,
            alias,
            line,
        });
    }
    Ok(())
}

fn scan_top_level_items(
    file: &str,
    body_source: &str,
) -> Result<BTreeMap<String, ExportedItem>, ModuleDiagnostic> {
    let toks = simple_tokens(body_source);
    let mut items = BTreeMap::new();
    let mut i = 0;
    let mut depth = 0usize;

    while i < toks.len() {
        if depth == 0 {
            let public = toks[i].text == "pub";
            let k_idx = if public { i + 1 } else { i };
            if let Some(kw) = toks.get(k_idx) {
                match kw.text.as_str() {
                    "fn" => {
                        if let Some(name_tok) = toks.get(k_idx + 1) {
                            if items.contains_key(&name_tok.text) {
                                return Err(ModuleDiagnostic::new(
                                    file,
                                    "E-MOD-003",
                                    name_tok.line,
                                    format!("duplicate item `{}`", name_tok.text),
                                ));
                            }
                            items.insert(
                                name_tok.text.clone(),
                                ExportedItem {
                                    public,
                                    kind: ItemKind::Fn,
                                    fields: BTreeMap::new(),
                                },
                            );
                            i = k_idx + 2;
                            continue;
                        }
                    }
                    "enum" => {
                        if let Some(name_tok) = toks.get(k_idx + 1) {
                            if items.contains_key(&name_tok.text) {
                                return Err(ModuleDiagnostic::new(
                                    file,
                                    "E-MOD-003",
                                    name_tok.line,
                                    format!("duplicate item `{}`", name_tok.text),
                                ));
                            }
                            items.insert(
                                name_tok.text.clone(),
                                ExportedItem {
                                    public,
                                    kind: ItemKind::Enum,
                                    fields: BTreeMap::new(),
                                },
                            );
                            i = k_idx + 2;
                            continue;
                        }
                    }
                    "trait" => {
                        if let Some(name_tok) = toks.get(k_idx + 1) {
                            if items.contains_key(&name_tok.text) {
                                return Err(ModuleDiagnostic::new(
                                    file,
                                    "E-MOD-003",
                                    name_tok.line,
                                    format!("duplicate item `{}`", name_tok.text),
                                ));
                            }
                            items.insert(
                                name_tok.text.clone(),
                                ExportedItem {
                                    public,
                                    kind: ItemKind::Trait,
                                    fields: BTreeMap::new(),
                                },
                            );
                            i = k_idx + 2;
                            continue;
                        }
                    }
                    "struct" => {
                        if let Some(name_tok) = toks.get(k_idx + 1) {
                            let mut fields = BTreeMap::new();
                            let mut j = k_idx + 2;
                            while j < toks.len() && toks[j].text != "{" {
                                j += 1;
                            }
                            if j < toks.len() && toks[j].text == "{" {
                                let mut k = j + 1;
                                let mut sd = 1usize;
                                while k < toks.len() && sd > 0 {
                                    if toks[k].text == "{" {
                                        sd += 1;
                                    } else if toks[k].text == "}" {
                                        sd -= 1;
                                    } else if sd == 1 {
                                        let fpub = toks[k].text == "pub";
                                        let fidx = if fpub { k + 1 } else { k };
                                        if toks.get(fidx + 1).is_some_and(|t| t.text == ":") {
                                            fields.insert(toks[fidx].text.clone(), fpub);
                                            k = fidx + 2;
                                            continue;
                                        }
                                    }
                                    k += 1;
                                }
                            }
                            if items.contains_key(&name_tok.text) {
                                return Err(ModuleDiagnostic::new(
                                    file,
                                    "E-MOD-003",
                                    name_tok.line,
                                    format!("duplicate item `{}`", name_tok.text),
                                ));
                            }
                            items.insert(
                                name_tok.text.clone(),
                                ExportedItem {
                                    public,
                                    kind: ItemKind::Struct,
                                    fields,
                                },
                            );
                            i = k_idx + 2;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
        }
        if toks[i].text == "{" {
            depth += 1;
        } else if toks[i].text == "}" {
            depth = depth.saturating_sub(1);
        }
        i += 1;
    }

    Ok(items)
}

/// Hygienically alpha-rename module-level & imported identifiers in `source`:
/// - skips comments (line & nested block) and string literals
/// - skips member names after single `.` (while preserving `..` ranges!)
/// - skips field/param/binding names before single `:` (not `::`)
/// - skips method names after `fn` inside trait/impl bodies (`depth >= 1`)
fn rewrite_module_source(
    source: &str,
    rename_map: &HashMap<String, String>,
    is_root: bool,
) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = String::with_capacity(source.len() + 64);
    let mut prev_was_dot = false;
    let mut prev_was_colon_colon = false;
    let mut prev_was_fn_in_body = false;
    let mut depth = 0usize;
    let mut in_enum_header = false;
    let mut in_enum_body = false;
    let mut enum_expect_variant = false;
    let mut enum_paren_depth = 0usize;
    let mut enum_angle_depth = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&source[start..i]);
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            let mut cdepth = 1usize;
            while i < len && cdepth > 0 {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    cdepth += 1;
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    cdepth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            out.push_str(&source[start..i]);
            continue;
        }
        if b == b'"' {
            let start = i;
            i += 1;
            while i < len && bytes[i] != b'"' {
                if bytes[i] == b'\\' && i + 1 < len {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            if i < len {
                i += 1;
            }
            out.push_str(&source[start..i]);
            prev_was_dot = false;
            prev_was_colon_colon = false;
            prev_was_fn_in_body = false;
            continue;
        }
        if b == b'.' && bytes.get(i + 1) == Some(&b'.') {
            out.push_str("..");
            i += 2;
            prev_was_dot = false;
            prev_was_colon_colon = false;
            prev_was_fn_in_body = false;
            continue;
        }
        if b == b':' && bytes.get(i + 1) == Some(&b':') {
            out.push_str("::");
            i += 2;
            prev_was_dot = false;
            prev_was_colon_colon = true;
            prev_was_fn_in_body = false;
            continue;
        }
        if (b == b'-' || b == b'=') && bytes.get(i + 1) == Some(&b'>') {
            out.push(b as char);
            out.push('>');
            i += 2;
            prev_was_dot = false;
            prev_was_colon_colon = false;
            prev_was_fn_in_body = false;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let ident = &source[start..i];
            if depth == 0 && ident == "enum" {
                in_enum_header = true;
            }
            if depth == 0 && ident == "pub" {
                let rest = source[i..].trim_start();
                if rest.starts_with("trait ") || (!is_root && rest.starts_with("fn ")) {
                    while i < len && bytes[i] == b' ' {
                        i += 1;
                    }
                    prev_was_dot = false;
                    prev_was_colon_colon = false;
                    prev_was_fn_in_body = false;
                    continue;
                }
            }
            let rest_after = source[i..].trim_start();
            let followed_by_single_colon =
                rest_after.starts_with(':') && !rest_after.starts_with("::");
            let is_method_decl = prev_was_fn_in_body;
            let is_variant_decl = in_enum_body
                && depth == 1
                && enum_paren_depth == 0
                && enum_angle_depth == 0
                && enum_expect_variant;
            if is_variant_decl {
                enum_expect_variant = false;
            }
            prev_was_fn_in_body = depth >= 1 && ident == "fn";

            if !prev_was_dot
                && !prev_was_colon_colon
                && !followed_by_single_colon
                && !is_method_decl
                && !is_variant_decl
                && let Some(rep) = rename_map.get(ident)
            {
                out.push_str(rep);
            } else {
                out.push_str(ident);
            }
            prev_was_dot = false;
            prev_was_colon_colon = false;
            continue;
        }
        if b == b'{' {
            depth += 1;
            if in_enum_header && depth == 1 {
                in_enum_header = false;
                in_enum_body = true;
                enum_expect_variant = true;
                enum_paren_depth = 0;
                enum_angle_depth = 0;
            }
        } else if b == b'}' {
            depth = depth.saturating_sub(1);
            if in_enum_body && depth == 0 {
                in_enum_body = false;
                enum_expect_variant = false;
                enum_paren_depth = 0;
                enum_angle_depth = 0;
            }
        } else if in_enum_body && depth == 1 {
            if b == b'(' {
                enum_paren_depth += 1;
            } else if b == b')' {
                enum_paren_depth = enum_paren_depth.saturating_sub(1);
            } else if b == b'<' {
                enum_angle_depth += 1;
            } else if b == b'>' {
                enum_angle_depth = enum_angle_depth.saturating_sub(1);
            } else if b == b',' && enum_paren_depth == 0 && enum_angle_depth == 0 {
                enum_expect_variant = true;
            }
        }
        if b == b'.' {
            prev_was_dot = true;
            prev_was_colon_colon = false;
        } else if !b.is_ascii_whitespace() {
            prev_was_dot = false;
            prev_was_colon_colon = false;
            prev_was_fn_in_body = false;
        }
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
