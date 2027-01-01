//! Wave E3 (`T1.4`): In-memory tracked query engine with absence tracking and early cutoff.
//!
//! Architecture (Blood tracked-query discipline + AnTT early-cutoff boundary):
//! - **Input queries (with absence tracking):**
//!   - [`QueryDb::file_text`] (`Option<Arc<str>>`)
//!   - [`QueryDb::file_exists`] (`bool` — records negative lookups so newly created modules
//!     invalidate cached resolution without manual cache clearing)
//!   - [`QueryDb::manifest`] (`Result<Arc<Manifest>, ModuleDiagnostic>`)
//! - **Derived queries (memoized with SHA-256 structural fingerprints):**
//!   - [`QueryDb::parse_module`] -> `(Arc<ParsedModuleAst>, Hash256)`
//!   - [`QueryDb::module_interface`] -> `(Arc<ExportedInterface>, Hash256)` (**early-cutoff boundary**)
//!   - [`QueryDb::module_impls`] -> `(Arc<ModuleImplsInterface>, Hash256)` (trait-`impl` early-cutoff)
//!   - [`QueryDb::check_module`] -> `Arc<CheckedModule>`
//!   - [`QueryDb::mono_plan`] -> `Arc<CachedMonoPlan>`
//!   - [`QueryDb::emit_rust`] -> `(Arc<str>, Hash256)`

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::cache::{CacheDomain, CacheKeyBuilder, Hash256, sha256_bytes};
use crate::generics::CapLineSpan;
use crate::modules::{
    ExportedItem, ItemKind, LockedPackage, Manifest, ModDecl, ModuleDiagnostic, ResolvedSymbol,
    UseDecl, collect_blz_files, compute_package_checksum, emitted_defines_item,
    is_reserved_module_prefix, mod_id, parse_lockfile_str, parse_manifest_str, parse_module_file,
    remap_linked_diag, rewrite_module_source, simple_tokens, stable_module_prefix_len,
};
use crate::stdlib::{Capability, format_caps};

type Revision = u64;

const MANIFESTLESS_PKG: &str = "crate";

/// Observability counters for query executions, cache hits, and early cutoffs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueryStats {
    pub parse_module_runs: u64,
    pub module_interface_runs: u64,
    pub module_impls_runs: u64,
    pub check_module_runs: u64,
    pub mono_plan_runs: u64,
    pub emit_rust_runs: u64,
    pub cache_hits: u64,
    pub early_cutoffs: u64,
    pub input_revisions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum InputKey {
    FileText(PathBuf),
    FileExists(PathBuf),
    Manifest(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum QueryKey {
    ParseModule(PathBuf),
    ModuleInterface(PathBuf),
    ModuleImpls(PathBuf),
    CheckModule(PathBuf, Option<PathBuf>),
    MonoPlan(PathBuf),
    EmitRust(PathBuf),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Dep {
    Input(InputKey),
    Query(QueryKey),
}

#[derive(Debug, Clone)]
struct InputRecord<T> {
    value: T,
    changed_at: Revision,
}

#[derive(Debug, Clone)]
struct MemoEntry<V> {
    value: V,
    fingerprint: Hash256,
    verified_at: Revision,
    changed_at: Revision,
    deps: Vec<Dep>,
}

/// Parsed single-module syntax & header summary produced by [`QueryDb::parse_module`].
#[derive(Debug, Clone)]
pub struct ParsedModuleAst {
    pub path: PathBuf,
    pub source: Arc<str>,
    pub(crate) mods: Vec<ModDecl>,
    pub(crate) uses: Vec<UseDecl>,
    pub(crate) items: BTreeMap<String, ExportedItem>,
    pub body_source: String,
    pub fingerprint: Hash256,
}

/// Early-cutoff public interface extracted from a module by [`QueryDb::module_interface`].
///
/// Omits comments, formatting/line numbers, unreferenced private items, non-generic function/impl
/// bodies, and `test`/`bench` blocks. Retains referenced private types/traits (so public
/// signatures and `impl`s remain self-contained) and exported generic bodies (for monomorphization).
#[derive(Debug, Clone)]
pub struct ExportedInterface {
    pub path: PathBuf,
    pub(crate) mods: Vec<ModDecl>,
    pub(crate) interface_uses: Vec<UseDecl>,
    pub(crate) items: BTreeMap<String, ExportedItem>,
    pub stub_source: String,
    pub fingerprint: Hash256,
}

/// Early-cutoff trait-`impl` slice extracted from a module by [`QueryDb::module_impls`].
///
/// Modules without `impl` blocks yield a constant empty digest so edits (even `pub fn` signature
/// edits) in unrelated sibling modules do not trigger re-checking across the package.
#[derive(Debug, Clone)]
pub struct ModuleImplsInterface {
    pub path: PathBuf,
    pub has_impls: bool,
    pub(crate) mods: Vec<ModDecl>,
    pub(crate) impl_uses: Vec<UseDecl>,
    pub(crate) items: BTreeMap<String, ExportedItem>,
    pub stub_source: String,
    pub fingerprint: Hash256,
}

/// Result of per-module type, visibility, and capability checking ([`QueryDb::check_module`]).
#[derive(Debug, Clone)]
pub struct CheckedModule {
    pub path: PathBuf,
    pub diagnostics: Vec<ModuleDiagnostic>,
    pub imported_paths: Vec<PathBuf>,
    pub fingerprint: Hash256,
}

impl CheckedModule {
    pub fn is_ok(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Cached monomorphized program & metadata produced by [`QueryDb::mono_plan`].
#[derive(Debug)]
pub struct CachedMonoPlan {
    pub entry: PathBuf,
    pub(crate) program: Arc<crate::Program>,
    pub root_reexport_lines: String,
    pub has_main: bool,
    pub fn_count: usize,
    pub struct_count: usize,
    pub enum_count: usize,
    pub fingerprint: Hash256,
}

#[derive(Debug, Clone)]
struct ActiveFrame {
    key: QueryKey,
    deps: Vec<Dep>,
    seen: HashSet<Dep>,
}

impl ActiveFrame {
    fn new(key: QueryKey) -> Self {
        Self {
            key,
            deps: Vec::new(),
            seen: HashSet::new(),
        }
    }

    fn record(&mut self, dep: Dep) {
        if self.seen.insert(dep.clone()) {
            self.deps.push(dep);
        }
    }
}

/// In-memory revision-tracked query database shared across `blazar lsp` and CLI/test loops.
#[derive(Debug, Default)]
pub struct QueryDb {
    rev: Revision,
    /// In-memory overrides: `Some(text)` = live open-buffer content; `None` = virtual deletion.
    overlays: HashMap<PathBuf, Option<Arc<str>>>,
    file_text_inputs: HashMap<PathBuf, InputRecord<Option<Arc<str>>>>,
    file_exists_inputs: HashMap<PathBuf, InputRecord<bool>>,
    manifest_inputs: HashMap<PathBuf, InputRecord<Result<Arc<Manifest>, ModuleDiagnostic>>>,
    parse_memos: HashMap<PathBuf, MemoEntry<Result<Arc<ParsedModuleAst>, Vec<ModuleDiagnostic>>>>,
    interface_memos:
        HashMap<PathBuf, MemoEntry<Result<Arc<ExportedInterface>, Vec<ModuleDiagnostic>>>>,
    impls_memos:
        HashMap<PathBuf, MemoEntry<Result<Arc<ModuleImplsInterface>, Vec<ModuleDiagnostic>>>>,
    check_memos: HashMap<(PathBuf, Option<PathBuf>), MemoEntry<Arc<CheckedModule>>>,
    mono_memos: HashMap<PathBuf, MemoEntry<Result<Arc<CachedMonoPlan>, Vec<ModuleDiagnostic>>>>,
    emit_memos: HashMap<PathBuf, MemoEntry<Result<(Arc<str>, Hash256), Vec<ModuleDiagnostic>>>>,
    active_stack: Vec<ActiveFrame>,
    stats: QueryStats,
}

impl QueryDb {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear any in-flight query frames (e.g. after catching a panic in an LSP request).
    pub(crate) fn clear_active_stack(&mut self) {
        self.active_stack.clear();
    }

    /// Current monotonic input revision.
    pub fn revision(&self) -> Revision {
        self.rev
    }

    /// Snapshot of query execution, cache-hit, and early-cutoff counters.
    pub fn stats(&self) -> QueryStats {
        self.stats
    }

    /// Reset observability counters without clearing cached query memos.
    pub fn reset_stats(&mut self) {
        self.stats = QueryStats::default();
    }

    /// Insert or update an in-memory file overlay (e.g. LSP `didOpen` / `didChange`).
    /// No-op edits with identical text do not advance the revision.
    pub fn set_overlay(&mut self, path: &Path, text: impl Into<Arc<str>>) {
        let norm = normalize_path(path);
        let text_arc: Arc<str> = text.into();
        self.overlays.insert(norm.clone(), Some(text_arc.clone()));
        self.apply_effective_file_state(&norm, Some(text_arc));
    }

    /// Alias for [`QueryDb::set_overlay`] when populating in-memory inputs in tests/tools.
    pub fn set_file(&mut self, path: &Path, text: impl Into<Arc<str>>) {
        self.set_overlay(path, text);
    }

    /// Remove an in-memory overlay (e.g. LSP `didClose`) and fall back to disk state.
    pub fn clear_overlay(&mut self, path: &Path) {
        let norm = normalize_path(path);
        if self.overlays.remove(&norm).is_some() {
            let disk = read_disk_file(&norm);
            self.apply_effective_file_state(&norm, disk);
        }
    }

    /// Mark a path virtually absent in memory (useful for testing absence invalidation).
    pub fn remove_file(&mut self, path: &Path) {
        let norm = normalize_path(path);
        self.overlays.insert(norm.clone(), None);
        self.apply_effective_file_state(&norm, None);
    }

    /// Re-poll every tracked non-overlaid path against disk (including previously absent paths!).
    /// Returns `true` if at least one tracked input changed and bumped the revision.
    pub fn refresh_from_disk(&mut self) -> bool {
        let mut tracked: BTreeSet<PathBuf> = BTreeSet::new();
        for p in self.file_exists_inputs.keys() {
            if !self.overlays.contains_key(p) {
                tracked.insert(p.clone());
            }
        }
        for p in self.file_text_inputs.keys() {
            if !self.overlays.contains_key(p) {
                tracked.insert(p.clone());
            }
        }
        for p in self.manifest_inputs.keys() {
            if !self.overlays.contains_key(p) {
                tracked.insert(p.clone());
            }
        }

        let mut changed_paths: Vec<(PathBuf, Option<Arc<str>>)> = Vec::new();
        for path in tracked {
            let disk_text = read_disk_file(&path);
            let disk_exists = disk_text.is_some();
            let exists_diff = self
                .file_exists_inputs
                .get(&path)
                .is_some_and(|rec| rec.value != disk_exists);
            let text_diff = self
                .file_text_inputs
                .get(&path)
                .is_some_and(|rec| rec.value != disk_text);
            let manifest_diff = if self.manifest_inputs.contains_key(&path) {
                let parsed = parse_manifest_from_opt(&path, disk_text.as_deref());
                self.manifest_inputs
                    .get(&path)
                    .is_some_and(|rec| rec.value != parsed)
            } else {
                false
            };
            if exists_diff || text_diff || manifest_diff {
                changed_paths.push((path, disk_text));
            }
        }

        if changed_paths.is_empty() {
            return false;
        }
        self.rev += 1;
        self.stats.input_revisions += 1;
        let rev = self.rev;
        for (path, disk_text) in changed_paths {
            let disk_exists = disk_text.is_some();
            if let Some(rec) = self.file_exists_inputs.get_mut(&path)
                && rec.value != disk_exists
            {
                rec.value = disk_exists;
                rec.changed_at = rev;
            }
            if let Some(rec) = self.file_text_inputs.get_mut(&path)
                && rec.value != disk_text
            {
                rec.value = disk_text.clone();
                rec.changed_at = rev;
            }
            if let Some(rec) = self.manifest_inputs.get_mut(&path) {
                let parsed = parse_manifest_from_opt(&path, disk_text.as_deref());
                if rec.value != parsed {
                    rec.value = parsed;
                    rec.changed_at = rev;
                }
            }
        }
        true
    }

    fn has_dirty_overlay_under(&self, dir: &Path) -> bool {
        let norm_dir = normalize_path(dir);
        self.overlays.iter().any(|(p, ov)| {
            p.starts_with(&norm_dir)
                && match ov {
                    Some(text) => read_disk_file(p).as_deref() != Some(text.as_ref()),
                    None => is_regular_non_symlink_file(p),
                }
        })
    }

    fn apply_effective_file_state(&mut self, norm: &Path, new_text: Option<Arc<str>>) {
        let new_exists = new_text.is_some();
        let exists_changed = self
            .file_exists_inputs
            .get(norm)
            .is_some_and(|rec| rec.value != new_exists);
        let text_changed = self
            .file_text_inputs
            .get(norm)
            .is_some_and(|rec| rec.value != new_text);
        let new_manifest = if self.manifest_inputs.contains_key(norm) {
            Some(parse_manifest_from_opt(norm, new_text.as_deref()))
        } else {
            None
        };
        let manifest_changed = new_manifest
            .as_ref()
            .is_some_and(|m| self.manifest_inputs.get(norm).is_some_and(|r| &r.value != m));

        let any_existing_changed = exists_changed || text_changed || manifest_changed;
        let newly_tracked = !self.file_exists_inputs.contains_key(norm)
            || !self.file_text_inputs.contains_key(norm);
        if any_existing_changed {
            self.rev += 1;
            self.stats.input_revisions += 1;
        }
        let stamp = self.rev;

        if let Some(rec) = self.file_exists_inputs.get_mut(norm) {
            if rec.value != new_exists {
                rec.value = new_exists;
                rec.changed_at = stamp;
            }
        } else if newly_tracked {
            self.file_exists_inputs.insert(
                norm.to_path_buf(),
                InputRecord {
                    value: new_exists,
                    changed_at: stamp,
                },
            );
        }

        if let Some(rec) = self.file_text_inputs.get_mut(norm) {
            if rec.value != new_text {
                rec.value = new_text;
                rec.changed_at = stamp;
            }
        } else if newly_tracked {
            self.file_text_inputs.insert(
                norm.to_path_buf(),
                InputRecord {
                    value: new_text,
                    changed_at: stamp,
                },
            );
        }

        if let Some(parsed) = new_manifest
            && let Some(rec) = self.manifest_inputs.get_mut(norm)
            && rec.value != parsed
        {
            rec.value = parsed;
            rec.changed_at = stamp;
        }
    }

    // ---------------------------------------------------------------- Input Queries

    /// Tracked input query: returns `Some(Arc<str>)` if `path` exists, or `None` (recording absence).
    pub fn file_text(&mut self, path: &Path) -> Option<Arc<str>> {
        let norm = normalize_path(path);
        self.record_dep(Dep::Input(InputKey::FileText(norm.clone())));
        if let Some(rec) = self.file_text_inputs.get(&norm) {
            return rec.value.clone();
        }
        let val = self.read_effective_text(&norm);
        self.file_text_inputs.insert(
            norm,
            InputRecord {
                value: val.clone(),
                changed_at: self.rev,
            },
        );
        val
    }

    /// Tracked input query with absence tracking: returns `true` iff `path` exists as an overlay
    /// or non-symlink regular file on disk. Negative (`false`) results are recorded in the active
    /// query's dependency set so creating the file later automatically invalidates dependents.
    pub fn file_exists(&mut self, path: &Path) -> bool {
        let norm = normalize_path(path);
        self.record_dep(Dep::Input(InputKey::FileExists(norm.clone())));
        if let Some(rec) = self.file_exists_inputs.get(&norm) {
            return rec.value;
        }
        let exists = self.read_effective_exists(&norm);
        self.file_exists_inputs.insert(
            norm,
            InputRecord {
                value: exists,
                changed_at: self.rev,
            },
        );
        exists
    }

    /// Tracked input query: parses a `blazar.toml` manifest from overlay or disk.
    pub fn manifest(&mut self, path: &Path) -> Result<Arc<Manifest>, ModuleDiagnostic> {
        let norm = normalize_path(path);
        self.record_dep(Dep::Input(InputKey::Manifest(norm.clone())));
        if let Some(rec) = self.manifest_inputs.get(&norm) {
            return rec.value.clone();
        }
        if !self.overlays.contains_key(&norm) && is_symlink_entry(&norm) {
            let err = Err(ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-DEP-001",
                1,
                format!("symlinked manifest `{}` is not allowed", norm.display()),
            ));
            self.manifest_inputs.insert(
                norm,
                InputRecord {
                    value: err.clone(),
                    changed_at: self.rev,
                },
            );
            return err;
        }
        let text = self.read_effective_text(&norm);
        let parsed = parse_manifest_from_opt(&norm, text.as_deref());
        self.manifest_inputs.insert(
            norm,
            InputRecord {
                value: parsed.clone(),
                changed_at: self.rev,
            },
        );
        parsed
    }

    fn read_effective_text(&self, norm: &Path) -> Option<Arc<str>> {
        if let Some(ov) = self.overlays.get(norm) {
            return ov.clone();
        }
        read_disk_file(norm)
    }

    fn read_effective_exists(&self, norm: &Path) -> bool {
        if let Some(ov) = self.overlays.get(norm) {
            return ov.is_some();
        }
        is_regular_non_symlink_file(norm)
    }

    // ---------------------------------------------------------------- Dependency & Cutoff Core

    fn record_dep(&mut self, dep: Dep) {
        if let Some(frame) = self.active_stack.last_mut() {
            frame.record(dep);
        }
    }

    fn is_active(&self, key: &QueryKey) -> bool {
        self.active_stack.iter().any(|f| &f.key == key)
    }

    fn input_changed_at(&mut self, key: &InputKey) -> Revision {
        match key {
            InputKey::FileText(p) => {
                if let Some(rec) = self.file_text_inputs.get(p) {
                    rec.changed_at
                } else {
                    let val = self.read_effective_text(p);
                    self.file_text_inputs.insert(
                        p.clone(),
                        InputRecord {
                            value: val,
                            changed_at: self.rev,
                        },
                    );
                    self.rev
                }
            }
            InputKey::FileExists(p) => {
                if let Some(rec) = self.file_exists_inputs.get(p) {
                    rec.changed_at
                } else {
                    let exists = self.read_effective_exists(p);
                    self.file_exists_inputs.insert(
                        p.clone(),
                        InputRecord {
                            value: exists,
                            changed_at: self.rev,
                        },
                    );
                    self.rev
                }
            }
            InputKey::Manifest(p) => {
                if let Some(rec) = self.manifest_inputs.get(p) {
                    rec.changed_at
                } else {
                    let text = self.read_effective_text(p);
                    let parsed = parse_manifest_from_opt(p, text.as_deref());
                    self.manifest_inputs.insert(
                        p.clone(),
                        InputRecord {
                            value: parsed,
                            changed_at: self.rev,
                        },
                    );
                    self.rev
                }
            }
        }
    }

    fn query_changed_at(&self, key: &QueryKey) -> Option<Revision> {
        match key {
            QueryKey::ParseModule(p) => self.parse_memos.get(p).map(|m| m.changed_at),
            QueryKey::ModuleInterface(p) => self.interface_memos.get(p).map(|m| m.changed_at),
            QueryKey::ModuleImpls(p) => self.impls_memos.get(p).map(|m| m.changed_at),
            QueryKey::CheckModule(p, root) => self
                .check_memos
                .get(&(p.clone(), root.clone()))
                .map(|m| m.changed_at),
            QueryKey::MonoPlan(p) => self.mono_memos.get(p).map(|m| m.changed_at),
            QueryKey::EmitRust(p) => self.emit_memos.get(p).map(|m| m.changed_at),
        }
    }

    /// Verify every dependency of a memoized query without recording into the caller's stack.
    /// Returns `true` if any dependency changed after `verified_at`.
    fn deps_changed_since(&mut self, deps: &[Dep], verified_at: Revision) -> bool {
        for dep in deps {
            match dep {
                Dep::Input(ik) => {
                    if self.input_changed_at(ik) > verified_at {
                        return true;
                    }
                }
                Dep::Query(qk) => {
                    let saved = std::mem::take(&mut self.active_stack);
                    match qk {
                        QueryKey::ParseModule(p) => {
                            let _ = self.parse_module(p);
                        }
                        QueryKey::ModuleInterface(p) => {
                            let _ = self.module_interface(p);
                        }
                        QueryKey::ModuleImpls(p) => {
                            let _ = self.module_impls(p);
                        }
                        QueryKey::CheckModule(p, root) => {
                            let _ = self.check_module_in_root(p, root.as_deref());
                        }
                        QueryKey::MonoPlan(p) => {
                            let _ = self.mono_plan(p);
                        }
                        QueryKey::EmitRust(p) => {
                            let _ = self.emit_rust(p);
                        }
                    }
                    self.active_stack = saved;
                    let child_changed = self.query_changed_at(qk).unwrap_or(self.rev);
                    if child_changed > verified_at {
                        return true;
                    }
                }
            }
        }
        false
    }

    // ---------------------------------------------------------------- Derived Query 1: parse_module

    /// Parse a single `.blz` module into its module AST/header summary and structural digest.
    pub fn parse_module(
        &mut self,
        path: &Path,
    ) -> Result<(Arc<ParsedModuleAst>, Hash256), Vec<ModuleDiagnostic>> {
        let norm = normalize_path(path);
        let qk = QueryKey::ParseModule(norm.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular module parse query on `{}`", norm.display()),
            )]);
        }

        if let Some(memo) = self.parse_memos.get(&norm) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone().map(|ast| (ast, memo.fingerprint));
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.parse_memos.get_mut(&norm).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut
                    .value
                    .clone()
                    .map(|ast| (ast, memo_mut.fingerprint));
            }
        }

        self.stats.parse_module_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let computed = self.compute_parse_module(&norm);
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = match &computed {
            Ok(ast) => ast.fingerprint,
            Err(ds) => hash_diagnostics(CacheDomain::QueryModuleV1, ds),
        };
        let prev_changed_at = self
            .parse_memos
            .get(&norm)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.parse_memos.insert(
            norm,
            MemoEntry {
                value: computed.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        computed.map(|ast| (ast, fingerprint))
    }

    fn compute_parse_module(
        &mut self,
        norm: &Path,
    ) -> Result<Arc<ParsedModuleAst>, Vec<ModuleDiagnostic>> {
        let file_label = norm.display().to_string();
        if !self.overlays.contains_key(norm) && is_symlink_entry(norm) {
            return Err(vec![ModuleDiagnostic::new(
                file_label,
                "E-MOD-001",
                1,
                format!("symlinked module file `{}` is not allowed", norm.display()),
            )]);
        }
        if !self.file_exists(norm) {
            return Err(vec![ModuleDiagnostic::new(
                file_label,
                "E-MOD-001",
                1,
                format!("module file `{}` not found", norm.display()),
            )]);
        }
        let Some(src) = self.file_text(norm) else {
            return Err(vec![ModuleDiagnostic::new(
                file_label,
                "E-MOD-001",
                1,
                format!("module file `{}` could not be read", norm.display()),
            )]);
        };
        let parsed = parse_module_file(MANIFESTLESS_PKG, &[], &file_label, &src)
            .map_err(|d| vec![d])?;

        // Reject reserved internal module prefixes (`blzm_<hex>_` / `blzm<digits>_`) immediately.
        for tok in simple_tokens(&parsed.body_source) {
            if is_reserved_module_prefix(&tok.text) {
                return Err(vec![ModuleDiagnostic::new(
                    file_label,
                    "E-MOD-001",
                    tok.line,
                    format!(
                        "identifier `{}` uses reserved internal module prefix",
                        tok.text
                    ),
                )]);
            }
        }

        let mut kb = CacheKeyBuilder::new(CacheDomain::QueryModuleV1);
        kb.field_hash("raw_source", sha256_bytes(src.as_bytes()));
        let fingerprint = kb.finish();

        Ok(Arc::new(ParsedModuleAst {
            path: norm.to_path_buf(),
            source: src,
            mods: parsed.mods,
            uses: parsed.uses,
            items: parsed.items,
            body_source: parsed.body_source,
            fingerprint,
        }))
    }

    // ---------------------------------------------------------------- Derived Query 2: module_interface

    /// Extract the early-cutoff public interface of a module (`pub` types/traits/signatures,
    /// referenced private types/traits, exported generic bodies, `mod` / `pub use`).
    /// Editing a private or non-generic function body preserves the returned `Hash256` so sibling
    /// and dependent modules skip re-checking.
    pub fn module_interface(
        &mut self,
        path: &Path,
    ) -> Result<(Arc<ExportedInterface>, Hash256), Vec<ModuleDiagnostic>> {
        let norm = normalize_path(path);
        let qk = QueryKey::ModuleInterface(norm.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular module interface query on `{}`", norm.display()),
            )]);
        }

        if let Some(memo) = self.interface_memos.get(&norm) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone().map(|iface| (iface, memo.fingerprint));
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.interface_memos.get_mut(&norm).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut
                    .value
                    .clone()
                    .map(|iface| (iface, memo_mut.fingerprint));
            }
        }

        self.stats.module_interface_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let computed = self.compute_module_interface(&norm);
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = match &computed {
            Ok(iface) => iface.fingerprint,
            Err(ds) => hash_diagnostics(CacheDomain::QueryInterfaceV1, ds),
        };
        let prev_changed_at = self
            .interface_memos
            .get(&norm)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.interface_memos.insert(
            norm,
            MemoEntry {
                value: computed.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        computed.map(|iface| (iface, fingerprint))
    }

    fn compute_module_interface(
        &mut self,
        norm: &Path,
    ) -> Result<Arc<ExportedInterface>, Vec<ModuleDiagnostic>> {
        let (ast, _) = self.parse_module(norm)?;
        let stub_source = extract_interface_stub(&ast.body_source);
        let stub_toks = simple_tokens(&stub_source);
        let stub_ident_set: HashSet<&str> = stub_toks.iter().map(|t| t.text.as_str()).collect();

        let interface_uses: Vec<UseDecl> = ast
            .uses
            .iter()
            .filter(|u| {
                if u.public {
                    return true;
                }
                let bind = u
                    .alias
                    .as_deref()
                    .or_else(|| u.path.last().map(String::as_str))
                    .unwrap_or("");
                stub_ident_set.contains(bind)
            })
            .cloned()
            .collect();

        // Hash `mods` (name + visibility), `interface_uses`, ALL item names/kinds/visibility
        // (L2: so adding/removing a private item invalidates cached "not found" vs "private"
        // diagnostics while still omitting private function bodies!), and canonical stub tokens.
        let mut kb = CacheKeyBuilder::new(CacheDomain::QueryInterfaceV1);
        for md in &ast.mods {
            kb.field("mod_name", &md.name)
                .field_bool("mod_pub", md.public);
        }
        for u in &interface_uses {
            kb.field_bool("use_pub", u.public)
                .field("use_path", &u.path.join("::"))
                .field("use_alias", u.alias.as_deref().unwrap_or(""));
        }
        for (name, item) in &ast.items {
            kb.field("item_name", name)
                .field_bool("item_pub", item.public)
                .field_u64("item_kind", item.kind as u64);
            if item.public || stub_ident_set.contains(name.as_str()) {
                for (fname, fpub) in &item.fields {
                    kb.field("field", fname).field_bool("field_pub", *fpub);
                }
            }
        }
        for tok in &stub_toks {
            kb.field("tok", &tok.text);
        }
        let fingerprint = kb.finish();

        Ok(Arc::new(ExportedInterface {
            path: norm.to_path_buf(),
            mods: ast.mods.clone(),
            interface_uses,
            items: ast.items.clone(),
            stub_source,
            fingerprint,
        }))
    }

    // ---------------------------------------------------------------- Derived Query 2b: module_impls

    /// Extract ONLY trait `impl` stubs (and types/traits/uses referenced by them) from a module.
    /// Modules with no `impl` blocks return a constant empty fingerprint so sibling modules get
    /// early cutoff even when non-`impl` `pub fn` signatures change in unrelated modules.
    pub fn module_impls(
        &mut self,
        path: &Path,
    ) -> Result<(Arc<ModuleImplsInterface>, Hash256), Vec<ModuleDiagnostic>> {
        let norm = normalize_path(path);
        let qk = QueryKey::ModuleImpls(norm.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular module impls query on `{}`", norm.display()),
            )]);
        }

        if let Some(memo) = self.impls_memos.get(&norm) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone().map(|m| (m, memo.fingerprint));
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.impls_memos.get_mut(&norm).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut.value.clone().map(|m| (m, memo_mut.fingerprint));
            }
        }

        self.stats.module_impls_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let computed = self.compute_module_impls(&norm);
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = match &computed {
            Ok(m) => m.fingerprint,
            Err(ds) => hash_diagnostics(CacheDomain::QueryImplsV1, ds),
        };
        let prev_changed_at = self
            .impls_memos
            .get(&norm)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.impls_memos.insert(
            norm,
            MemoEntry {
                value: computed.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        computed.map(|m| (m, fingerprint))
    }

    fn compute_module_impls(
        &mut self,
        norm: &Path,
    ) -> Result<Arc<ModuleImplsInterface>, Vec<ModuleDiagnostic>> {
        let (iface, _) = self.module_interface(norm)?;
        let (has_impls, stub_source) = extract_impls_only_stub(&iface.stub_source);
        let mut kb = CacheKeyBuilder::new(CacheDomain::QueryImplsV1);
        for md in &iface.mods {
            kb.field("mod_name", &md.name)
                .field_bool("mod_pub", md.public);
        }
        kb.field_bool("has_impls", has_impls);
        if !has_impls {
            return Ok(Arc::new(ModuleImplsInterface {
                path: norm.to_path_buf(),
                has_impls: false,
                mods: iface.mods.clone(),
                impl_uses: Vec::new(),
                items: BTreeMap::new(),
                stub_source: String::new(),
                fingerprint: kb.finish(),
            }));
        }

        let toks = simple_tokens(&stub_source);
        let ident_set: HashSet<&str> = toks.iter().map(|t| t.text.as_str()).collect();
        let impl_uses: Vec<UseDecl> = iface
            .interface_uses
            .iter()
            .filter(|u| {
                let bind = u
                    .alias
                    .as_deref()
                    .or_else(|| u.path.last().map(String::as_str))
                    .unwrap_or("");
                ident_set.contains(bind)
            })
            .cloned()
            .collect();
        let items: BTreeMap<String, ExportedItem> = iface
            .items
            .iter()
            .filter(|(name, _)| ident_set.contains(name.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();

        for u in &impl_uses {
            kb.field_bool("use_pub", u.public)
                .field("use_path", &u.path.join("::"))
                .field("use_alias", u.alias.as_deref().unwrap_or(""));
        }
        for tok in &toks {
            kb.field("tok", &tok.text);
        }
        let fingerprint = kb.finish();

        Ok(Arc::new(ModuleImplsInterface {
            path: norm.to_path_buf(),
            has_impls: true,
            mods: iface.mods.clone(),
            impl_uses,
            items,
            stub_source,
            fingerprint,
        }))
    }

    // ---------------------------------------------------------------- Derived Query 3: check_module

    /// Type-check, visibility-check, and capability-check a single module `path` against ONLY its
    /// own AST, the [`ExportedInterface`] stubs of its imported dependencies, and trait-`impl`
    /// slices from visible sibling modules.
    pub fn check_module(&mut self, path: &Path) -> Arc<CheckedModule> {
        self.check_module_in_root(path, None)
    }

    /// Check `path` with an explicit crate root override (used by `mono_plan` for manifestless
    /// projects whose root file is not named `main.blz` or `lib.blz`).
    pub fn check_module_in_root(
        &mut self,
        path: &Path,
        explicit_root: Option<&Path>,
    ) -> Arc<CheckedModule> {
        let norm = normalize_path(path);
        let norm_root = explicit_root.map(normalize_path);
        let memo_key = (norm.clone(), norm_root.clone());
        let qk = QueryKey::CheckModule(norm.clone(), norm_root.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Arc::new(CheckedModule {
                path: norm.clone(),
                diagnostics: vec![ModuleDiagnostic::new(
                    norm.display().to_string(),
                    "E-CYCLE-001",
                    1,
                    format!("circular module check query on `{}`", norm.display()),
                )],
                imported_paths: Vec::new(),
                fingerprint: sha256_bytes(b"cycle"),
            });
        }

        if let Some(memo) = self.check_memos.get(&memo_key) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone();
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.check_memos.get_mut(&memo_key).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut.value.clone();
            }
        }

        self.stats.check_module_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let checked = self.compute_check_module(&norm, norm_root.as_deref());
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = checked.fingerprint;
        let prev_changed_at = self
            .check_memos
            .get(&memo_key)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.check_memos.insert(
            memo_key,
            MemoEntry {
                value: checked.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        checked
    }

    fn compute_check_module(
        &mut self,
        norm: &Path,
        explicit_root: Option<&Path>,
    ) -> Arc<CheckedModule> {
        let mut imported_paths = Vec::new();
        let diags = match self.compute_check_module_inner(norm, explicit_root, &mut imported_paths) {
            Ok(()) => Vec::new(),
            Err(ds) => ds,
        };
        let fingerprint = hash_diagnostics(CacheDomain::QueryModuleV1, &diags);
        Arc::new(CheckedModule {
            path: norm.to_path_buf(),
            diagnostics: diags,
            imported_paths,
            fingerprint,
        })
    }

    fn compute_check_module_inner(
        &mut self,
        norm: &Path,
        explicit_root: Option<&Path>,
        imported_paths: &mut Vec<PathBuf>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        // 1. Parse the target module itself.
        let (target_ast, _) = self.parse_module(norm)?;

        // 2. Discover enclosing manifest (tracked via `file_exists` + `manifest`, failing closed
        //    on symlinked manifests).
        let enclosing_manifest = self.find_enclosing_manifest_tracked(norm)?;
        let mut pkg_name = MANIFESTLESS_PKG.to_string();
        let mut pkg_dir = parent_dir(norm).to_path_buf();
        let mut pkg_entry_rel = norm
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("main.blz")
            .to_string();
        let mut pkg_profile: Option<String> = None;
        let mut pkg_features: BTreeSet<String> = BTreeSet::new();
        let mut pkg_caps: Option<BTreeSet<Capability>> = None;
        let mut pkg_manifests: BTreeMap<String, (PathBuf, Arc<Manifest>)> = BTreeMap::new();
        let mut pkg_deps: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();

        if let Some(mpath) = enclosing_manifest {
            let root_m = self.manifest(&mpath).map_err(|d| vec![d])?;
            pkg_name = root_m.name.clone();
            pkg_dir = parent_dir(&mpath).to_path_buf();
            pkg_entry_rel = root_m.entry.clone();
            pkg_profile = root_m.profile.clone();
            pkg_features = root_m.features.clone();
            pkg_caps = root_m.caps.clone();
            // Reject symlinked path components between package dir and target file (M3).
            reject_symlink_components_under(&pkg_dir, norm)?;
            self.load_manifest_deps_tracked(
                &mpath,
                &mut Vec::new(),
                &mut HashSet::new(),
                &mut pkg_manifests,
                &mut pkg_deps,
            )?;
            validate_transitive_caps_tracked(&pkg_name, &pkg_manifests, &pkg_deps)?;
            // Verify `blazar.lock` for dependencies (and root when not dirty-overlaid in LSP) (M2).
            let root_has_dirty_overlay = self.has_dirty_overlay_under(&pkg_dir);
            self.verify_lockfile_tracked(&mpath, &pkg_name, &pkg_manifests, root_has_dirty_overlay)?;
        }

        // Enforce core-profile dialect rules on the active file immediately.
        if pkg_profile.as_deref() == Some("core") {
            let ds =
                crate::compat::check_core_profile_diagnostics(&target_ast.source, &pkg_features);
            if !ds.is_empty() {
                let file_str = norm.display().to_string();
                return Err(ds
                    .into_iter()
                    .map(|d| ModuleDiagnostic::from_compiler(&file_str, d))
                    .collect());
            }
        }

        // 3. Determine whether this file is standalone or part of a multi-module tree.
        let has_local_mods_or_uses = !target_ast.mods.is_empty() || !target_ast.uses.is_empty();
        let root_entry_path = if let Some(exp) = explicit_root {
            exp.to_path_buf()
        } else if pkg_manifests.is_empty() {
            self.find_manifestless_root_tracked(norm)?
        } else {
            let m_entry = normalize_path(&pkg_dir.join(&pkg_entry_rel));
            if norm == m_entry
                || self.path_reachable_from_root(&pkg_dir, &m_entry, norm)?
            {
                m_entry
            } else {
                norm.to_path_buf()
            }
        };
        if pkg_manifests.is_empty() {
            pkg_dir = parent_dir(&root_entry_path).to_path_buf();
        }
        let is_submodule = root_entry_path != norm;

        if !has_local_mods_or_uses && !is_submodule {
            // Standalone file: check directly (supports all dialects including Phase 1/2).
            let file_str = norm.display().to_string();
            let res = if !pkg_manifests.is_empty() {
                crate::check_source_with_caps_all(
                    &target_ast.source,
                    &pkg_name,
                    &file_str,
                    pkg_caps,
                    crate::TokenBinding::Fixture,
                    false,
                )
                .map(|_| ())
            } else {
                crate::check_source_all(&target_ast.source).map(|_| ())
            };
            return res.map_err(|ds| {
                ds.into_iter()
                    .map(|d| ModuleDiagnostic::from_compiler(&file_str, d))
                    .collect()
            });
        }

        // 4. Validate direct `mod` declarations of the target module (recording negative `file_exists`!).
        let target_rel = rel_to_dir(&pkg_dir, norm);
        let target_segs = self.resolve_path_segs_tracked(&pkg_dir, &root_entry_path, norm)?;
        self.validate_child_mods_tracked(
            &pkg_dir,
            &norm.display().to_string(),
            &target_rel,
            &target_segs,
            &target_ast.mods,
        )?;

        // 5. Lazily resolve ONLY the transitive dependency modules referenced by `target_ast.uses`
        //    using `module_interface` (NEVER `parse_module` on sibling/dependency bodies!).
        let target_mod_id = mod_id(&pkg_name, &target_segs);
        let root_mod_id = mod_id(&pkg_name, &[]);

        let mut needed_stubs: BTreeMap<String, LoadedStubMod> = BTreeMap::new();
        let mut child_vis: BTreeMap<(String, String), bool> = BTreeMap::new();
        let mut imported_set: BTreeSet<PathBuf> = BTreeSet::new();

        let mut queue: Vec<(String, PathBuf, String, Vec<String>, Vec<UseDecl>)> = vec![(
            target_mod_id.clone(),
            norm.to_path_buf(),
            pkg_name.clone(),
            target_segs.clone(),
            target_ast.uses.clone(),
        )];
        let mut expanded_uses: HashSet<String> = HashSet::new();
        let mut mod_edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        mod_edges.insert(target_mod_id.clone(), BTreeSet::new());
        let mut resolved_uses_by_mod: BTreeMap<String, Vec<(UseDecl, String, String)>> =
            BTreeMap::new();

        // H2: Discover trait `impl`s in non-imported declared modules of visible packages via
        // `module_impls` (whose digest is empty/constant for impl-free modules, preserving early
        // cutoff when unrelated sibling modules change!).
        let declared_siblings = self.collect_declared_modules_for_impls(
            &pkg_name,
            &pkg_dir,
            &root_entry_path,
            &pkg_manifests,
            &pkg_deps,
            &mut child_vis,
        )?;

        // Helper closure to drain the `use` resolution queue.
        let drain_queue = |db: &mut Self,
                               queue: &mut Vec<(String, PathBuf, String, Vec<String>, Vec<UseDecl>)>,
                               expanded_uses: &mut HashSet<String>,
                               needed_stubs: &mut BTreeMap<String, LoadedStubMod>,
                               mod_edges: &mut BTreeMap<String, BTreeSet<String>>,
                               resolved_uses_by_mod: &mut BTreeMap<
            String,
            Vec<(UseDecl, String, String)>,
        >,
                               child_vis: &mut BTreeMap<(String, String), bool>,
                               imported_set: &mut BTreeSet<PathBuf>,
                               record_direct_imports: bool|
         -> Result<(), Vec<ModuleDiagnostic>> {
            while let Some((from_id, from_path, from_pkg, from_segs, uses)) = queue.pop() {
                if !expanded_uses.insert(from_id.clone()) {
                    continue;
                }
                let from_file_label = from_path.display().to_string();
                let mut list = Vec::new();
                for u in &uses {
                    let (dep_pkg, dep_segs, dep_path, dep_rel, item_name) = db
                        .resolve_use_path_on_demand(
                            &from_pkg,
                            &from_segs,
                            &from_file_label,
                            u,
                            &pkg_name,
                            &pkg_dir,
                            &root_entry_path,
                            &pkg_manifests,
                            &pkg_deps,
                            child_vis,
                        )?;
                    let dep_id = mod_id(&dep_pkg, &dep_segs);
                    if dep_id != from_id {
                        mod_edges
                            .entry(from_id.clone())
                            .or_default()
                            .insert(dep_id.clone());
                    }
                    if record_direct_imports && dep_id != target_mod_id {
                        imported_set.insert(dep_path.clone());
                    }
                    if dep_id != target_mod_id && !needed_stubs.contains_key(&dep_id) {
                        let (iface, _) = db.module_interface(&dep_path)?;
                        let dep_uses = iface.interface_uses.clone();
                        mod_edges.entry(dep_id.clone()).or_default();
                        needed_stubs.insert(
                            dep_id.clone(),
                            LoadedStubMod {
                                path: dep_path.clone(),
                                pkg: dep_pkg.clone(),
                                rel_file: dep_rel,
                                items: iface.items.clone(),
                                stub_source: iface.stub_source.clone(),
                            },
                        );
                        queue.push((dep_id.clone(), dep_path, dep_pkg, dep_segs, dep_uses));
                    }
                    list.push((u.clone(), dep_id, item_name));
                }
                resolved_uses_by_mod.insert(from_id, list);
            }
            Ok(())
        };

        drain_queue(
            self,
            &mut queue,
            &mut expanded_uses,
            &mut needed_stubs,
            &mut mod_edges,
            &mut resolved_uses_by_mod,
            &mut child_vis,
            &mut imported_set,
            true,
        )?;

        // Pull in any non-imported declared modules that actually contain `impl` blocks (H2).
        for (sib_id, sib_pkg, sib_segs, sib_path, sib_rel) in declared_siblings {
            if sib_id == target_mod_id || needed_stubs.contains_key(&sib_id) {
                continue;
            }
            // Only query `module_impls` (returns constant empty fingerprint when no impls exist!).
            let Ok((impls_iface, _)) = self.module_impls(&sib_path) else {
                continue;
            };
            if !impls_iface.has_impls {
                continue;
            }
            let impl_uses = impls_iface.impl_uses.clone();
            mod_edges.entry(sib_id.clone()).or_default();
            needed_stubs.insert(
                sib_id.clone(),
                LoadedStubMod {
                    path: sib_path.clone(),
                    pkg: sib_pkg.clone(),
                    rel_file: sib_rel,
                    items: impls_iface.items.clone(),
                    stub_source: impls_iface.stub_source.clone(),
                },
            );
            queue.push((sib_id, sib_path, sib_pkg, sib_segs, impl_uses));
        }

        drain_queue(
            self,
            &mut queue,
            &mut expanded_uses,
            &mut needed_stubs,
            &mut mod_edges,
            &mut resolved_uses_by_mod,
            &mut child_vis,
            &mut imported_set,
            false,
        )?;

        // Check for cycles among the target + its transitive interface dependencies.
        let topo_order = topological_sort_ids(&mod_edges, &target_mod_id, norm, &needed_stubs)?;
        for id in &topo_order {
            if let Some(dep) = needed_stubs.get(id)
                && imported_set.contains(&dep.path)
            {
                imported_paths.push(dep.path.clone());
            }
        }

        // Build stable `blzm_<hash8>_` prefixes (independent of module count/order!).
        let mut mod_prefixes: BTreeMap<String, String> = BTreeMap::new();
        let mut used_prefixes: HashSet<String> = HashSet::new();
        for id in &topo_order {
            let mut len = 8usize;
            let prefix = loop {
                let cand = stable_module_prefix_len(id, len);
                if used_prefixes.insert(cand.clone()) {
                    break cand;
                }
                len = (len + 2).min(64);
            };
            mod_prefixes.insert(id.clone(), prefix);
        }

        // Direct symbols per module in `topo_order`.
        let mut direct_symbols: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> =
            BTreeMap::new();
        for id in &topo_order {
            let prefix = &mod_prefixes[id];
            let items: &BTreeMap<String, ExportedItem> = if id == &target_mod_id {
                &target_ast.items
            } else {
                &needed_stubs[id].items
            };
            let mut syms = BTreeMap::new();
            for (name, item) in items {
                let mangled = if id == &root_mod_id
                    && item.public
                    && matches!(
                        item.kind,
                        ItemKind::Fn | ItemKind::Struct | ItemKind::Enum | ItemKind::Type
                    )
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

        let mut exported_symbols = direct_symbols.clone();
        let mut module_imports: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> = BTreeMap::new();
        for id in &topo_order {
            let (file_label, own_items) = if id == &target_mod_id {
                (norm.display().to_string(), &target_ast.items)
            } else {
                let m = &needed_stubs[id];
                (m.path.display().to_string(), &m.items)
            };
            let mut imports: BTreeMap<String, ResolvedSymbol> = BTreeMap::new();
            if let Some(uses) = resolved_uses_by_mod.get(id) {
                for (u, dep_id, item_name) in uses {
                    let Some(sym) = exported_symbols
                        .get(dep_id)
                        .and_then(|map| map.get(item_name))
                        .cloned()
                    else {
                        return Err(vec![ModuleDiagnostic::new(
                            file_label,
                            "E-MOD-001",
                            u.line,
                            format!(
                                "unresolved import `{}`: item `{item_name}` not found in `{dep_id}`",
                                u.path.join("::")
                            ),
                        )]);
                    };
                    if dep_id != id && !sym.public {
                        return Err(vec![ModuleDiagnostic::new(
                            file_label,
                            "E-VIS-001",
                            u.line,
                            format!("item `{item_name}` in module `{dep_id}` is private"),
                        )]);
                    }
                    let bind_name = u.alias.clone().unwrap_or_else(|| item_name.clone());
                    if imports.contains_key(&bind_name) || own_items.contains_key(&bind_name) {
                        return Err(vec![ModuleDiagnostic::new(
                            file_label,
                            "E-MOD-003",
                            u.line,
                            format!("duplicate binding `{bind_name}` in module `{id}`"),
                        )]);
                    }
                    if u.public {
                        if !sym.public {
                            return Err(vec![ModuleDiagnostic::new(
                                file_label,
                                "E-VIS-001",
                                u.line,
                                format!("cannot re-export private item `{item_name}`"),
                            )]);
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
            }
            module_imports.insert(id.clone(), imports);
        }

        // Build struct-field visibility, fn ownership, and visible package sets.
        let mut struct_field_vis: HashMap<String, (String, HashMap<String, bool>)> = HashMap::new();
        let mut fn_owner_mod: HashMap<String, String> = HashMap::new();
        for id in &topo_order {
            let items: &BTreeMap<String, ExportedItem> = if id == &target_mod_id {
                &target_ast.items
            } else {
                &needed_stubs[id].items
            };
            for (local_name, sym) in &direct_symbols[id] {
                match sym.kind {
                    ItemKind::Struct => {
                        let fvis: HashMap<String, bool> = items[local_name]
                            .fields
                            .iter()
                            .map(|(k, v)| (k.clone(), *v))
                            .collect();
                        struct_field_vis.insert(sym.mangled_name.clone(), (id.clone(), fvis));
                    }
                    ItemKind::Fn => {
                        fn_owner_mod.insert(sym.mangled_name.clone(), id.clone());
                    }
                    ItemKind::Enum | ItemKind::Trait | ItemKind::Type => {}
                }
            }
        }

        let pkg_visible_map = compute_visible_pkgs(&pkg_name, &pkg_manifests, &pkg_deps);

        // Emit dependency stubs BEFORE `target_mod_id` so `stub_only_before_line` cleanly separates
        // imported interface stubs from the active module's full body.
        let mut combined = String::new();
        let mut cap_spans: Vec<CapLineSpan> = Vec::with_capacity(topo_order.len());
        let mut orig_lines_by_mod: HashMap<String, Vec<String>> = HashMap::new();
        let mut rewritten_lines_by_mod: HashMap<String, Vec<String>> = HashMap::new();
        let mut cur_line: usize = 1;

        for id in &topo_order {
            if id == &target_mod_id {
                continue;
            }
            let dep = &needed_stubs[id];
            let (rename_map, visible_fns) =
                build_rename_map(&direct_symbols[id], &module_imports[id]);
            let rewritten =
                rewrite_module_source(&dep.stub_source, &rename_map, id == &root_mod_id);
            orig_lines_by_mod.insert(
                id.clone(),
                dep.stub_source.lines().map(str::to_string).collect(),
            );
            rewritten_lines_by_mod
                .insert(id.clone(), rewritten.lines().map(str::to_string).collect());
            let nl = rewritten.bytes().filter(|&b| b == b'\n').count();
            let start_line = cur_line;
            let end_line = cur_line + nl;
            let dep_caps = pkg_manifests
                .get(&dep.pkg)
                .and_then(|(_, m)| m.caps.clone());
            cap_spans.push(CapLineSpan {
                start_line,
                end_line,
                pkg_name: dep.pkg.clone(),
                mod_id: id.clone(),
                file: dep.path.display().to_string(),
                allowed_caps: dep_caps,
                visible_fns: Some(visible_fns),
                visible_pkgs: pkg_visible_map.get(&dep.pkg).cloned(),
            });
            cur_line = end_line + 1;
            combined.push_str(&rewritten);
            combined.push('\n');
        }

        let stub_only_before_line = cur_line;

        // Now append the active module's full rewritten body.
        let (target_rename, target_visible_fns) =
            build_rename_map(&direct_symbols[&target_mod_id], &module_imports[&target_mod_id]);
        let target_rewritten = rewrite_module_source(
            &target_ast.body_source,
            &target_rename,
            target_mod_id == root_mod_id,
        );
        orig_lines_by_mod.insert(
            target_mod_id.clone(),
            target_ast.body_source.lines().map(str::to_string).collect(),
        );
        rewritten_lines_by_mod.insert(
            target_mod_id.clone(),
            target_rewritten.lines().map(str::to_string).collect(),
        );
        let nl = target_rewritten.bytes().filter(|&b| b == b'\n').count();
        let start_line = cur_line;
        let end_line = cur_line + nl;
        cap_spans.push(CapLineSpan {
            start_line,
            end_line,
            pkg_name: pkg_name.clone(),
            mod_id: target_mod_id.clone(),
            file: norm.display().to_string(),
            allowed_caps: pkg_caps,
            visible_fns: Some(target_visible_fns),
            visible_pkgs: pkg_visible_map.get(&pkg_name).cloned(),
        });
        combined.push_str(&target_rewritten);
        combined.push('\n');

        let root_file_str = norm.display().to_string();
        let diag_spans = cap_spans.clone();
        crate::check_linked_unit_with_stubs_all(
            &combined,
            struct_field_vis,
            fn_owner_mod,
            cap_spans,
            stub_only_before_line,
            false,
        )
        .map(|_| ())
        .map_err(|ds| {
            ds.into_iter()
                .map(|d| {
                    remap_linked_diag(
                        d,
                        &diag_spans,
                        &orig_lines_by_mod,
                        &rewritten_lines_by_mod,
                        &root_file_str,
                    )
                })
                .collect()
        })
    }

    // ---------------------------------------------------------------- Derived Query 4: mono_plan

    /// Compute the full monomorphized program (`MonoPlan`) for a project entry (`blazar.toml` or
    /// `.blz` root), reusing tracked `parse_module` and `check_module` results.
    pub fn mono_plan(
        &mut self,
        entry: &Path,
    ) -> Result<Arc<CachedMonoPlan>, Vec<ModuleDiagnostic>> {
        let norm = normalize_path(entry);
        let qk = QueryKey::MonoPlan(norm.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular mono_plan query on `{}`", norm.display()),
            )]);
        }

        if let Some(memo) = self.mono_memos.get(&norm) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone();
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.mono_memos.get_mut(&norm).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut.value.clone();
            }
        }

        self.stats.mono_plan_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let computed = self.compute_mono_plan(&norm);
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = match &computed {
            Ok(plan) => plan.fingerprint,
            Err(ds) => hash_diagnostics(CacheDomain::QueryMonoPlanV1, ds),
        };
        let prev_changed_at = self
            .mono_memos
            .get(&norm)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.mono_memos.insert(
            norm,
            MemoEntry {
                value: computed.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        computed
    }

    fn compute_mono_plan(
        &mut self,
        entry: &Path,
    ) -> Result<Arc<CachedMonoPlan>, Vec<ModuleDiagnostic>> {
        let is_manifest = entry.file_name().and_then(|s| s.to_str()) == Some("blazar.toml");
        let enclosing = if is_manifest {
            if !self.overlays.contains_key(entry) && is_symlink_entry(entry) {
                return Err(vec![ModuleDiagnostic::new(
                    entry.display().to_string(),
                    "E-DEP-001",
                    1,
                    format!("symlinked manifest `{}` is not allowed", entry.display()),
                )]);
            }
            Some(entry.to_path_buf())
        } else {
            self.find_enclosing_manifest_tracked(entry)?
        };

        let mut pkg_manifests: BTreeMap<String, (PathBuf, Arc<Manifest>)> = BTreeMap::new();
        let mut pkg_deps: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        let mut root_pkg = MANIFESTLESS_PKG.to_string();
        let mut root_entry_path = entry.to_path_buf();

        if let Some(mpath) = enclosing {
            let root_m = self.manifest(&mpath).map_err(|d| vec![d])?;
            let mdir = parent_dir(&mpath).to_path_buf();
            let m_entry = normalize_path(&mdir.join(&root_m.entry));
            if is_manifest || m_entry == entry {
                root_pkg = root_m.name.clone();
                root_entry_path = m_entry;
                self.load_manifest_deps_tracked(
                    &mpath,
                    &mut Vec::new(),
                    &mut HashSet::new(),
                    &mut pkg_manifests,
                    &mut pkg_deps,
                )?;
                validate_transitive_caps_tracked(&root_pkg, &pkg_manifests, &pkg_deps)?;
                self.verify_lockfile_tracked(&mpath, &root_pkg, &pkg_manifests, false)?;
            } else {
                // Single non-entry file inside a package directory: check with package caps.
                reject_symlink_components_under(&mdir, entry)?;
                let (ast, _) = self.parse_module(entry)?;
                if ast.mods.is_empty() && ast.uses.is_empty() {
                    if root_m.profile.as_deref() == Some("core") {
                        let ds = crate::compat::check_core_profile_diagnostics(
                            &ast.source,
                            &root_m.features,
                        );
                        if !ds.is_empty() {
                            return Err(ds
                                .into_iter()
                                .map(|d| {
                                    ModuleDiagnostic::from_compiler(entry.display().to_string(), d)
                                })
                                .collect());
                        }
                    }
                    let checked = self.check_module_in_root(entry, Some(entry));
                    if !checked.is_ok() {
                        return Err(checked.diagnostics.clone());
                    }
                    let prog = crate::check_program_source_with_caps(
                        &ast.source,
                        &root_m.name,
                        &entry.display().to_string(),
                        root_m.caps.clone(),
                    )
                    .map_err(|d| {
                        vec![ModuleDiagnostic::from_compiler(
                            entry.display().to_string(),
                            d,
                        )]
                    })?;
                    return Ok(build_cached_mono_plan(entry, prog, String::new()));
                }
                root_pkg = root_m.name.clone();
                self.load_manifest_deps_tracked(
                    &mpath,
                    &mut Vec::new(),
                    &mut HashSet::new(),
                    &mut pkg_manifests,
                    &mut pkg_deps,
                )?;
                validate_transitive_caps_tracked(&root_pkg, &pkg_manifests, &pkg_deps)?;
            }
        } else {
            let (ast, _) = self.parse_module(entry)?;
            if ast.mods.is_empty() && ast.uses.is_empty() {
                let checked = self.check_module_in_root(entry, Some(entry));
                if !checked.is_ok() {
                    return Err(checked.diagnostics.clone());
                }
                let prog = crate::check_program_source(&ast.source).map_err(|d| {
                    vec![ModuleDiagnostic::from_compiler(
                        entry.display().to_string(),
                        d,
                    )]
                })?;
                return Ok(build_cached_mono_plan(entry, prog, String::new()));
            }
        }

        // Discover the full module graph via tracked `file_exists` + `parse_module`.
        let mut modules: BTreeMap<String, FullLoadedMod> = BTreeMap::new();
        let mut child_vis: BTreeMap<(String, String), bool> = BTreeMap::new();

        if pkg_manifests.is_empty() {
            let dir = parent_dir(&root_entry_path).to_path_buf();
            let rel = rel_to_dir(&dir, &root_entry_path);
            self.discover_full_tree_tracked(
                &root_pkg,
                &dir,
                &rel,
                &[],
                &mut modules,
                &mut child_vis,
            )?;
        } else {
            let pkgs: Vec<(String, PathBuf, String)> = pkg_manifests
                .iter()
                .map(|(name, (mp, m))| {
                    (name.clone(), parent_dir(mp).to_path_buf(), m.entry.clone())
                })
                .collect();
            for (pname, pdir, pentry) in pkgs {
                let entry_rel = if pname == root_pkg && !is_manifest {
                    rel_to_dir(&pdir, &root_entry_path)
                } else {
                    pentry
                };
                self.discover_full_tree_tracked(
                    &pname,
                    &pdir,
                    &entry_rel,
                    &[],
                    &mut modules,
                    &mut child_vis,
                )?;
            }
        }

        // Enforce core-profile dialect rules per package.
        for m in modules.values() {
            if let Some((_, man)) = pkg_manifests.get(&m.pkg)
                && man.profile.as_deref() == Some("core")
            {
                let ds =
                    crate::compat::check_core_profile_diagnostics(&m.ast.source, &man.features);
                if !ds.is_empty() {
                    return Err(ds
                        .into_iter()
                        .map(|d| ModuleDiagnostic::from_compiler(m.path.display().to_string(), d))
                        .collect());
                }
            }
        }

        // Run cached `check_module` on every discovered module (passing the exact crate root for
        // manifestless projects with custom entry filenames like `app.blz` (M1)!).
        let explicit_for_root = pkg_manifests.is_empty().then_some(root_entry_path.as_path());
        let mod_paths: Vec<PathBuf> = modules.values().map(|m| m.path.clone()).collect();
        for mp in &mod_paths {
            let cm = self.check_module_in_root(mp, explicit_for_root);
            if !cm.is_ok() {
                return Err(cm.diagnostics.clone());
            }
        }

        // Link full bodies with stable `blzm_<hash8>_` prefixes.
        let root_mod_id = mod_id(&root_pkg, &[]);
        let mut mod_prefixes: BTreeMap<String, String> = BTreeMap::new();
        let mut used_prefixes: HashSet<String> = HashSet::new();
        for id in modules.keys() {
            let mut len = 8usize;
            let prefix = loop {
                let cand = stable_module_prefix_len(id, len);
                if used_prefixes.insert(cand.clone()) {
                    break cand;
                }
                len = (len + 2).min(64);
            };
            mod_prefixes.insert(id.clone(), prefix);
        }

        let mut direct_symbols: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> =
            BTreeMap::new();
        for (id, m) in &modules {
            let prefix = &mod_prefixes[id];
            let mut syms = BTreeMap::new();
            for (name, item) in &m.ast.items {
                let mangled = if id == &root_mod_id
                    && item.public
                    && matches!(
                        item.kind,
                        ItemKind::Fn | ItemKind::Struct | ItemKind::Enum | ItemKind::Type
                    )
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
        let mut resolved_use_targets: BTreeMap<String, Vec<(UseDecl, String, String)>> =
            BTreeMap::new();
        for (id, m) in &modules {
            let mut list = Vec::new();
            for u in &m.ast.uses {
                let (target_mod, item_name) =
                    resolve_use_in_full_map(m, u, &modules, &child_vis, &pkg_deps)?;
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

        let topo_order = topological_sort_full(&mod_edges, &modules)?;
        let mut exported_symbols = direct_symbols.clone();
        let mut module_imports: BTreeMap<String, BTreeMap<String, ResolvedSymbol>> = BTreeMap::new();
        for id in &topo_order {
            let m = &modules[id];
            let mut imports: BTreeMap<String, ResolvedSymbol> = BTreeMap::new();
            for (u, target_mod, item_name) in &resolved_use_targets[id] {
                let Some(sym) = exported_symbols
                    .get(target_mod)
                    .and_then(|map| map.get(item_name))
                    .cloned()
                else {
                    return Err(vec![ModuleDiagnostic::new(
                        m.path.display().to_string(),
                        "E-MOD-001",
                        u.line,
                        format!(
                            "unresolved import `{}`: item `{item_name}` not found in `{target_mod}`",
                            u.path.join("::")
                        ),
                    )]);
                };
                if target_mod != id && !sym.public {
                    return Err(vec![ModuleDiagnostic::new(
                        m.path.display().to_string(),
                        "E-VIS-001",
                        u.line,
                        format!("item `{item_name}` in module `{target_mod}` is private"),
                    )]);
                }
                let bind_name = u.alias.clone().unwrap_or_else(|| item_name.clone());
                if imports.contains_key(&bind_name) || m.ast.items.contains_key(&bind_name) {
                    return Err(vec![ModuleDiagnostic::new(
                        m.path.display().to_string(),
                        "E-MOD-003",
                        u.line,
                        format!("duplicate binding `{bind_name}` in module `{id}`"),
                    )]);
                }
                if u.public {
                    if !sym.public {
                        return Err(vec![ModuleDiagnostic::new(
                            m.path.display().to_string(),
                            "E-VIS-001",
                            u.line,
                            format!("cannot re-export private item `{item_name}`"),
                        )]);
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

        let mut struct_field_vis: HashMap<String, (String, HashMap<String, bool>)> = HashMap::new();
        let mut fn_owner_mod: HashMap<String, String> = HashMap::new();
        for id in &topo_order {
            let m = &modules[id];
            for (local_name, sym) in &direct_symbols[id] {
                match sym.kind {
                    ItemKind::Struct => {
                        let fvis = m.ast.items[local_name]
                            .fields
                            .iter()
                            .map(|(k, v)| (k.clone(), *v))
                            .collect();
                        struct_field_vis.insert(sym.mangled_name.clone(), (id.clone(), fvis));
                    }
                    ItemKind::Fn => {
                        fn_owner_mod.insert(sym.mangled_name.clone(), id.clone());
                    }
                    ItemKind::Enum | ItemKind::Trait | ItemKind::Type => {}
                }
            }
        }

        let pkg_visible_map = compute_visible_pkgs(&root_pkg, &pkg_manifests, &pkg_deps);

        let mut combined = String::new();
        let mut cap_spans: Vec<CapLineSpan> = Vec::with_capacity(topo_order.len());
        let mut orig_lines_by_mod: HashMap<String, Vec<String>> = HashMap::new();
        let mut rewritten_lines_by_mod: HashMap<String, Vec<String>> = HashMap::new();
        let mut cur_line: usize = 1;
        for id in &topo_order {
            let m = &modules[id];
            let (rename_map, visible_fns) =
                build_rename_map(&direct_symbols[id], &module_imports[id]);
            let rewritten =
                rewrite_module_source(&m.ast.body_source, &rename_map, id == &root_mod_id);
            orig_lines_by_mod.insert(
                id.clone(),
                m.ast.body_source.lines().map(str::to_string).collect(),
            );
            rewritten_lines_by_mod
                .insert(id.clone(), rewritten.lines().map(str::to_string).collect());
            let nl = rewritten.bytes().filter(|&b| b == b'\n').count();
            let start_line = cur_line;
            let end_line = cur_line + nl;
            let allowed_caps = pkg_manifests
                .get(&m.pkg)
                .and_then(|(_, man)| man.caps.clone());
            cap_spans.push(CapLineSpan {
                start_line,
                end_line,
                pkg_name: m.pkg.clone(),
                mod_id: id.clone(),
                file: m.path.display().to_string(),
                allowed_caps,
                visible_fns: Some(visible_fns),
                visible_pkgs: pkg_visible_map.get(&m.pkg).cloned(),
            });
            cur_line = end_line + 1;
            combined.push_str(&rewritten);
            combined.push('\n');
        }

        let root_file_str = modules[&root_mod_id].path.display().to_string();
        let diag_spans = cap_spans.clone();
        let checked_prog = crate::check_linked_unit_all(
            &combined,
            struct_field_vis,
            fn_owner_mod,
            cap_spans,
            true,
        )
        .map_err(|ds| {
            ds.into_iter()
                .map(|d| {
                    remap_linked_diag(
                        d,
                        &diag_spans,
                        &orig_lines_by_mod,
                        &rewritten_lines_by_mod,
                        &root_file_str,
                    )
                })
                .collect::<Vec<_>>()
        })?;

        let mut reexport_lines = String::new();
        if let Some(root_uses) = resolved_use_targets.get(&root_mod_id) {
            let emitted_preview = crate::emit_checked_program(&checked_prog);
            for (u, target_mod, item_name) in root_uses {
                if u.public
                    && let Some(sym) = exported_symbols
                        .get(target_mod)
                        .and_then(|map| map.get(item_name))
                {
                    let bind_name = u.alias.as_deref().unwrap_or(item_name.as_str());
                    if sym.mangled_name != bind_name && emitted_defines_item(&emitted_preview, sym)
                    {
                        reexport_lines.push_str("#[allow(unused_imports)]\n");
                        reexport_lines
                            .push_str(&format!("pub use {} as {bind_name};\n", sym.mangled_name));
                    }
                }
            }
        }

        Ok(build_cached_mono_plan(entry, checked_prog, reexport_lines))
    }

    // ---------------------------------------------------------------- Derived Query 5: emit_rust

    /// Emit `#![forbid(unsafe_code)]` Rust 2024 source + canonical SHA-256 fingerprint for `entry`.
    pub fn emit_rust(
        &mut self,
        entry: &Path,
    ) -> Result<(Arc<str>, Hash256), Vec<ModuleDiagnostic>> {
        let norm = normalize_path(entry);
        let qk = QueryKey::EmitRust(norm.clone());
        self.record_dep(Dep::Query(qk.clone()));

        if self.is_active(&qk) {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular emit_rust query on `{}`", norm.display()),
            )]);
        }

        if let Some(memo) = self.emit_memos.get(&norm) {
            if memo.verified_at == self.rev {
                self.stats.cache_hits += 1;
                return memo.value.clone();
            }
            let deps = memo.deps.clone();
            let verified_at = memo.verified_at;
            if !self.deps_changed_since(&deps, verified_at) {
                let memo_mut = self.emit_memos.get_mut(&norm).unwrap();
                memo_mut.verified_at = self.rev;
                self.stats.early_cutoffs += 1;
                return memo_mut.value.clone();
            }
        }

        self.stats.emit_rust_runs += 1;
        self.active_stack.push(ActiveFrame::new(qk));
        let computed = self.compute_emit_rust(&norm);
        let frame = self.active_stack.pop().unwrap();

        let fingerprint = match &computed {
            Ok((_, h)) => *h,
            Err(ds) => hash_diagnostics(CacheDomain::QueryEmitV1, ds),
        };
        let prev_changed_at = self
            .emit_memos
            .get(&norm)
            .and_then(|old| (old.fingerprint == fingerprint).then_some(old.changed_at));
        let changed_at = prev_changed_at.unwrap_or(self.rev);
        self.emit_memos.insert(
            norm,
            MemoEntry {
                value: computed.clone(),
                fingerprint,
                verified_at: self.rev,
                changed_at,
                deps: frame.deps,
            },
        );
        computed
    }

    fn compute_emit_rust(
        &mut self,
        norm: &Path,
    ) -> Result<(Arc<str>, Hash256), Vec<ModuleDiagnostic>> {
        let plan = self.mono_plan(norm)?;
        let mut emitted = crate::emit_checked_program(&plan.program);
        if !plan.root_reexport_lines.is_empty() {
            emitted.push_str(&plan.root_reexport_lines);
        }
        let mut kb = CacheKeyBuilder::new(CacheDomain::QueryEmitV1);
        kb.field("emitted_rs", &emitted);
        let hash = kb.finish();
        Ok((Arc::from(emitted), hash))
    }

    // ---------------------------------------------------------------- Internal Tracked Discovery

    fn find_enclosing_manifest_tracked(
        &mut self,
        path: &Path,
    ) -> Result<Option<PathBuf>, Vec<ModuleDiagnostic>> {
        if path.file_name().and_then(|n| n.to_str()) == Some("blazar.toml") {
            if !self.overlays.contains_key(path) && is_symlink_entry(path) {
                return Err(vec![ModuleDiagnostic::new(
                    path.display().to_string(),
                    "E-DEP-001",
                    1,
                    format!("symlinked manifest `{}` is not allowed", path.display()),
                )]);
            }
            if self.file_exists(path) {
                return Ok(Some(path.to_path_buf()));
            }
        }
        let mut cur = parent_dir(path).to_path_buf();
        for _ in 0..16 {
            let cand = normalize_path(&cur.join("blazar.toml"));
            if !self.overlays.contains_key(&cand) && is_symlink_entry(&cand) {
                return Err(vec![ModuleDiagnostic::new(
                    cand.display().to_string(),
                    "E-DEP-001",
                    1,
                    format!("symlinked manifest `{}` is not allowed", cand.display()),
                )]);
            }
            if self.file_exists(&cand) {
                return Ok(Some(cand));
            }
            let Some(p) = cur.parent() else {
                break;
            };
            if p == cur {
                break;
            }
            cur = p.to_path_buf();
        }
        Ok(None)
    }

    /// Only adopt an ancestor `main.blz` or `lib.blz` as the manifestless crate root if walking
    /// that candidate's `mod` tree actually reaches `path` (M1).
    fn find_manifestless_root_tracked(
        &mut self,
        path: &Path,
    ) -> Result<PathBuf, Vec<ModuleDiagnostic>> {
        let mut cur = parent_dir(path).to_path_buf();
        for _ in 0..8 {
            for candidate in ["main.blz", "lib.blz"] {
                let cand = normalize_path(&cur.join(candidate));
                if cand != path
                    && self.file_exists(&cand)
                    && self.path_reachable_from_root(&cur, &cand, path)?
                {
                    return Ok(cand);
                }
            }
            let Some(p) = cur.parent() else {
                break;
            };
            if p == cur {
                break;
            }
            cur = p.to_path_buf();
        }
        Ok(path.to_path_buf())
    }

    fn path_reachable_from_root(
        &mut self,
        pkg_dir: &Path,
        root_entry: &Path,
        target: &Path,
    ) -> Result<bool, Vec<ModuleDiagnostic>> {
        if target == root_entry {
            return Ok(true);
        }
        let Ok(segs) = self.resolve_path_segs_tracked(pkg_dir, root_entry, target) else {
            return Ok(false);
        };
        if segs.is_empty() {
            return Ok(false);
        }
        let mut dummy_vis = BTreeMap::new();
        match self.locate_module_chain_tracked(
            MANIFESTLESS_PKG,
            pkg_dir,
            root_entry,
            &segs,
            &mut dummy_vis,
        ) {
            Ok(Some((found, _))) => Ok(found == target),
            Ok(None) => Ok(false),
            Err(_) => Ok(false),
        }
    }

    /// Collect all declared module paths in visible packages using ONLY `module_interface` and
    /// `file_exists`, so `check_module` can pull trait `impl`s via `module_impls` (H2).
    fn collect_declared_modules_for_impls(
        &mut self,
        root_pkg: &str,
        root_pkg_dir: &Path,
        root_entry_path: &Path,
        pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
        pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
        child_vis: &mut BTreeMap<(String, String), bool>,
    ) -> Result<Vec<(String, String, Vec<String>, PathBuf, String)>, Vec<ModuleDiagnostic>> {
        let mut out = Vec::new();
        let mut visited_paths: HashSet<PathBuf> = HashSet::new();
        let visible = compute_visible_pkgs(root_pkg, pkg_manifests, pkg_deps);
        let allowed = visible.get(root_pkg).cloned().unwrap_or_default();

        let mut roots: Vec<(String, PathBuf, PathBuf)> = Vec::new();
        if pkg_manifests.is_empty() {
            roots.push((
                root_pkg.to_string(),
                root_pkg_dir.to_path_buf(),
                root_entry_path.to_path_buf(),
            ));
        } else {
            for pname in &allowed {
                if let Some((mp, m)) = pkg_manifests.get(pname) {
                    let pdir = parent_dir(mp).to_path_buf();
                    let pentry = normalize_path(&pdir.join(&m.entry));
                    roots.push((pname.clone(), pdir, pentry));
                }
            }
        }

        for (pname, pdir, pentry) in roots {
            let rel = rel_to_dir(&pdir, &pentry);
            self.walk_declared_mods_for_impls(
                &pname,
                &pdir,
                &pentry,
                &rel,
                &[],
                &mut visited_paths,
                child_vis,
                &mut out,
            )?;
        }
        Ok(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_declared_mods_for_impls(
        &mut self,
        pkg: &str,
        pkg_dir: &Path,
        cur_path: &Path,
        cur_rel: &str,
        cur_segs: &[String],
        visited: &mut HashSet<PathBuf>,
        child_vis: &mut BTreeMap<(String, String), bool>,
        out: &mut Vec<(String, String, Vec<String>, PathBuf, String)>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        if !visited.insert(cur_path.to_path_buf()) {
            return Ok(());
        }
        if !self.file_exists(cur_path) {
            return Ok(());
        }
        let id = mod_id(pkg, cur_segs);
        out.push((
            id.clone(),
            pkg.to_string(),
            cur_segs.to_vec(),
            cur_path.to_path_buf(),
            cur_rel.to_string(),
        ));
        let Ok((impls_iface, _)) = self.module_impls(cur_path) else {
            return Ok(());
        };
        let child_base = child_base_for_module(cur_rel, cur_segs);
        for md in &impls_iface.mods {
            let direct_rel = format!("{child_base}{}.blz", md.name);
            let nested_rel = format!("{child_base}{}/mod.blz", md.name);
            let direct_abs = normalize_path(&pkg_dir.join(&direct_rel));
            let nested_abs = normalize_path(&pkg_dir.join(&nested_rel));
            let has_direct = self.file_exists(&direct_abs);
            let has_nested = self.file_exists(&nested_abs);
            if has_direct == has_nested {
                continue;
            }
            let (next_abs, next_rel) = if has_direct {
                (direct_abs, direct_rel)
            } else {
                (nested_abs, nested_rel)
            };
            let mut next_segs = cur_segs.to_vec();
            next_segs.push(md.name.clone());
            let child_id = mod_id(pkg, &next_segs);
            child_vis.insert((id.clone(), child_id), md.public);
            self.walk_declared_mods_for_impls(
                pkg,
                pkg_dir,
                &next_abs,
                &next_rel,
                &next_segs,
                visited,
                child_vis,
                out,
            )?;
        }
        Ok(())
    }

    fn verify_lockfile_tracked(
        &mut self,
        root_manifest_path: &Path,
        root_pkg: &str,
        pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
        skip_root_checksum: bool,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        let lock_path = normalize_path(&parent_dir(root_manifest_path).join("blazar.lock"));
        if !self.overlays.contains_key(&lock_path) && is_symlink_entry(&lock_path) {
            return Err(vec![ModuleDiagnostic::new(
                lock_path.display().to_string(),
                "E-DEP-001",
                1,
                format!("symlinked lockfile `{}` is not allowed", lock_path.display()),
            )]);
        }
        if !self.file_exists(&lock_path) {
            return Ok(());
        }
        let Some(lock_text) = self.file_text(&lock_path) else {
            return Ok(());
        };
        let lock_label = lock_path.display().to_string();
        let expected = parse_lockfile_str(&lock_label, &lock_text).map_err(|d| vec![d])?;

        for name in expected.keys() {
            if !pkg_manifests.contains_key(name) {
                return Err(vec![ModuleDiagnostic::new(
                    &lock_label,
                    "E-DEP-001",
                    1,
                    format!("stale package `{name}` in `blazar.lock` is not in dependency graph"),
                )]);
            }
        }

        let mut actual_locked: BTreeMap<String, LockedPackage> = BTreeMap::new();
        for (name, (mpath, m)) in pkg_manifests {
            let pdir = parent_dir(mpath);
            let mtext = self.file_text(mpath).unwrap_or_else(|| Arc::from(""));
            let mut files = collect_blz_files(pdir).map_err(|d| vec![d])?;
            // Track every file in the package through `file_text` so edits invalidate lock checks!
            let keys: Vec<String> = files.keys().cloned().collect();
            for rel in keys {
                let abs = normalize_path(&pdir.join(&rel));
                if let Some(txt) = self.file_text(&abs) {
                    files.insert(rel, txt.to_string());
                }
            }
            let checksum = compute_package_checksum(&mtext, &m.version, &files);
            actual_locked.insert(
                name.clone(),
                LockedPackage {
                    name: name.clone(),
                    version: m.version.clone(),
                    checksum,
                },
            );
        }

        for (name, actual) in &actual_locked {
            if skip_root_checksum && name == root_pkg {
                continue;
            }
            let Some(exp) = expected.get(name) else {
                return Err(vec![ModuleDiagnostic::new(
                    &lock_label,
                    "E-DEP-001",
                    1,
                    format!("package `{name}` missing from `blazar.lock`"),
                )]);
            };
            if exp.version != actual.version || exp.checksum != actual.checksum {
                return Err(vec![ModuleDiagnostic::new(
                    &lock_label,
                    "E-DEP-001",
                    1,
                    format!(
                        "lockfile mismatch for package `{name}`: expected {} ({}), found {} ({})",
                        exp.version, exp.checksum, actual.version, actual.checksum
                    ),
                )]);
            }
        }
        Ok(())
    }

    fn load_manifest_deps_tracked(
        &mut self,
        manifest_path: &Path,
        stack: &mut Vec<PathBuf>,
        visited: &mut HashSet<PathBuf>,
        pkg_manifests: &mut BTreeMap<String, (PathBuf, Arc<Manifest>)>,
        pkg_deps: &mut BTreeMap<String, BTreeMap<String, String>>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        let norm = normalize_path(manifest_path);
        if let Some(pos) = stack.iter().position(|p| p == &norm) {
            let mut cycle: Vec<String> = stack[pos..]
                .iter()
                .map(|p| p.display().to_string())
                .collect();
            cycle.push(norm.display().to_string());
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-CYCLE-001",
                1,
                format!("circular package dependency: {}", cycle.join(" -> ")),
            )]);
        }
        if visited.contains(&norm) {
            return Ok(());
        }
        let m = self.manifest(&norm).map_err(|d| vec![d])?;
        if let Some((existing_path, _)) = pkg_manifests.get(&m.name)
            && existing_path != &norm
        {
            return Err(vec![ModuleDiagnostic::new(
                norm.display().to_string(),
                "E-DEP-001",
                1,
                format!(
                    "conflicting package name `{}` at `{}` and `{}`",
                    m.name,
                    existing_path.display(),
                    norm.display()
                ),
            )]);
        }

        stack.push(norm.clone());
        let pkg_dir = parent_dir(&norm).to_path_buf();
        let mut alias_map = BTreeMap::new();
        for (alias, dep) in &m.dependencies {
            let dep_manifest = normalize_path(&pkg_dir.join(&dep.path).join("blazar.toml"));
            if !self.overlays.contains_key(&dep_manifest) && is_symlink_entry(&dep_manifest) {
                return Err(vec![ModuleDiagnostic::new(
                    norm.display().to_string(),
                    "E-DEP-001",
                    dep.line,
                    format!(
                        "symlinked dependency manifest `{}` is not allowed",
                        dep_manifest.display()
                    ),
                )]);
            }
            if !self.file_exists(&dep_manifest) {
                return Err(vec![ModuleDiagnostic::new(
                    norm.display().to_string(),
                    "E-DEP-001",
                    dep.line,
                    format!(
                        "dependency `{alias}` manifest not found at `{}`",
                        dep_manifest.display()
                    ),
                )]);
            }
            let dep_m = self.manifest(&dep_manifest).map_err(|d| vec![d])?;
            if let Some(req_ver) = &dep.version
                && req_ver != &dep_m.version
            {
                return Err(vec![ModuleDiagnostic::new(
                    norm.display().to_string(),
                    "E-DEP-001",
                    dep.line,
                    format!(
                        "dependency `{alias}` version mismatch: required `{req_ver}`, found `{}`",
                        dep_m.version
                    ),
                )]);
            }
            alias_map.insert(alias.clone(), dep_m.name.clone());
            self.load_manifest_deps_tracked(
                &dep_manifest,
                stack,
                visited,
                pkg_manifests,
                pkg_deps,
            )?;
        }
        stack.pop();
        visited.insert(norm.clone());
        pkg_deps.insert(m.name.clone(), alias_map);
        pkg_manifests.insert(m.name.clone(), (norm, m));
        Ok(())
    }

    fn resolve_path_segs_tracked(
        &mut self,
        pkg_dir: &Path,
        root_entry_path: &Path,
        target_path: &Path,
    ) -> Result<Vec<String>, Vec<ModuleDiagnostic>> {
        if target_path == root_entry_path {
            return Ok(Vec::new());
        }
        let base_dir = parent_dir(root_entry_path);
        let rel = rel_to_dir(base_dir, target_path);
        let rel_fallback = rel_to_dir(pkg_dir, target_path);
        let chosen = if !rel.starts_with("..") {
            rel
        } else {
            rel_fallback
        };
        let stripped = chosen.strip_suffix(".blz").unwrap_or(&chosen);
        let mut segs: Vec<String> = stripped
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_string)
            .collect();
        if segs.last().map(String::as_str) == Some("mod") {
            segs.pop();
        }
        Ok(segs)
    }

    fn validate_child_mods_tracked(
        &mut self,
        pkg_dir: &Path,
        diag_file: &str,
        rel_file: &str,
        path_segs: &[String],
        mods: &[ModDecl],
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        let mut seen = HashSet::new();
        let child_base = child_base_for_module(rel_file, path_segs);
        for md in mods {
            if !seen.insert(md.name.as_str()) {
                return Err(vec![ModuleDiagnostic::new(
                    diag_file,
                    "E-MOD-001",
                    md.line,
                    format!("duplicate module declaration `mod {}`", md.name),
                )]);
            }
            let direct_rel = format!("{child_base}{}.blz", md.name);
            let nested_rel = format!("{child_base}{}/mod.blz", md.name);
            let direct_abs = normalize_path(&pkg_dir.join(&direct_rel));
            let nested_abs = normalize_path(&pkg_dir.join(&nested_rel));
            // M3: Reject symlinked directories or files beneath `pkg_dir`.
            reject_symlink_components_under(pkg_dir, &direct_abs)?;
            reject_symlink_components_under(pkg_dir, &nested_abs)?;
            let has_direct = self.file_exists(&direct_abs);
            let has_nested = self.file_exists(&nested_abs);
            if has_direct && has_nested {
                return Err(vec![ModuleDiagnostic::new(
                    diag_file,
                    "E-MOD-001",
                    md.line,
                    format!(
                        "ambiguous module `{}`: both `{direct_rel}` and `{nested_rel}` exist",
                        md.name
                    ),
                )]);
            }
            if !has_direct && !has_nested {
                return Err(vec![ModuleDiagnostic::new(
                    diag_file,
                    "E-MOD-001",
                    md.line,
                    format!(
                        "module file for `mod {}` not found (expected `{direct_rel}` or `{nested_rel}`)",
                        md.name
                    ),
                )]);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_use_path_on_demand(
        &mut self,
        from_pkg: &str,
        from_segs: &[String],
        from_file: &str,
        u: &UseDecl,
        root_pkg: &str,
        root_pkg_dir: &Path,
        root_entry_path: &Path,
        pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
        pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
        child_vis: &mut BTreeMap<(String, String), bool>,
    ) -> Result<(String, Vec<String>, PathBuf, String, String), Vec<ModuleDiagnostic>> {
        if u.path.len() < 2 {
            return Err(vec![ModuleDiagnostic::new(
                from_file,
                "E-MOD-002",
                u.line,
                format!(
                    "`use` path `{}` must name a module and an item",
                    u.path.join("::")
                ),
            )]);
        }
        let item_name = u.path.last().unwrap().clone();
        let mod_segs = &u.path[..u.path.len() - 1];

        let pkg_root_info = |pkg: &str| -> Option<(PathBuf, PathBuf)> {
            if let Some((mp, m)) = pkg_manifests.get(pkg) {
                let d = parent_dir(mp).to_path_buf();
                let e = normalize_path(&d.join(&m.entry));
                Some((d, e))
            } else if pkg == root_pkg {
                Some((root_pkg_dir.to_path_buf(), root_entry_path.to_path_buf()))
            } else {
                None
            }
        };

        let (target_pkg, target_segs) = match mod_segs[0].as_str() {
            "crate" => (from_pkg.to_string(), mod_segs[1..].to_vec()),
            "super" => {
                let mut cur = from_segs.to_vec();
                let mut idx = 0;
                while idx < mod_segs.len() && mod_segs[idx] == "super" {
                    if cur.is_empty() {
                        return Err(vec![ModuleDiagnostic::new(
                            from_file,
                            "E-MOD-002",
                            u.line,
                            "`super::` cannot escape crate root",
                        )]);
                    }
                    cur.pop();
                    idx += 1;
                }
                cur.extend_from_slice(&mod_segs[idx..]);
                (from_pkg.to_string(), cur)
            }
            first => {
                let mut rel_segs = from_segs.to_vec();
                rel_segs.extend_from_slice(mod_segs);
                let found_rel = if let Some((pdir, pentry)) = pkg_root_info(from_pkg) {
                    self.locate_module_chain_tracked(
                        from_pkg,
                        &pdir,
                        &pentry,
                        &rel_segs,
                        child_vis,
                    )?
                    .is_some()
                } else {
                    false
                };
                if found_rel {
                    (from_pkg.to_string(), rel_segs)
                } else {
                    let found_root_rel = if let Some((pdir, pentry)) = pkg_root_info(from_pkg) {
                        self.locate_module_chain_tracked(
                            from_pkg,
                            &pdir,
                            &pentry,
                            mod_segs,
                            child_vis,
                        )?
                        .is_some()
                    } else {
                        false
                    };
                    if found_root_rel {
                        (from_pkg.to_string(), mod_segs.to_vec())
                    } else if let Some(dep_pkg) =
                        pkg_deps.get(from_pkg).and_then(|d| d.get(first))
                    {
                        (dep_pkg.clone(), mod_segs[1..].to_vec())
                    } else if !pkg_deps.is_empty() {
                        return Err(vec![ModuleDiagnostic::new(
                            from_file,
                            "E-DEP-001",
                            u.line,
                            format!("unknown module or undeclared dependency `{first}`"),
                        )]);
                    } else {
                        return Err(vec![ModuleDiagnostic::new(
                            from_file,
                            "E-MOD-001",
                            u.line,
                            format!("unresolved module `{}`", mod_segs.join("::")),
                        )]);
                    }
                }
            }
        };

        let Some((t_dir, t_entry)) = pkg_root_info(&target_pkg) else {
            return Err(vec![ModuleDiagnostic::new(
                from_file,
                "E-MOD-001",
                u.line,
                format!("module `{}` not found", mod_id(&target_pkg, &target_segs)),
            )]);
        };

        let Some((target_abs, target_rel)) = self.locate_module_chain_tracked(
            &target_pkg,
            &t_dir,
            &t_entry,
            &target_segs,
            child_vis,
        )?
        else {
            return Err(vec![ModuleDiagnostic::new(
                from_file,
                "E-MOD-001",
                u.line,
                format!("module `{}` not found", mod_id(&target_pkg, &target_segs)),
            )]);
        };

        // Enforce module privacy along every segment beyond the common ancestor.
        let common = if from_pkg == target_pkg {
            from_segs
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
            let visible_to_descendant = from_pkg == target_pkg
                && from_segs.len() >= depth
                && from_segs[..depth] == target_segs[..depth];
            if !visible_to_descendant
                && !child_vis
                    .get(&(parent_id, child_id))
                    .copied()
                    .unwrap_or(false)
            {
                return Err(vec![ModuleDiagnostic::new(
                    from_file,
                    "E-VIS-001",
                    u.line,
                    format!("module `{}` is private", target_segs[depth]),
                )]);
            }
        }

        Ok((target_pkg, target_segs, target_abs, target_rel, item_name))
    }

    fn locate_module_chain_tracked(
        &mut self,
        pkg: &str,
        pkg_dir: &Path,
        entry_path: &Path,
        target_segs: &[String],
        child_vis: &mut BTreeMap<(String, String), bool>,
    ) -> Result<Option<(PathBuf, String)>, Vec<ModuleDiagnostic>> {
        reject_symlink_components_under(pkg_dir, entry_path)?;
        if !self.file_exists(entry_path) {
            return Ok(None);
        }
        let mut cur_path = entry_path.to_path_buf();
        let mut cur_rel = rel_to_dir(pkg_dir, entry_path);
        let mut cur_segs: Vec<String> = Vec::new();

        for seg in target_segs {
            let (iface, _) = self.module_interface(&cur_path)?;
            let Some(md) = iface.mods.iter().find(|m| m.name == *seg) else {
                return Ok(None);
            };
            let child_base = child_base_for_module(&cur_rel, &cur_segs);
            let direct_rel = format!("{child_base}{seg}.blz");
            let nested_rel = format!("{child_base}{seg}/mod.blz");
            let direct_abs = normalize_path(&pkg_dir.join(&direct_rel));
            let nested_abs = normalize_path(&pkg_dir.join(&nested_rel));
            reject_symlink_components_under(pkg_dir, &direct_abs)?;
            reject_symlink_components_under(pkg_dir, &nested_abs)?;
            let has_direct = self.file_exists(&direct_abs);
            let has_nested = self.file_exists(&nested_abs);
            if has_direct && has_nested {
                return Err(vec![ModuleDiagnostic::new(
                    cur_rel,
                    "E-MOD-001",
                    md.line,
                    format!(
                        "ambiguous module `{seg}`: both `{direct_rel}` and `{nested_rel}` exist"
                    ),
                )]);
            }
            let (next_abs, next_rel) = if has_direct {
                (direct_abs, direct_rel)
            } else if has_nested {
                (nested_abs, nested_rel)
            } else {
                return Ok(None);
            };
            let parent_id = mod_id(pkg, &cur_segs);
            cur_segs.push(seg.clone());
            let child_id = mod_id(pkg, &cur_segs);
            child_vis.insert((parent_id, child_id), md.public);
            cur_path = next_abs;
            cur_rel = next_rel;
        }
        Ok(Some((cur_path, cur_rel)))
    }

    fn discover_full_tree_tracked(
        &mut self,
        pkg: &str,
        pkg_dir: &Path,
        rel_file: &str,
        path_segs: &[String],
        modules: &mut BTreeMap<String, FullLoadedMod>,
        child_vis: &mut BTreeMap<(String, String), bool>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        let abs_path = normalize_path(&pkg_dir.join(rel_file));
        reject_symlink_components_under(pkg_dir, &abs_path)?;
        if !self.file_exists(&abs_path) {
            return Err(vec![ModuleDiagnostic::new(
                rel_file,
                "E-MOD-001",
                1,
                format!("module file `{rel_file}` not found"),
            )]);
        }
        let (ast, _) = self.parse_module(&abs_path)?;
        let id = mod_id(pkg, path_segs);
        let mods_clone = ast.mods.clone();
        modules.insert(
            id.clone(),
            FullLoadedMod {
                pkg: pkg.to_string(),
                path_segs: path_segs.to_vec(),
                path: abs_path,
                ast,
            },
        );

        let mut seen = HashSet::new();
        let child_base = child_base_for_module(rel_file, path_segs);
        for md in mods_clone {
            if !seen.insert(md.name.clone()) {
                return Err(vec![ModuleDiagnostic::new(
                    rel_file,
                    "E-MOD-001",
                    md.line,
                    format!("duplicate module declaration `mod {}`", md.name),
                )]);
            }
            let direct_rel = format!("{child_base}{}.blz", md.name);
            let nested_rel = format!("{child_base}{}/mod.blz", md.name);
            let direct_abs = normalize_path(&pkg_dir.join(&direct_rel));
            let nested_abs = normalize_path(&pkg_dir.join(&nested_rel));
            reject_symlink_components_under(pkg_dir, &direct_abs)?;
            reject_symlink_components_under(pkg_dir, &nested_abs)?;
            let has_direct = self.file_exists(&direct_abs);
            let has_nested = self.file_exists(&nested_abs);
            if has_direct && has_nested {
                return Err(vec![ModuleDiagnostic::new(
                    rel_file,
                    "E-MOD-001",
                    md.line,
                    format!(
                        "ambiguous module `{}`: both `{direct_rel}` and `{nested_rel}` exist",
                        md.name
                    ),
                )]);
            }
            let child_rel = if has_direct {
                direct_rel
            } else if has_nested {
                nested_rel
            } else {
                return Err(vec![ModuleDiagnostic::new(
                    rel_file,
                    "E-MOD-001",
                    md.line,
                    format!(
                        "module file for `mod {}` not found (expected `{direct_rel}` or `{nested_rel}`)",
                        md.name
                    ),
                )]);
            };
            let mut child_segs = path_segs.to_vec();
            child_segs.push(md.name.clone());
            let child_id = mod_id(pkg, &child_segs);
            child_vis.insert((id.clone(), child_id), md.public);
            self.discover_full_tree_tracked(
                pkg,
                pkg_dir,
                &child_rel,
                &child_segs,
                modules,
                child_vis,
            )?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- Helper Types & Functions

#[derive(Debug, Clone)]
struct LoadedStubMod {
    path: PathBuf,
    pkg: String,
    #[allow(dead_code)]
    rel_file: String,
    items: BTreeMap<String, ExportedItem>,
    stub_source: String,
}

#[derive(Debug, Clone)]
struct FullLoadedMod {
    pkg: String,
    path_segs: Vec<String>,
    path: PathBuf,
    ast: Arc<ParsedModuleAst>,
}

fn build_cached_mono_plan(
    entry: &Path,
    program: crate::Program,
    root_reexport_lines: String,
) -> Arc<CachedMonoPlan> {
    let has_main = program
        .generics
        .mono
        .functions
        .iter()
        .any(|f| f.mangled_name == "main");
    let fn_count = program.generics.mono.functions.len();
    let struct_count = program.generics.mono.structs.len();
    let enum_count = program.generics.mono.enums.len();
    let emitted_preview = crate::emit_checked_program(&program);
    let mut kb = CacheKeyBuilder::new(CacheDomain::QueryMonoPlanV1);
    kb.field("emitted", &emitted_preview)
        .field("reexports", &root_reexport_lines)
        .field_bool("has_main", has_main)
        .field_u64("fn_count", fn_count as u64)
        .field_u64("struct_count", struct_count as u64)
        .field_u64("enum_count", enum_count as u64);
    let fingerprint = kb.finish();
    Arc::new(CachedMonoPlan {
        entry: entry.to_path_buf(),
        program: Arc::new(program),
        root_reexport_lines,
        has_main,
        fn_count,
        struct_count,
        enum_count,
        fingerprint,
    })
}

/// Normalize a path lexically while anchoring relative paths to the current working directory (M4).
/// Pops only `Component::Normal` on `..` so leading `..` components are never corrupted.
pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let anchored = if path.is_relative() {
        match std::env::current_dir() {
            Ok(cwd) => cwd.join(path),
            Err(_) => path.to_path_buf(),
        }
    } else {
        path.to_path_buf()
    };
    let mut comps: Vec<Component<'_>> = Vec::new();
    for comp in anchored.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match comps.last() {
                Some(Component::Normal(_)) => {
                    comps.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => comps.push(comp),
            },
            other => comps.push(other),
        }
    }
    let mut out = PathBuf::new();
    for c in comps {
        out.push(c.as_os_str());
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

fn parent_dir(path: &Path) -> &Path {
    match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

fn rel_to_dir(dir: &Path, file: &Path) -> String {
    file.strip_prefix(dir)
        .unwrap_or(file)
        .to_string_lossy()
        .replace('\\', "/")
}

fn is_symlink_entry(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
}

/// Reject any symlink component strictly below `base` along `path` (M3).
fn reject_symlink_components_under(
    base: &Path,
    path: &Path,
) -> Result<(), Vec<ModuleDiagnostic>> {
    let Ok(rel) = path.strip_prefix(base) else {
        return Ok(());
    };
    let mut cur = base.to_path_buf();
    for comp in rel.components() {
        cur.push(comp.as_os_str());
        if is_symlink_entry(&cur) {
            return Err(vec![ModuleDiagnostic::new(
                path.display().to_string(),
                "E-MOD-001",
                1,
                format!("symlink `{}` is not allowed inside package root", cur.display()),
            )]);
        }
    }
    Ok(())
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn read_disk_file(path: &Path) -> Option<Arc<str>> {
    if !is_regular_non_symlink_file(path) {
        return None;
    }
    fs::read_to_string(path).ok().map(Arc::from)
}

fn parse_manifest_from_opt(
    path: &Path,
    text: Option<&str>,
) -> Result<Arc<Manifest>, ModuleDiagnostic> {
    let file_str = path.display().to_string();
    let Some(raw) = text else {
        return Err(ModuleDiagnostic::new(
            file_str,
            "E-DEP-001",
            1,
            format!("cannot read manifest `{}`: file not found", path.display()),
        ));
    };
    parse_manifest_str(&file_str, raw).map(Arc::new)
}

fn child_base_for_module(rel_file: &str, path_segs: &[String]) -> String {
    let parent_dir = match rel_file.rsplit_once('/') {
        Some((d, _)) => format!("{d}/"),
        None => String::new(),
    };
    let is_mod_rs_or_root = path_segs.is_empty() || rel_file.ends_with("/mod.blz");
    if is_mod_rs_or_root {
        parent_dir
    } else {
        let stem = rel_file.strip_suffix(".blz").unwrap_or(rel_file);
        format!("{stem}/")
    }
}

fn hash_diagnostics(domain: CacheDomain, ds: &[ModuleDiagnostic]) -> Hash256 {
    let mut kb = CacheKeyBuilder::new(domain);
    kb.field_u64("diag_count", ds.len() as u64);
    for d in ds {
        kb.field("file", &d.file)
            .field("code", d.code)
            .field_u64("line", d.line as u64)
            .field_u64("col", d.col.unwrap_or(0) as u64)
            .field("msg", &d.message)
            .field("help", d.help.as_deref().unwrap_or(""));
    }
    kb.finish()
}

fn build_rename_map(
    direct: &BTreeMap<String, ResolvedSymbol>,
    imports: &BTreeMap<String, ResolvedSymbol>,
) -> (HashMap<String, String>, BTreeSet<String>) {
    let mut rename_map = HashMap::new();
    let mut visible_fns = BTreeSet::new();
    for (local_name, sym) in direct {
        if local_name != &sym.mangled_name {
            rename_map.insert(local_name.clone(), sym.mangled_name.clone());
        }
        if sym.kind == ItemKind::Fn {
            visible_fns.insert(sym.mangled_name.clone());
        }
    }
    for (bind_name, sym) in imports {
        rename_map.insert(bind_name.clone(), sym.mangled_name.clone());
        if sym.kind == ItemKind::Fn {
            visible_fns.insert(sym.mangled_name.clone());
        }
    }
    (rename_map, visible_fns)
}

fn compute_visible_pkgs(
    root_pkg: &str,
    pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
    pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
) -> BTreeMap<String, BTreeSet<String>> {
    let mut all_pkgs: BTreeSet<String> = pkg_manifests.keys().cloned().collect();
    all_pkgs.insert(root_pkg.to_string());
    let mut out = BTreeMap::new();
    for pkg in all_pkgs {
        let mut reachable = BTreeSet::new();
        let mut queue = vec![pkg.clone()];
        while let Some(cur) = queue.pop() {
            if reachable.insert(cur.clone())
                && let Some(deps) = pkg_deps.get(&cur)
            {
                for dep_pkg in deps.values() {
                    if !reachable.contains(dep_pkg) {
                        queue.push(dep_pkg.clone());
                    }
                }
            }
        }
        out.insert(pkg, reachable);
    }
    out
}

fn validate_transitive_caps_tracked(
    root_pkg: &str,
    pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
    pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(), Vec<ModuleDiagnostic>> {
    let mut visited: HashSet<(String, BTreeSet<Capability>)> = HashSet::new();
    fn walk(
        parent_pkg: &str,
        parent_caps: Option<&BTreeSet<Capability>>,
        pkg_manifests: &BTreeMap<String, (PathBuf, Arc<Manifest>)>,
        pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
        visited: &mut HashSet<(String, BTreeSet<Capability>)>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        let Some(deps) = pkg_deps.get(parent_pkg) else {
            return Ok(());
        };
        for dep_pkg in deps.values() {
            let Some((dep_path, dep_m)) = pkg_manifests.get(dep_pkg) else {
                continue;
            };
            if let Some(ceiling) = parent_caps {
                let Some(dep_caps) = &dep_m.caps else {
                    return Err(vec![ModuleDiagnostic::new(
                        dep_path.display().to_string(),
                        "E-CAP-002",
                        1,
                        format!(
                            "dependency `{dep_pkg}` omits `caps = [...]`, which is not permitted under parent `{parent_pkg}` (caps = [{}])",
                            format_caps(ceiling)
                        ),
                    )]);
                };
                for c in dep_caps {
                    if !ceiling.contains(c) {
                        return Err(vec![ModuleDiagnostic::new(
                            dep_path.display().to_string(),
                            "E-CAP-002",
                            1,
                            format!(
                                "dependency `{dep_pkg}` declares capability `{c}`, exceeding parent `{parent_pkg}` ceiling (caps = [{}])",
                                format_caps(ceiling)
                            ),
                        )]);
                    }
                }
                let effective = dep_caps.clone();
                if visited.insert((dep_pkg.clone(), effective.clone())) {
                    walk(dep_pkg, Some(&effective), pkg_manifests, pkg_deps, visited)?;
                }
            } else {
                let next_caps = dep_m.caps.clone();
                if let Some(nc) = next_caps {
                    if visited.insert((dep_pkg.clone(), nc.clone())) {
                        walk(dep_pkg, Some(&nc), pkg_manifests, pkg_deps, visited)?;
                    }
                } else {
                    walk(dep_pkg, None, pkg_manifests, pkg_deps, visited)?;
                }
            }
        }
        Ok(())
    }
    let root_caps = pkg_manifests
        .get(root_pkg)
        .and_then(|(_, m)| m.caps.as_ref());
    walk(root_pkg, root_caps, pkg_manifests, pkg_deps, &mut visited)
}

fn topological_sort_ids(
    edges: &BTreeMap<String, BTreeSet<String>>,
    target_id: &str,
    target_path: &Path,
    needed: &BTreeMap<String, LoadedStubMod>,
) -> Result<Vec<String>, Vec<ModuleDiagnostic>> {
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();

    fn dfs(
        node: &str,
        edges: &BTreeMap<String, BTreeSet<String>>,
        target_id: &str,
        target_path: &Path,
        needed: &BTreeMap<String, LoadedStubMod>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        state.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(deps) = edges.get(node) {
            for dep in deps {
                match state.get(dep).copied().unwrap_or(0) {
                    1 => {
                        let pos = stack.iter().position(|n| n == dep).unwrap_or(0);
                        let mut cycle: Vec<String> = stack[pos..].to_vec();
                        cycle.push(dep.clone());
                        let file = if node == target_id {
                            target_path.display().to_string()
                        } else {
                            needed
                                .get(node)
                                .map(|m| m.path.display().to_string())
                                .unwrap_or_else(|| node.to_string())
                        };
                        return Err(vec![ModuleDiagnostic::new(
                            file,
                            "E-CYCLE-001",
                            1,
                            format!("circular module dependency: {}", cycle.join(" -> ")),
                        )]);
                    }
                    0 => dfs(dep, edges, target_id, target_path, needed, state, stack, order)?,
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
            dfs(
                id,
                edges,
                target_id,
                target_path,
                needed,
                &mut state,
                &mut stack,
                &mut order,
            )?;
        }
    }
    Ok(order)
}

fn topological_sort_full(
    edges: &BTreeMap<String, BTreeSet<String>>,
    modules: &BTreeMap<String, FullLoadedMod>,
) -> Result<Vec<String>, Vec<ModuleDiagnostic>> {
    let mut state: BTreeMap<String, u8> = BTreeMap::new();
    let mut stack: Vec<String> = Vec::new();
    let mut order: Vec<String> = Vec::new();

    fn dfs(
        node: &str,
        edges: &BTreeMap<String, BTreeSet<String>>,
        modules: &BTreeMap<String, FullLoadedMod>,
        state: &mut BTreeMap<String, u8>,
        stack: &mut Vec<String>,
        order: &mut Vec<String>,
    ) -> Result<(), Vec<ModuleDiagnostic>> {
        state.insert(node.to_string(), 1);
        stack.push(node.to_string());
        if let Some(deps) = edges.get(node) {
            for dep in deps {
                match state.get(dep).copied().unwrap_or(0) {
                    1 => {
                        let pos = stack.iter().position(|n| n == dep).unwrap_or(0);
                        let mut cycle: Vec<String> = stack[pos..].to_vec();
                        cycle.push(dep.clone());
                        let file = modules
                            .get(node)
                            .map(|m| m.path.display().to_string())
                            .unwrap_or_else(|| node.to_string());
                        return Err(vec![ModuleDiagnostic::new(
                            file,
                            "E-CYCLE-001",
                            1,
                            format!("circular module dependency: {}", cycle.join(" -> ")),
                        )]);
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

fn resolve_use_in_full_map(
    from: &FullLoadedMod,
    u: &UseDecl,
    modules: &BTreeMap<String, FullLoadedMod>,
    child_vis: &BTreeMap<(String, String), bool>,
    pkg_deps: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<(String, String), Vec<ModuleDiagnostic>> {
    let from_file = from.path.display().to_string();
    if u.path.len() < 2 {
        return Err(vec![ModuleDiagnostic::new(
            from_file,
            "E-MOD-002",
            u.line,
            format!(
                "`use` path `{}` must name a module and an item",
                u.path.join("::")
            ),
        )]);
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
                    return Err(vec![ModuleDiagnostic::new(
                        from_file,
                        "E-MOD-002",
                        u.line,
                        "`super::` cannot escape crate root",
                    )]);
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
            } else if !pkg_deps.is_empty() {
                return Err(vec![ModuleDiagnostic::new(
                    from_file,
                    "E-DEP-001",
                    u.line,
                    format!("unknown module or undeclared dependency `{first}`"),
                )]);
            } else {
                return Err(vec![ModuleDiagnostic::new(
                    from_file,
                    "E-MOD-001",
                    u.line,
                    format!("unresolved module `{}`", mod_segs.join("::")),
                )]);
            }
        }
    };

    let target_id = mod_id(&target_pkg, &target_segs);
    if !modules.contains_key(&target_id) {
        return Err(vec![ModuleDiagnostic::new(
            from_file,
            "E-MOD-001",
            u.line,
            format!("module `{target_id}` not found"),
        )]);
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
                .get(&(parent_id, child_id))
                .copied()
                .unwrap_or(false)
        {
            return Err(vec![ModuleDiagnostic::new(
                from_file,
                "E-VIS-001",
                u.line,
                format!("module `{}` is private", target_segs[depth]),
            )]);
        }
    }

    Ok((target_id, item_name))
}

// ---------------------------------------------------------------- Interface Stub Extractors

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopKind {
    Fn,
    Struct,
    Enum,
    Trait,
    Type,
    Impl,
    TestOrBench,
    Other,
}

#[derive(Debug, Clone)]
struct TopItemSpan<'a> {
    kind: TopKind,
    name: &'a str,
    is_pub: bool,
    is_generic: bool,
    header: &'a str,
    full: &'a str,
}

fn render_item_stub(item: &TopItemSpan<'_>) -> String {
    match item.kind {
        TopKind::Struct | TopKind::Enum | TopKind::Trait | TopKind::Type => {
            item.full.trim().to_string()
        }
        TopKind::Fn => {
            if item.is_generic {
                item.full.trim().to_string()
            } else {
                // L1: newline before `{}` prevents a trailing `// comment` on header from swallowing `{}`.
                format!("{}\n{{}}", item.header.trim())
            }
        }
        TopKind::Impl => {
            if item.is_generic {
                item.full.trim().to_string()
            } else {
                stub_concrete_impl(item.full)
            }
        }
        TopKind::TestOrBench | TopKind::Other => String::new(),
    }
}

/// Extract canonical early-cutoff stub declarations from a module's body source (H1, L1).
///
/// Uses a referenced-name fixed-point closure seeded from all `pub` items and all `impl` blocks:
/// - All `pub struct`, `pub enum`, `pub trait`: kept in full.
/// - Non-generic `pub fn`: signature kept, body stripped to `\n{}`.
/// - Generic `pub fn<T>` / `impl<T>`: kept in full (monomorphization depends on generic bodies).
/// - Concrete `impl`: header + method signatures kept, method bodies stripped to `\n{}`.
/// - Private `struct`/`enum`/`trait` referenced directly or transitively by any kept item: kept in full.
/// - Private `fn` referenced by a kept generic body: signature stub kept (full body if generic).
/// - Unreferenced private items & `test`/`bench` blocks: omitted.
pub(crate) fn extract_interface_stub(body_source: &str) -> String {
    let spans = scan_top_level_spans(body_source);
    if spans.is_empty() {
        return String::new();
    }

    let rendered: Vec<String> = spans.iter().map(render_item_stub).collect();
    let mut keep = vec![false; spans.len()];
    let mut referenced: HashSet<String> = HashSet::new();

    // Seed with all public items and all `impl` blocks.
    for (idx, item) in spans.iter().enumerate() {
        if matches!(item.kind, TopKind::TestOrBench | TopKind::Other) {
            continue;
        }
        if item.is_pub || item.kind == TopKind::Impl {
            keep[idx] = true;
            for tok in simple_tokens(&rendered[idx]) {
                referenced.insert(tok.text);
            }
        }
    }

    // Fixed-point closure: keep any private struct/enum/trait/fn whose name is referenced by a
    // kept item (so `pub struct Wrapper { inner: Secret }` or `impl PrivateTrait for PrivateTy`
    // always stays self-contained without breaking early cutoff on unreferenced private items).
    loop {
        let mut added = false;
        for (idx, item) in spans.iter().enumerate() {
            if keep[idx] || matches!(item.kind, TopKind::TestOrBench | TopKind::Other) {
                continue;
            }
            if !item.name.is_empty() && referenced.contains(item.name) {
                keep[idx] = true;
                added = true;
                for tok in simple_tokens(&rendered[idx]) {
                    referenced.insert(tok.text);
                }
            }
        }
        if !added {
            break;
        }
    }

    let mut out = String::new();
    for (idx, text) in rendered.into_iter().enumerate() {
        if keep[idx] && !text.is_empty() {
            out.push_str(&text);
            out.push('\n');
        }
    }
    out
}

/// Extract ONLY `impl` blocks and the types/traits/fns they transitively reference from an
/// already-stubbed `ExportedInterface::stub_source` (H2).
fn extract_impls_only_stub(interface_stub: &str) -> (bool, String) {
    let spans = scan_top_level_spans(interface_stub);
    let has_impl = spans.iter().any(|s| s.kind == TopKind::Impl);
    if !has_impl {
        return (false, String::new());
    }

    let mut keep = vec![false; spans.len()];
    let mut referenced: HashSet<String> = HashSet::new();
    for (idx, item) in spans.iter().enumerate() {
        if item.kind == TopKind::Impl {
            keep[idx] = true;
            for tok in simple_tokens(item.full) {
                referenced.insert(tok.text);
            }
        }
    }
    loop {
        let mut added = false;
        for (idx, item) in spans.iter().enumerate() {
            if keep[idx] || matches!(item.kind, TopKind::TestOrBench | TopKind::Other) {
                continue;
            }
            if !item.name.is_empty() && referenced.contains(item.name) {
                keep[idx] = true;
                added = true;
                for tok in simple_tokens(item.full) {
                    referenced.insert(tok.text);
                }
            }
        }
        if !added {
            break;
        }
    }

    let mut out = String::new();
    for (idx, item) in spans.iter().enumerate() {
        if keep[idx] {
            out.push_str(item.full.trim());
            out.push('\n');
        }
    }
    (true, out)
}

fn stub_concrete_impl(impl_src: &str) -> String {
    let Some(open_brace) = find_first_brace_outside_strings(impl_src) else {
        return impl_src.trim().to_string();
    };
    let Some(close_brace) = impl_src.rfind('}') else {
        return impl_src.trim().to_string();
    };
    if close_brace <= open_brace {
        return impl_src.trim().to_string();
    }
    let header = impl_src[..open_brace].trim();
    let inner = &impl_src[open_brace + 1..close_brace];
    let methods = scan_top_level_spans(inner);
    let mut out = String::new();
    // L1: newline before `{` so a trailing `// comment` on `impl ...` never swallows `{`.
    out.push_str(header);
    out.push_str("\n{\n");
    for m in methods {
        if m.kind == TopKind::Fn {
            out.push_str("    ");
            out.push_str(m.header.trim());
            out.push_str("\n    {}\n");
        }
    }
    out.push('}');
    out
}

fn find_first_brace_outside_strings(src: &str) -> Option<usize> {
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i = skip_block_comment(bytes, i);
            continue;
        }
        if b == b'"' {
            i = skip_string(bytes, i);
            continue;
        }
        if b == b'{' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_top_level_spans(src: &str) -> Vec<TopItemSpan<'_>> {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut out = Vec::new();

    while i < len {
        i = skip_ws_and_comments(bytes, i);
        if i >= len {
            break;
        }
        let item_start = i;

        // Allow leading `@attr(...)` (e.g. `@budget(...)`) attached to `[pub] fn`.
        let mut head_pos = i;
        while head_pos < len && bytes[head_pos] == b'@' {
            head_pos += 1;
            let (_, after_attr) = read_word(src, head_pos);
            head_pos = skip_ws_and_comments(bytes, after_attr);
            if head_pos < len && bytes[head_pos] == b'(' {
                let mut pdepth = 0usize;
                while head_pos < len {
                    let b = bytes[head_pos];
                    if b == b'"' {
                        head_pos = skip_string(bytes, head_pos);
                        continue;
                    }
                    if b == b'(' {
                        pdepth += 1;
                    } else if b == b')' {
                        pdepth = pdepth.saturating_sub(1);
                        head_pos += 1;
                        if pdepth == 0 {
                            break;
                        }
                        continue;
                    }
                    head_pos += 1;
                }
            }
            head_pos = skip_ws_and_comments(bytes, head_pos);
        }

        let (w1, next1) = read_word(src, head_pos);
        if w1.is_empty() {
            i = if head_pos > i {
                head_pos
            } else {
                i + src[i..].chars().next().map(char::len_utf8).unwrap_or(1)
            };
            continue;
        }
        let (is_pub, mut kw, mut after_kw) = if w1 == "pub" {
            let k_start = skip_ws_and_comments(bytes, next1);
            let (w2, next2) = read_word(src, k_start);
            (true, w2, next2)
        } else {
            (false, w1, next1)
        };
        if kw == "asm" {
            let fn_start = skip_ws_and_comments(bytes, after_kw);
            let (w_fn, next_fn) = read_word(src, fn_start);
            if w_fn == "fn" {
                kw = w_fn;
                after_kw = next_fn;
            }
        }

        let kind = match kw {
            "fn" => TopKind::Fn,
            "struct" => TopKind::Struct,
            "enum" => TopKind::Enum,
            "trait" => TopKind::Trait,
            "type" => TopKind::Type,
            "impl" => TopKind::Impl,
            "test" | "bench" => TopKind::TestOrBench,
            _ => TopKind::Other,
        };

        if kind == TopKind::Type {
            // `type Name = Base where pred [;]` — ends at `;` or before the next top-level item.
            let name_start = skip_ws_and_comments(bytes, after_kw);
            let (item_name, after_name) = read_word(src, name_start);
            let mut cur = after_name;
            let mut paren_depth = 0usize;
            let mut angle_depth = 0usize;
            let mut saw_where = false;
            while cur < len {
                let b = bytes[cur];
                if b == b'/' && bytes.get(cur + 1) == Some(&b'/') {
                    while cur < len && bytes[cur] != b'\n' {
                        cur += 1;
                    }
                    continue;
                }
                if b == b'/' && bytes.get(cur + 1) == Some(&b'*') {
                    cur = skip_block_comment(bytes, cur);
                    continue;
                }
                if b == b'"' {
                    cur = skip_string(bytes, cur);
                    continue;
                }
                if b == b'(' {
                    paren_depth += 1;
                    cur += 1;
                    continue;
                }
                if b == b')' {
                    paren_depth = paren_depth.saturating_sub(1);
                    cur += 1;
                    continue;
                }
                if !saw_where && b == b'<' {
                    angle_depth += 1;
                    cur += 1;
                    continue;
                }
                if !saw_where && b == b'>' {
                    angle_depth = angle_depth.saturating_sub(1);
                    cur += 1;
                    continue;
                }
                if paren_depth == 0 && angle_depth == 0 {
                    if b == b';' {
                        cur += 1;
                        break;
                    }
                    if b == b'@' && saw_where {
                        break;
                    }
                    if b.is_ascii_alphabetic() || b == b'_' {
                        let (w, end_w) = read_word(src, cur);
                        if !saw_where && w == "where" {
                            saw_where = true;
                            cur = end_w;
                            continue;
                        }
                        if saw_where
                            && matches!(
                                w,
                                "pub"
                                    | "fn"
                                    | "struct"
                                    | "enum"
                                    | "trait"
                                    | "type"
                                    | "impl"
                                    | "use"
                                    | "mod"
                                    | "test"
                                    | "bench"
                                    | "asm"
                            )
                        {
                            break;
                        }
                        cur = end_w;
                        continue;
                    }
                }
                cur += 1;
            }
            let full = &src[item_start..cur];
            out.push(TopItemSpan {
                kind,
                name: item_name,
                is_pub,
                is_generic: false,
                header: full,
                full,
            });
            i = cur;
            continue;
        }

        // Advance to matching `{ ... }` or terminating `;`.
        let mut cur = after_kw;
        let mut brace_open: Option<usize> = None;
        let mut has_generic_angle = false;
        let mut paren_depth = 0usize;
        let mut saw_open_paren = false;
        let mut item_name: &str = "";
        let mut in_contract = false;
        let mut expect_contract_brace = false;

        while cur < len {
            let b = bytes[cur];
            if b == b'/' && bytes.get(cur + 1) == Some(&b'/') {
                while cur < len && bytes[cur] != b'\n' {
                    cur += 1;
                }
                continue;
            }
            if b == b'/' && bytes.get(cur + 1) == Some(&b'*') {
                cur = skip_block_comment(bytes, cur);
                continue;
            }
            if b == b'"' {
                cur = skip_string(bytes, cur);
                continue;
            }
            if b == b'(' {
                saw_open_paren = true;
                paren_depth += 1;
            } else if b == b')' {
                paren_depth = paren_depth.saturating_sub(1);
            } else if b == b'<' && paren_depth == 0 {
                // Only `<...>` immediately after item name (before `(`) or after `impl` is a
                // generic parameter list; return types like `-> Vec<u64>` are concrete.
                if kind == TopKind::Impl || (!item_name.is_empty() && !saw_open_paren) {
                    has_generic_angle = true;
                }
            } else if (b.is_ascii_alphabetic() || b == b'_') && paren_depth == 0 {
                let (w, end_w) = read_word(src, cur);
                if item_name.is_empty() {
                    item_name = w;
                } else if kind == TopKind::Fn && saw_open_paren {
                    if w == "requires" || w == "ensures" {
                        in_contract = true;
                        expect_contract_brace = false;
                    } else if in_contract && matches!(w, "if" | "else" | "match") {
                        expect_contract_brace = true;
                    }
                }
                cur = end_w;
                continue;
            } else if b == b'{' {
                if paren_depth == 0 && expect_contract_brace {
                    // Skip balanced `{ ... }` belonging to an `if`/`else`/`match` inside a contract clause.
                    let mut j = cur + 1;
                    let mut bdepth = 1usize;
                    while j < len && bdepth > 0 {
                        let cb = bytes[j];
                        if cb == b'/' && bytes.get(j + 1) == Some(&b'/') {
                            while j < len && bytes[j] != b'\n' {
                                j += 1;
                            }
                            continue;
                        }
                        if cb == b'/' && bytes.get(j + 1) == Some(&b'*') {
                            j = skip_block_comment(bytes, j);
                            continue;
                        }
                        if cb == b'"' {
                            j = skip_string(bytes, j);
                            continue;
                        }
                        if cb == b'{' {
                            bdepth += 1;
                        } else if cb == b'}' {
                            bdepth -= 1;
                        }
                        j += 1;
                    }
                    expect_contract_brace = false;
                    cur = j;
                    continue;
                }
                brace_open = Some(cur);
                break;
            } else if b == b';' && paren_depth == 0 {
                cur += 1;
                break;
            }
            cur += 1;
        }

        let item_end = if let Some(open) = brace_open {
            let mut j = open + 1;
            let mut depth = 1usize;
            while j < len && depth > 0 {
                let b = bytes[j];
                if b == b'/' && bytes.get(j + 1) == Some(&b'/') {
                    while j < len && bytes[j] != b'\n' {
                        j += 1;
                    }
                    continue;
                }
                if b == b'/' && bytes.get(j + 1) == Some(&b'*') {
                    j = skip_block_comment(bytes, j);
                    continue;
                }
                if b == b'"' {
                    j = skip_string(bytes, j);
                    continue;
                }
                if b == b'{' {
                    depth += 1;
                } else if b == b'}' {
                    depth -= 1;
                }
                j += 1;
            }
            j
        } else {
            cur
        };

        let header = match brace_open {
            Some(open) => &src[item_start..open],
            None => &src[item_start..item_end],
        };
        let is_generic = match kind {
            TopKind::Fn => has_generic_angle,
            TopKind::Impl => {
                let after_impl = skip_ws_and_comments(bytes, after_kw);
                bytes.get(after_impl) == Some(&b'<')
            }
            _ => has_generic_angle,
        };

        out.push(TopItemSpan {
            kind,
            name: if kind == TopKind::Impl { "" } else { item_name },
            is_pub,
            is_generic,
            header,
            full: &src[item_start..item_end],
        });
        i = item_end;
    }
    out
}

fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    while i < len {
        let b = bytes[i];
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
            i = skip_block_comment(bytes, i);
            continue;
        }
        break;
    }
    i
}

fn skip_block_comment(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
    i += 2;
    let mut depth = 1usize;
    while i < len && depth > 0 {
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
        } else {
            i += 1;
        }
    }
    i
}

fn skip_string(bytes: &[u8], mut i: usize) -> usize {
    let len = bytes.len();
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
    i
}

fn read_word(src: &str, start: usize) -> (&str, usize) {
    let bytes = src.as_bytes();
    if start >= bytes.len() || !(bytes[start].is_ascii_alphabetic() || bytes[start] == b'_') {
        return ("", start);
    }
    let mut end = start + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    (&src[start..end], end)
}
