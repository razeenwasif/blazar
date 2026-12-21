#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blazar_p3_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn manifest_version_edition_and_core_profile_enforcement() {
    let d1 = temp_dir("compat_ver");
    std::fs::write(
        d1.join("blazar.toml"),
        "[package]\nname = \"v\"\nversion = \"0.1.0\"\nblazar = \"9.0\"\nentry = \"main.blz\"\n",
    )
    .unwrap();
    std::fs::write(d1.join("main.blz"), "pub fn main() {}\n").unwrap();
    assert_eq!(
        blazar::compile_project(&d1.join("blazar.toml"))
            .unwrap_err()
            .code,
        "E-COMPAT-001"
    );
    let _ = std::fs::remove_dir_all(&d1);

    let d2 = temp_dir("compat_ed");
    std::fs::write(
        d2.join("blazar.toml"),
        "[package]\nname = \"e\"\nversion = \"0.1.0\"\nedition = \"1999\"\nentry = \"main.blz\"\n",
    )
    .unwrap();
    std::fs::write(d2.join("main.blz"), "pub fn main() {}\n").unwrap();
    assert_eq!(
        blazar::compile_project(&d2.join("blazar.toml"))
            .unwrap_err()
            .code,
        "E-COMPAT-002"
    );
    let _ = std::fs::remove_dir_all(&d2);

    let d3 = temp_dir("compat_core");
    std::fs::write(d3.join("blazar.toml"), "[package]\nname = \"c\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n").unwrap();
    std::fs::write(d3.join("main.blz"), "snapshot Cfg { x: u64 }\n").unwrap();
    assert_eq!(
        blazar::compile_project(&d3.join("blazar.toml"))
            .unwrap_err()
            .code,
        "E-COMPAT-003"
    );

    std::fs::write(
        d3.join("blazar.toml"),
        "[package]\nname = \"c\"\nversion = \"0.1.0\"\nblazar = \"0.1\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\n[features]\nsnapshots = true\n",
    ).unwrap();
    assert!(blazar::resolve_manifest(&d3.join("blazar.toml")).is_ok());
    let _ = std::fs::remove_dir_all(&d3);
}

#[test]
fn blazar_fix_migrates_code_and_manifest_safely() {
    let dir = temp_dir("fix_cli");
    std::fs::write(
        dir.join("blazar.toml"),
        "[package]\nname = \"legacy_app\"\nversion = \"0.1.0\"\nentry = \"main.blz\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.blz"),
        "pub fn build(flag: bool) -> u64 {\n    let mut s = String::from(\"\");\n    let mut v: Vec<u64> = Vec::with_capacity(0);\n    let mut b = Bytes::with_capacity(0);\n    if flag == true {\n        s.push_str(\"ok\");\n        v.push(1);\n        b.extend_str(\"x\");\n    }\n    if flag == false {\n        return 0;\n    }\n    return v.len() + b.len();\n}\n",
    ).unwrap();

    let chk = Command::new(blazar_bin())
        .args(["fix", "--check", "--json"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!chk.status.success());
    let json_txt = String::from_utf8_lossy(&chk.stdout);
    for code in ["FIX-001", "FIX-002", "FIX-003", "FIX-004"] {
        assert!(json_txt.contains(code), "expected {code} in {json_txt}");
    }

    let apply = Command::new(blazar_bin())
        .arg("fix")
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        apply.status.success(),
        "fix stderr: {}",
        String::from_utf8_lossy(&apply.stderr)
    );

    let chk2 = Command::new(blazar_bin())
        .args(["fix", "--check"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        chk2.status.success(),
        "expected clean after fix: {}",
        String::from_utf8_lossy(&chk2.stderr)
    );

    let fixed_toml = std::fs::read_to_string(dir.join("blazar.toml")).unwrap();
    assert!(fixed_toml.contains("blazar = \"0.1\"") && fixed_toml.contains("edition = \"2026\""));

    let fixed_blz = std::fs::read_to_string(dir.join("main.blz")).unwrap();
    assert!(
        fixed_blz.contains("String::new()")
            && fixed_blz.contains("Vec::new()")
            && fixed_blz.contains("Bytes::new()")
    );
    assert!(fixed_blz.contains("if flag {") && fixed_blz.contains("if !flag {"));
    assert!(blazar::compile_project(&dir.join("blazar.toml")).is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn blazar_doc_and_version_work_for_std_and_user_files() {
    let ver = Command::new(blazar_bin()).arg("version").output().unwrap();
    assert!(ver.status.success());
    assert!(String::from_utf8_lossy(&ver.stdout).contains("edition 2026"));

    let ver_json = Command::new(blazar_bin())
        .args(["version", "--json"])
        .output()
        .unwrap();
    assert!(ver_json.status.success());
    let vj =
        blazar::json::parse(String::from_utf8_lossy(&ver_json.stdout).trim()).expect("valid json");
    assert_eq!(vj.get("edition").and_then(|v| v.as_str()), Some("2026"));

    let doc_std = Command::new(blazar_bin())
        .args(["doc", "std"])
        .output()
        .unwrap();
    assert!(doc_std.status.success());
    let std_txt = String::from_utf8_lossy(&doc_std.stdout);
    assert!(
        std_txt.contains("std::json")
            && std_txt.contains("std::http")
            && std_txt.contains("std::crypto")
    );

    let doc_http = Command::new(blazar_bin())
        .args(["doc", "--markdown", "std::http"])
        .output()
        .unwrap();
    assert!(doc_http.status.success());
    let http_md = String::from_utf8_lossy(&doc_http.stdout);
    assert!(http_md.contains("# std::http") && http_md.contains("serve_once"));

    let dir = temp_dir("doc_user");
    let f = dir.join("api.blz");
    std::fs::write(&f, "//! Demo service API.\n/// Compute double.\npub fn double(x: u64) -> u64 { return x * 2; }\n").unwrap();
    let doc_u = Command::new(blazar_bin())
        .args(["doc", "--json"])
        .arg(&f)
        .output()
        .unwrap();
    assert!(doc_u.status.success());
    let parsed =
        blazar::json::parse(String::from_utf8_lossy(&doc_u.stdout).trim()).expect("valid doc json");
    assert_eq!(
        parsed.get("summary").and_then(|v| v.as_str()),
        Some("Demo service API.")
    );
    let _ = std::fs::remove_dir_all(&dir);
}
