use std::{collections::BTreeSet, fs, process::Command};
const SKILL: &str = include_str!("../../../skills/blazar/SKILL.md");
const CLI: &str = include_str!("../src/main.rs");

#[test]
fn module_and_capability_inventory() {
    let modules: BTreeSet<_> = SKILL
        .split("std::")
        .skip(1)
        .map(|s| {
            s.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .next()
                .unwrap()
        })
        .collect();
    assert_eq!(modules, blazar::STD_MODULES.iter().copied().collect());
    for cap in blazar::Capability::ALL {
        assert!(SKILL.contains(&format!("`{cap}`:")), "missing {cap}");
    }
}

#[test]
fn cli_inventory() {
    let canonical: BTreeSet<_> = blazar::CLI_SUBCOMMANDS.iter().copied().collect();
    let documented: BTreeSet<_> = SKILL
        .split('`')
        .skip(1)
        .step_by(2)
        .filter_map(|s| s.strip_prefix("blazar "))
        .map(command)
        .collect();
    assert_eq!(documented, canonical);
    // Parse the real usage alternatives, excluding nested option groups.
    let usage = CLI
        .split_once("usage: blazar <version")
        .unwrap()
        .1
        .split_once(">\";")
        .unwrap()
        .0;
    let mut depth = 0;
    let mut top = String::from("version");
    for c in usage.chars() {
        match c {
            '[' | '<' => depth += 1,
            ']' | '>' => depth -= 1,
            _ if depth == 0 => top.push(c),
            _ => {}
        }
    }
    assert_eq!(
        top.split('|').map(command).collect::<BTreeSet<_>>(),
        canonical
    );
    let dispatch = CLI.split_once("fn run()").unwrap().1;
    for name in canonical {
        let root = name.split_whitespace().next().unwrap();
        assert!(
            dispatch.contains(&format!("\"{root}\"")),
            "no dispatch for {name}"
        );
    }
}
fn command(s: &str) -> &str {
    if s.trim().starts_with("mod tidy") {
        "mod tidy"
    } else {
        s.split_whitespace().next().unwrap()
    }
}

#[test]
fn runnable_examples() {
    let mut count = 0;
    for block in SKILL.split("```blazar\n").skip(1) {
        let src = block.split_once("\n```").expect("unclosed example").0;
        blazar::compile(src).unwrap();
        assert!(src.contains("test \""), "each example needs assertions");
        let dir = std::env::temp_dir().join(format!("blz-skill-{}-{count}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("example.blz");
        fs::write(&file, src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_blazar"))
            .arg("test")
            .arg(file)
            .arg("--compiled")
            .output()
            .unwrap();
        fs::remove_dir_all(dir).unwrap();
        assert!(
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains("PASS"),
            "{out:?}"
        );
        count += 1;
    }
    assert!(count >= 2);
}
