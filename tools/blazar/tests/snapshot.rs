use blazar::compile;
use std::{fs, process::Command};

#[test]
fn only_closed_values_and_unique_names() {
    for ty in [
        "CancellationToken",
        "StreamGuard",
        "SessionId",
        "Cell",
        "Config",
        "Other",
        "&String",
        "Option<u64>",
    ] {
        assert_eq!(
            compile(&format!("snapshot Config {{ value: {ty} }}"))
                .unwrap_err()
                .code,
            "E-TYPE",
            "{ty}"
        );
    }
    for bad in [
        "snapshot S {}",
        "snapshot S { value: u32, value: String }",
        "snapshot S { a: u32 } snapshot SSnapshot { b: bool }",
        "snapshot S { a: bool } struct SSnapshot { region data { b: bool } }",
        "snapshot S { a: bool } snapshot S { b: u64 }",
        "snapshot BridgeSettings { model: String }",
    ] {
        assert_eq!(compile(bad).unwrap_err().code, "E-TYPE", "{bad}");
    }
    assert!(compile("struct State { region data { snapshot: bool } }").is_ok());
}

#[test]
fn emitted_snapshot_detaches_only_for_live_readers() {
    let source = "snapshot Config { text: String, muted: bool, n: u64, level: u32 }";
    let dir = std::env::temp_dir().join(format!("blazar-snapshot-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("generated.rs"), compile(source).unwrap()).unwrap();
    let build = |body: &str| {
        fs::write(
            dir.join("main.rs"),
            format!(
                r#"
#![forbid(unsafe_code)]
mod generated;
use generated::{{Config,ConfigSnapshot}};
fn main() {{
    let mut current = ConfigSnapshot::from(Config {{
        text:"old".into(), muted:false, n:0, level:1
    }});
    {body}
}}
"#
            ),
        )
        .unwrap();
        Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .current_dir(&dir)
            .args([
                "--edition=2024",
                "-Dwarnings",
                "-Funsafe-code",
                "main.rs",
                "-o",
                "check",
            ])
            .output()
            .unwrap()
    };
    let good = build(
        r#"
        let first = current.clone();
        assert!(std::ptr::eq(&*first, &*current));
        let reader = std::thread::spawn(move || {
            assert_eq!(first.text, "old");
            first
        });
        current.edit().text.push_str("-new");
        let first = reader.join().unwrap();
        assert_eq!(first.text, "old");
        assert_eq!(current.text, "old-new");
        assert!(!std::ptr::eq(&*first, &*current));
        let addr = std::ptr::from_ref(&*current);
        current.edit().n = 2;
        assert_eq!(addr, std::ptr::from_ref(&*current));
        let mut other = current.clone();
        other.edit().muted = true;
        assert!(!current.muted && other.muted && other.n == 2);
        let mut plain = (*current).clone();
        plain.text.clear();
        assert_eq!(current.text, "old-new");
    "#,
    );
    assert!(
        good.status.success(),
        "{}",
        String::from_utf8_lossy(&good.stderr)
    );
    assert!(Command::new(dir.join("check")).status().unwrap().success());
    let bad = build("current.edit().n = 1; current.n = 2;");
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("E0594"));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn cannot_shadow_arena_prelude() {
    for name in ["str", "Into"] {
        let source = format!(
            "snapshot {name} {{ x: u32 }}\n{}",
            include_str!("../examples/arena.blz")
        );
        assert_eq!(compile(&source).unwrap_err().code, "E-TYPE");
    }
}
