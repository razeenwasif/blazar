use blazar::compile;
use std::{fs, process::Command};

#[test]
fn contextual_modifier_and_eligibility() {
    let old = compile("snapshot fields { fields: bool }").unwrap();
    assert!(old.contains("pub fn edit(&mut self)"));
    for source in [
        "snapshot fields S {}",
        "snapshot fields S { a: String, a: u32 }",
        "snapshot fields S { a: CancellationToken }",
        "snapshot fields S { a: &String }",
        "snapshot fields S { a: bool } snapshot SSnapshot { b: bool }",
    ] {
        assert_eq!(compile(source).unwrap_err().code, "E-TYPE");
    }
}

#[test]
fn detach_only_the_edited_field() {
    let source = r#"
        snapshot fields Config { model: String, muted: bool, backup: String, strings: u64 }
        snapshot fields Flags { flags: bool, count: u32 }
        snapshot fields Labels { edit_text: String, get_text: String }
    "#;
    exercise("fields", compile(source).unwrap());
}

#[test]
fn adaptive_overrides_survive_clones_and_reader_drop() {
    let generated = [
        "snapshot Config { model: String, muted: bool, backup: String, strings: u64 }",
        "snapshot Flags { flags: bool, count: u32 }",
        "snapshot Labels { edit_text: String, get_text: String }",
    ]
    .map(|source| {
        let name = source.split_whitespace().nth(1).unwrap();
        let code =
            blazar::compile_guided(source, blazar::TokenBinding::Fixture, "adaptive").unwrap();
        format!(
            "mod {module} {{\n{code}\n}}\npub use {module}::{{{name},{name}Snapshot}};",
            module = name.to_lowercase()
        )
    })
    .join("\n");
    exercise("adaptive", generated);
}

fn exercise(layout: &str, generated: String) {
    let dir = std::env::temp_dir().join(format!("blazar-{layout}-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("generated.rs"), generated).unwrap();
    fs::write(
        dir.join("main.rs"),
        r#"
#![forbid(unsafe_code)]
mod generated;
use generated::*;
fn main() {
    let mut live = ConfigSnapshot::from(Config {
        model: "first".into(), muted: false, backup: "second".into(), strings: 42
    });
    let initial = live.get_model().as_ptr();
    live.edit_model().make_ascii_lowercase();
    assert_eq!(initial, live.get_model().as_ptr());
    let old = live.clone();
    *live.edit_muted() = true;
    *live.edit_strings() += 1;
    assert!(!old.get_muted() && live.get_muted());
    assert_eq!((old.get_strings(), live.get_strings()), (42, 43));
    assert!(std::ptr::eq(old.get_model(), live.get_model()));
    assert!(std::ptr::eq(old.get_backup(), live.get_backup()));
    live.edit_model().make_ascii_uppercase();
    assert_eq!(live.get_model(), "FIRST");
    assert_eq!(old.get_model(), "first");
    assert!(std::ptr::eq(old.get_backup(), live.get_backup()));
    let unique = live.get_model().as_ptr();
    live.edit_model().make_ascii_lowercase();
    assert_eq!(unique, live.get_model().as_ptr());
    // The table is now unique but the untouched string is still shared.
    live.edit_backup().clear();
    assert_eq!(old.get_backup(), "second");
    assert!(live.get_backup().is_empty());
    let mut worker = old.clone();
    let worker = std::thread::spawn(move || {
        worker.edit_model().push('!');
        worker
    }).join().unwrap();
    assert_eq!(worker.get_model(), "first!");
    assert_eq!(old.get_model(), "first");
    drop(worker);
    drop(old);
    let mut branch = live.clone();
    branch.edit_model().push('!');
    *branch.edit_muted() = false;
    assert_eq!(live.get_model(), "first");
    assert!(live.get_muted());
    assert_eq!(branch.get_model(), "first!");
    assert!(!branch.get_muted());
    #[cfg(adaptive)]
    assert!(!live.compact());
    drop(branch);
    #[cfg(adaptive)]
    {
        assert!(live.compact() && live.compact());
        assert_eq!(unique, live.get_model().as_ptr());
        assert_eq!(live.get_model(), "first");
        assert!(live.get_backup().is_empty() && live.get_muted());
        assert_eq!(live.get_strings(), 43);
        let reader = live.clone();
        live.edit_model().push('!');
        assert_eq!(reader.get_model(), "first");
        drop(reader);
        assert!(live.compact());
    }
    *live.edit_muted() = false;
    live.edit_model().clear();
    assert!(!live.get_muted() && live.get_model().is_empty());
    assert!(!format!("{live:?}").contains("first"));
    let mut flags = FlagsSnapshot::from(Flags { flags: true, count: 0 });
    let other = flags.clone();
    *flags.edit_count() += 1;
    assert_eq!(other.get_count(), 0);
    #[cfg(adaptive)]
    {
        assert!(!flags.compact());
        drop(other);
        assert!(flags.compact());
        assert_eq!(flags.get_count(), 1);
    }
    let mut labels = LabelsSnapshot::from(Labels { edit_text: "a".into(), get_text: "b".into() });
    labels.edit_get_text().push('c');
    assert_eq!(labels.get_get_text(), "bc");
    assert_eq!(labels.get_edit_text(), "a");
}
"#,
    )
    .unwrap();
    let result = Command::new(std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .current_dir(&dir)
        .args([
            "--cfg",
            layout,
            "--edition=2024",
            "-Dwarnings",
            "-Funsafe-code",
            "main.rs",
            "-o",
            "check",
        ])
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(Command::new(dir.join("check")).status().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}
