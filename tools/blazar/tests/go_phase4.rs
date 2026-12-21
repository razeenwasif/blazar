use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

fn blazar_bin() -> &'static str {
    env!("CARGO_BIN_EXE_blazar")
}

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn waitgroup_atomic_and_std_sync_differential() {
    let example = manifest_dir().join("examples/go_phase4.blz");
    for mode in ["--fast", "--compiled"] {
        let out = Command::new(blazar_bin())
            .args(["test", mode])
            .arg(&example)
            .output()
            .expect("invoke blazar test");
        assert!(
            out.status.success(),
            "blazar test {mode} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains("waitgroup and atomic operations"),
            "missing test output in {mode}: {stdout}"
        );
    }
}

#[test]
fn std_cli_flags_identical_in_fast_and_compiled() {
    let dir = temp_dir("blz_cli_parity");
    let src = r#"use std::cli;

pub fn main() {
    let all: Vec<String> = cli::args();
    println(all.len());
    let first: String = match cli::arg(0) {
        Some(v) => v,
        None => String::from("none"),
    };
    println(first);
    let port: String = cli::flag_or("port", "3000");
    let host: String = match cli::flag("host") {
        Some(v) => v,
        None => String::from("missing"),
    };
    let missing: String = cli::flag_or("missing", "fallback");
    println(port);
    println(host);
    println(missing);
    println(cli::has_flag("verbose"));
    println(cli::has_flag("quiet"));
}
"#;
    let file = dir.join("cli_test.blz");
    fs::write(&file, src).unwrap();

    let mut outputs = Vec::new();
    for mode in ["--fast", "--compiled"] {
        let out = Command::new(blazar_bin())
            .args(["run", mode])
            .arg(&file)
            .args([
                "--",
                "--port=8080",
                "--host",
                "localhost",
                "--verbose",
                "hello",
            ])
            .output()
            .expect("invoke blazar run");
        assert!(
            out.status.success(),
            "blazar run {mode} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        outputs.push(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    assert_eq!(
        outputs[0], outputs[1],
        "--fast and --compiled CLI output diverged"
    );
    assert_eq!(
        outputs[0],
        "5\n\"--port=8080\"\n\"8080\"\n\"localhost\"\n\"fallback\"\ntrue\nfalse\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bench_command_compiled_fast_and_json() {
    let example = manifest_dir().join("examples/go_phase4.blz");

    let out_compiled = Command::new(blazar_bin())
        .args(["bench", "--compiled", "--iters", "200", "--json"])
        .arg(&example)
        .output()
        .expect("invoke blazar bench --compiled");
    assert!(
        out_compiled.status.success(),
        "bench --compiled failed:\nstderr: {}",
        String::from_utf8_lossy(&out_compiled.stderr)
    );
    let json = String::from_utf8_lossy(&out_compiled.stdout);
    assert!(json.contains("\"mode\":\"compiled\""), "bad json: {json}");
    assert!(
        json.contains("\"name\":\"atomic increment\""),
        "missing atomic bench: {json}"
    );
    assert!(
        json.contains("\"name\":\"sum loop 200\""),
        "missing sum bench: {json}"
    );
    assert!(
        json.contains("\"iters\":200"),
        "missing fixed iters: {json}"
    );

    let out_fast = Command::new(blazar_bin())
        .args(["bench", "--fast", "--iters", "10", "--filter", "atomic"])
        .arg(&example)
        .output()
        .expect("invoke blazar bench --fast");
    assert!(
        out_fast.status.success(),
        "bench --fast failed:\nstderr: {}",
        String::from_utf8_lossy(&out_fast.stderr)
    );
    let fast_out = String::from_utf8_lossy(&out_fast.stdout);
    assert!(
        fast_out.contains("atomic increment"),
        "missing filtered bench: {fast_out}"
    );
    assert!(
        !fast_out.contains("sum loop 200"),
        "filter did not exclude other bench: {fast_out}"
    );
    assert!(
        fast_out.contains("1 benchmark(s) ran (fast)"),
        "bad summary: {fast_out}"
    );
}

#[test]
fn mod_tidy_syncs_lockfile_and_flags_unused_dependencies() {
    let root = temp_dir("blz_mod_tidy");
    let used_pkg = root.join("used_lib");
    let unused_pkg = root.join("unused_lib");
    let app_pkg = root.join("app");
    fs::create_dir_all(&used_pkg).unwrap();
    fs::create_dir_all(&unused_pkg).unwrap();
    fs::create_dir_all(&app_pkg).unwrap();

    fs::write(
        used_pkg.join("blazar.toml"),
        "[package]\nname = \"used_lib\"\nversion = \"0.1.0\"\nentry = \"lib.blz\"\n",
    )
    .unwrap();
    fs::write(
        used_pkg.join("lib.blz"),
        "pub fn answer() -> u64 { return 42; }\n",
    )
    .unwrap();

    fs::write(
        unused_pkg.join("blazar.toml"),
        "[package]\nname = \"unused_lib\"\nversion = \"0.1.0\"\nentry = \"lib.blz\"\n",
    )
    .unwrap();
    fs::write(
        unused_pkg.join("lib.blz"),
        "pub fn noop() -> u64 { return 0; }\n",
    )
    .unwrap();

    fs::write(
        app_pkg.join("blazar.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n\n[dependencies]\nused_lib = { path = \"../used_lib\" }\nunused_lib = { path = \"../unused_lib\" }\n",
    )
    .unwrap();
    fs::write(
        app_pkg.join("main.blz"),
        "use used_lib::answer;\npub fn main() -> u64 { return answer(); }\n",
    )
    .unwrap();

    let check_missing = Command::new(blazar_bin())
        .args(["mod", "tidy", "--check"])
        .arg(&app_pkg)
        .output()
        .expect("mod tidy --check");
    assert!(
        !check_missing.status.success(),
        "expected --check to fail before lockfile exists"
    );
    let stderr1 = String::from_utf8_lossy(&check_missing.stderr);
    assert!(
        stderr1.contains("unused_lib"),
        "expected unused dep warning: {stderr1}"
    );

    let tidy_run = Command::new(blazar_bin())
        .args(["mod", "tidy"])
        .arg(&app_pkg)
        .output()
        .expect("mod tidy");
    assert!(
        tidy_run.status.success(),
        "mod tidy failed: {}",
        String::from_utf8_lossy(&tidy_run.stderr)
    );
    assert!(app_pkg.join("blazar.lock").is_file());
    let stdout2 = String::from_utf8_lossy(&tidy_run.stdout);
    assert!(
        stdout2.contains("updated") && stdout2.contains("1 unused dep(s)"),
        "bad output: {stdout2}"
    );

    let check_ok = Command::new(blazar_bin())
        .args(["mod", "tidy", "--check"])
        .arg(&app_pkg)
        .output()
        .expect("mod tidy --check after sync");
    assert!(
        check_ok.status.success(),
        "mod tidy --check should pass after sync: {}",
        String::from_utf8_lossy(&check_ok.stderr)
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn zero_overhead_for_existing_production_engines() {
    let mut policy_path = manifest_dir().join("examples/baryon_policy/blazar.toml");
    if !policy_path.exists() {
        policy_path = manifest_dir().join("examples/project/blazar.toml");
    }
    let emitted = blazar::compile_project(&policy_path).expect("compile policy/project");
    assert!(
        !emitted.contains("__BlzWaitGroup"),
        "unexpected WaitGroup runtime in policy"
    );
    assert!(
        !emitted.contains("__BlzAtomicU64"),
        "unexpected AtomicU64 runtime in policy"
    );
    assert!(
        !emitted.contains("__blz_std_cli"),
        "unexpected std::cli runtime in policy"
    );
    assert!(
        !emitted.contains("__blz_std_sync"),
        "unexpected std::sync runtime in policy"
    );
}

#[test]
fn doc_and_lsp_cover_phase4_apis() {
    for mod_arg in ["std::cli", "std::sync"] {
        let out = Command::new(blazar_bin())
            .args(["doc", mod_arg])
            .output()
            .expect("invoke blazar doc");
        assert!(out.status.success(), "blazar doc {mod_arg} failed");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            stdout.contains(mod_arg),
            "doc missing module header: {stdout}"
        );
    }

    let src = "use std::cli;\nuse std::sync;\npub fn f() {\n    let wg: WaitGroup = WaitGroup::new();\n    let ctr: AtomicU64 = AtomicU64::new(0);\n    wg.\n    ctr.\n    cli::\n    sync::\n}\n";
    let empty = std::collections::HashMap::new();
    let p = Path::new("/tmp/phase4_lsp.blz");

    let wg_comps = blazar::symbols::completions_at(
        p,
        src,
        blazar::symbols::Position {
            line: 5,
            character: 7,
        },
        &empty,
    );
    assert!(
        wg_comps.iter().any(|c| c.label == "wait") && wg_comps.iter().any(|c| c.label == "done")
    );

    let ctr_comps = blazar::symbols::completions_at(
        p,
        src,
        blazar::symbols::Position {
            line: 6,
            character: 8,
        },
        &empty,
    );
    assert!(
        ctr_comps.iter().any(|c| c.label == "add") && ctr_comps.iter().any(|c| c.label == "cas")
    );

    let cli_comps = blazar::symbols::completions_at(
        p,
        src,
        blazar::symbols::Position {
            line: 7,
            character: 9,
        },
        &empty,
    );
    assert!(cli_comps.iter().any(|c| c.label == "flag_or"));

    let sync_comps = blazar::symbols::completions_at(
        p,
        src,
        blazar::symbols::Position {
            line: 8,
            character: 10,
        },
        &empty,
    );
    assert!(
        sync_comps
            .iter()
            .any(|c| c.label == "available_parallelism")
    );
}
