//! Phase 3c: Multi-file modules, visibility enforcement, cycle detection,
//! `blazar.toml` / `blazar.lock` reproducible resolution, and cross-module
//! differential execution (debug + `-O`).

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

fn rustc() -> std::ffi::OsString {
    std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into())
}

fn build_and_run(dir: &Path, rust: &str, optimized: bool) -> String {
    let tag = if optimized { "opt" } else { "dbg" };
    let src = dir.join(format!("{tag}.rs"));
    let bin = dir.join(format!("{tag}-bin"));
    fs::write(&src, rust).unwrap();
    let mut cmd = Command::new(rustc());
    cmd.current_dir(dir);
    if optimized {
        cmd.arg("-O");
    }
    let build = cmd
        .args(["--edition=2024", "-Funsafe-code", "-Dwarnings"])
        .arg(&src)
        .arg("-o")
        .arg(&bin)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "rustc ({tag}) failed:\n{}\n--- source ---\n{rust}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = Command::new(&bin).output().unwrap();
    assert!(
        run.status.success(),
        "binary ({tag}) failed: {:?}\n{}",
        run.status,
        String::from_utf8_lossy(&run.stderr)
    );
    String::from_utf8(run.stdout).unwrap()
}

fn differential(rust: &str) -> String {
    let dir = std::env::temp_dir().join(format!(
        "blazar-mod-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir(&dir).unwrap();
    let debug = std::panic::catch_unwind(|| build_and_run(&dir, rust, false));
    let opt = std::panic::catch_unwind(|| build_and_run(&dir, rust, true));
    fs::remove_dir_all(&dir).unwrap();
    let unwrap =
        |r: std::thread::Result<String>| r.unwrap_or_else(|e| std::panic::resume_unwind(e));
    let (debug, opt) = (unwrap(debug), unwrap(opt));
    assert_eq!(debug, opt, "debug and -O stdout diverge");
    debug
}

fn make_files(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn rejects_mods(root: &str, pairs: &[(&str, &str)], code: &str) {
    let files = make_files(pairs);
    let e = blazar::compile_modules(root, &files).expect_err("expected module error");
    assert_eq!(e.code, code, "{e:?}");
}

fn temp_project_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "blazar-proj-{tag}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

// ------------------------------------------------- 1. Multi-File Build & Parity

#[test]
fn multi_file_cross_module_generics_reexports_and_super() {
    let files = make_files(&[
        (
            "main.blz",
            r#"
mod traits;
pub mod data;
mod algo;

use data::Boxed;
use algo::total as sum_boxed;

pub fn entry() -> u64 {
    let b = Boxed { value: 21 };
    return sum_boxed(b);
}
"#,
        ),
        (
            "traits.blz",
            r#"
pub trait Value {
    fn get(&self) -> u64;
}

impl Value for u64 {
    fn get(&self) -> u64 { return self; }
}
"#,
        ),
        (
            "data.blz",
            r#"
use super::traits::Value;

pub struct Boxed<T> {
    pub value: T,
}

impl<T: Value> Value for Boxed<T> {
    fn get(&self) -> u64 { return self.value.get() * 2; }
}
"#,
        ),
        (
            "algo.blz",
            r#"
use crate::traits::Value;

pub fn total<T: Value>(item: T) -> u64 {
    return item.get();
}
"#,
        ),
    ]);

    let rust1 = blazar::compile_modules("main.blz", &files).unwrap();
    let rust2 = blazar::compile_modules("main.blz", &files).unwrap();
    // Deterministic / bit-for-bit reproducible emission
    assert_eq!(rust1, rust2, "multi-file emission must be deterministic");
    assert!(rust1.starts_with("#![forbid(unsafe_code)]"));

    let out = differential(&format!(
        "{rust1}\nfn main() {{ println!(\"{{}}\", entry()); }}\n"
    ));
    assert_eq!(out, "42\n");
}

#[test]
fn disk_manifest_project_and_cli_work_differentially() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/project/blazar.toml");
    let resolved = blazar::resolve_manifest(&manifest).unwrap();
    assert_eq!(resolved.root_package, "demo_app");
    assert!(resolved.packages.contains_key("demo_app"));
    assert!(resolved.packages.contains_key("dep_pkg"));

    let rust = blazar::compile_project(&manifest).unwrap();
    let out = differential(&format!(
        "{rust}\nfn main() {{ println!(\"{{:?}}\", run_project_demo()); }}\n"
    ));
    assert_eq!(out, "(30, 30, 15)\n");

    // Verify CLI `check-project` and `emit-project`
    let bin = env!("CARGO_BIN_EXE_blazar");
    let chk = Command::new(bin)
        .args(["check-project", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        chk.status.success(),
        "check-project failed: {}",
        String::from_utf8_lossy(&chk.stderr)
    );
    let em = Command::new(bin)
        .args(["emit-project", manifest.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(em.status.success());
    assert_eq!(String::from_utf8(em.stdout).unwrap(), rust);
}

// ------------------------------------------------- 2. Reproducible Lockfile Verification

#[test]
fn lockfile_generation_and_tamper_detection() {
    let dir = temp_project_dir("lock");
    let dep_dir = dir.join("dep");
    let app_dir = dir.join("app");
    fs::create_dir_all(&dep_dir).unwrap();
    fs::create_dir_all(&app_dir).unwrap();

    fs::write(
        dep_dir.join("blazar.toml"),
        "[package]\nname = \"dep\"\nversion = \"1.0.0\"\nentry = \"lib.blz\"\n",
    )
    .unwrap();
    fs::write(
        dep_dir.join("lib.blz"),
        "pub fn seven() -> u64 { return 7; }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("blazar.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n\n[dependencies]\ndep = { path = \"../dep\", version = \"1.0.0\" }\n",
    )
    .unwrap();
    fs::write(
        app_dir.join("main.blz"),
        "use dep::seven;\npub fn answer() -> u64 { return seven() * 6; }\n",
    )
    .unwrap();

    let manifest = app_dir.join("blazar.toml");
    let lock1 = blazar::generate_lockfile(&manifest).unwrap();
    let lock2 = blazar::generate_lockfile(&manifest).unwrap();
    assert_eq!(lock1, lock2, "lockfile generation must be deterministic");

    // Write valid lockfile -> passes
    fs::write(app_dir.join("blazar.lock"), &lock1).unwrap();
    let rust = blazar::compile_project(&manifest).unwrap();
    let out = differential(&format!(
        "{rust}\nfn main() {{ println!(\"{{}}\", answer()); }}\n"
    ));
    assert_eq!(out, "42\n");

    // Tamper with dependency source without updating blazar.lock -> E-DEP-001!
    fs::write(
        dep_dir.join("lib.blz"),
        "pub fn seven() -> u64 { return 8; }\n",
    )
    .unwrap();
    let err = blazar::compile_project(&manifest).expect_err("expected lockfile mismatch");
    assert_eq!(err.code, "E-DEP-001", "{err:?}");

    fs::remove_dir_all(&dir).unwrap();
}

// ------------------------------------------------- 3. Cycle Detection (E-CYCLE-001)

#[test]
fn rejects_module_and_package_cycles() {
    // 2-node module cycle
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod a;\nmod b;\nuse a::fa;\npub fn m() -> u64 { return fa(); }\n",
            ),
            (
                "a.blz",
                "use super::b::fb;\npub fn fa() -> u64 { return fb(); }\n",
            ),
            (
                "b.blz",
                "use super::a::fa;\npub fn fb() -> u64 { return fa(); }\n",
            ),
        ],
        "E-CYCLE-001",
    );

    // 3-node module cycle
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod a;\nmod b;\nmod c;\nuse a::fa;\npub fn m() -> u64 { return fa(); }\n",
            ),
            (
                "a.blz",
                "use crate::b::fb;\npub fn fa() -> u64 { return fb(); }\n",
            ),
            (
                "b.blz",
                "use crate::c::fc;\npub fn fb() -> u64 { return fc(); }\n",
            ),
            (
                "c.blz",
                "use crate::a::fa;\npub fn fc() -> u64 { return fa(); }\n",
            ),
        ],
        "E-CYCLE-001",
    );

    // Circular package dependency in blazar.toml
    let dir = temp_project_dir("pkgcycle");
    let p1 = dir.join("p1");
    let p2 = dir.join("p2");
    fs::create_dir_all(&p1).unwrap();
    fs::create_dir_all(&p2).unwrap();
    fs::write(
        p1.join("blazar.toml"),
        "[package]\nname = \"p1\"\nversion = \"0.1.0\"\nentry = \"lib.blz\"\n[dependencies]\np2 = { path = \"../p2\" }\n",
    )
    .unwrap();
    fs::write(p1.join("lib.blz"), "pub fn a() -> u64 { return 1; }\n").unwrap();
    fs::write(
        p2.join("blazar.toml"),
        "[package]\nname = \"p2\"\nversion = \"0.1.0\"\nentry = \"lib.blz\"\n[dependencies]\np1 = { path = \"../p1\" }\n",
    )
    .unwrap();
    fs::write(p2.join("lib.blz"), "pub fn b() -> u64 { return 2; }\n").unwrap();

    let err = blazar::resolve_manifest(&p1.join("blazar.toml")).expect_err("expected pkg cycle");
    assert_eq!(err.code, "E-CYCLE-001", "{err:?}");
    fs::remove_dir_all(&dir).unwrap();
}

// ------------------------------------------------- 4. Visibility & Path Errors

#[test]
fn rejects_visibility_violations() {
    // Private function import -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\nuse m::secret;\npub fn f() -> u64 { return secret(); }\n",
            ),
            ("m.blz", "fn secret() -> u64 { return 1; }\n"),
        ],
        "E-VIS-001",
    );

    // Private nested module traversal -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod outer;\nuse outer::inner::f;\npub fn go() -> u64 { return f(); }\n",
            ),
            ("outer/mod.blz", "mod inner;\n"),
            ("outer/inner.blz", "pub fn f() -> u64 { return 1; }\n"),
        ],
        "E-VIS-001",
    );

    // Private struct field construction from another module -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\nuse m::Secret;\npub fn bad() -> u64 { let _s = Secret { hidden: 1 }; return 0; }\n",
            ),
            ("m.blz", "pub struct Secret { hidden: u64 }\n"),
        ],
        "E-VIS-001",
    );

    // Private struct field read from another module -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\nuse m::Secret;\npub fn bad(s: Secret) -> u64 { return s.hidden; }\n",
            ),
            ("m.blz", "pub struct Secret { hidden: u64 }\n"),
        ],
        "E-VIS-001",
    );
}

#[test]
fn rejects_missing_ambiguous_super_and_duplicate_imports() {
    // Missing module file -> E-MOD-001
    rejects_mods("main.blz", &[("main.blz", "mod missing;\n")], "E-MOD-001");

    // Ambiguous foo.blz + foo/mod.blz -> E-MOD-001
    rejects_mods(
        "main.blz",
        &[
            ("main.blz", "mod foo;\n"),
            ("foo.blz", "pub fn a() -> u64 { return 1; }\n"),
            ("foo/mod.blz", "pub fn b() -> u64 { return 2; }\n"),
        ],
        "E-MOD-001",
    );

    // `super::` escaping crate root -> E-MOD-002
    rejects_mods(
        "main.blz",
        &[(
            "main.blz",
            "use super::anything;\npub fn f() -> u64 { return 0; }\n",
        )],
        "E-MOD-002",
    );

    // Duplicate import binding -> E-MOD-003
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod a;\nmod b;\nuse a::x;\nuse b::x;\npub fn f() -> u64 { return x(); }\n",
            ),
            ("a.blz", "pub fn x() -> u64 { return 1; }\n"),
            ("b.blz", "pub fn x() -> u64 { return 2; }\n"),
        ],
        "E-MOD-003",
    );
}

// ------------------------------------------------- 5. Council Hardening Regressions

#[test]
fn council_inferred_private_field_pub_use_launder_and_mangled_bypass_rejected() {
    // 1. Accessing private field through inferred return value (`make().hidden`) -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\nuse m::make;\npub fn bad() -> u64 {\n    let s = make();\n    return s.hidden;\n}\n",
            ),
            (
                "m.blz",
                "pub struct Secret { hidden: u64 }\npub fn make() -> Secret { return Secret { hidden: 7 }; }\n",
            ),
        ],
        "E-VIS-001",
    );

    // 2. `pub use` laundering a private item in the same module -> E-VIS-001
    rejects_mods(
        "main.blz",
        &[(
            "main.blz",
            "pub use crate::secret as exposed;\nfn secret() -> u64 { return 1; }\n",
        )],
        "E-VIS-001",
    );

    // 3. Direct reference to reserved internal prefix `blzm0_secret` -> E-MOD-001
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\npub fn bad() -> u64 { return blzm1_secret(); }\n",
            ),
            ("m.blz", "fn secret() -> u64 { return 1; }\n"),
        ],
        "E-MOD-001",
    );

    // 4. Child module calling root private function without importing -> E-TYPE (isolated!)
    rejects_mods(
        "main.blz",
        &[
            (
                "main.blz",
                "mod m;\nuse m::f;\nfn root_secret() -> u64 { return 1; }\npub fn go() -> u64 { return f(); }\n",
            ),
            ("m.blz", "pub fn f() -> u64 { return root_secret(); }\n"),
        ],
        "E-TYPE",
    );
}

#[test]
fn council_hygienic_field_and_range_rewriting() {
    // Module fn `count` shares name with struct field `count` AND range upper bound `0..count()`!
    let files = make_files(&[
        (
            "main.blz",
            r#"
mod m;
use m::{count, BoxCount};

pub fn run_hygiene() -> u64 {
    let b = BoxCount { count: 10 };
    let mut sum: u64 = b.count;
    for i in 0..count() {
        sum += i;
    }
    return sum;
}
"#,
        ),
        (
            "m.blz",
            r#"
pub struct BoxCount {
    pub count: u64,
}

pub fn count() -> u64 {
    return 4;
}
"#,
        ),
    ]);
    let rust = blazar::compile_modules("main.blz", &files).unwrap();
    let out = differential(&format!(
        "{rust}\nfn main() {{ println!(\"{{}}\", run_hygiene()); }}\n"
    ));
    assert_eq!(out, "16\n");
}

#[test]
fn council_manifest_tamper_stale_lock_and_same_name_pkg_conflict() {
    let dir = temp_project_dir("council_deps");
    let d1 = dir.join("d1");
    let d2 = dir.join("d2");
    let app = dir.join("app");
    fs::create_dir_all(&d1).unwrap();
    fs::create_dir_all(&d2).unwrap();
    fs::create_dir_all(&app).unwrap();

    fs::write(
        d1.join("blazar.toml"),
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nentry = \"a.blz\"\n",
    )
    .unwrap();
    fs::write(d1.join("a.blz"), "pub fn f() -> u64 { return 1; }\n").unwrap();
    fs::write(d1.join("b.blz"), "pub fn f() -> u64 { return 2; }\n").unwrap();
    fs::write(
        d2.join("blazar.toml"),
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nentry = \"a.blz\"\n",
    )
    .unwrap();
    fs::write(d2.join("a.blz"), "pub fn f() -> u64 { return 9; }\n").unwrap();

    // 1. Conflicting package name from two different paths -> E-DEP-001
    fs::write(
        app.join("blazar.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n[dependencies]\nu1 = { path = \"../d1\" }\nu2 = { path = \"../d2\" }\n",
    ).unwrap();
    fs::write(
        app.join("main.blz"),
        "use u1::f;\npub fn m() -> u64 { return f(); }\n",
    )
    .unwrap();
    let err =
        blazar::resolve_manifest(&app.join("blazar.toml")).expect_err("expected pkg name conflict");
    assert_eq!(err.code, "E-DEP-001", "{err:?}");

    // 2. Single dep + lockfile -> changing `entry` in dep manifest invalidates lockfile!
    fs::write(
        app.join("blazar.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n[dependencies]\nu1 = { path = \"../d1\" }\n",
    ).unwrap();
    let lock = blazar::generate_lockfile(&app.join("blazar.toml")).unwrap();
    fs::write(app.join("blazar.lock"), &lock).unwrap();
    blazar::resolve_manifest(&app.join("blazar.toml")).unwrap();

    // Flip entry from a.blz to b.blz without touching .blz contents -> E-DEP-001
    fs::write(
        d1.join("blazar.toml"),
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nentry = \"b.blz\"\n",
    )
    .unwrap();
    let err2 = blazar::resolve_manifest(&app.join("blazar.toml"))
        .expect_err("expected manifest tamper error");
    assert_eq!(err2.code, "E-DEP-001", "{err2:?}");

    // 3. Stale extra package in blazar.lock -> E-DEP-001
    fs::write(
        d1.join("blazar.toml"),
        "[package]\nname = \"util\"\nversion = \"0.1.0\"\nentry = \"a.blz\"\n",
    )
    .unwrap();
    let stale_lock = format!(
        "{lock}\n[[package]]\nname = \"ghost\"\nversion = \"0.1.0\"\nchecksum = \"fnv1a64:0000000000000000\"\n"
    );
    fs::write(app.join("blazar.lock"), &stale_lock).unwrap();
    let err3 =
        blazar::resolve_manifest(&app.join("blazar.toml")).expect_err("expected stale lock error");
    assert_eq!(err3.code, "E-DEP-001", "{err3:?}");

    fs::remove_dir_all(&dir).unwrap();
}
