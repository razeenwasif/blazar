use blazar::{
    check_project_all, check_source_all,
    json::{self, JsonValue as J},
    lsp,
};
use std::{fs, io::Cursor, path::PathBuf, process::Command};

struct Package(PathBuf);
impl Package {
    fn new(name: &str, source: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("blz-e2-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("blazar.toml"),"[package]\nname = \"sample\"\nversion = \"0.1.0\"\nedition = \"2026\"\nprofile = \"core\"\nentry = \"main.blz\"\ncaps = []\n").unwrap();
        fs::write(dir.join("main.blz"), source).unwrap();
        Self(dir)
    }
    fn manifest(&self) -> PathBuf {
        self.0.join("blazar.toml")
    }
}
impl Drop for Package {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn repair(src: &str, code: &str, count: usize) {
    let ds = check_source_all(src).unwrap_err();
    assert_eq!(ds.len(), count, "{ds:?}");
    let offset = |l: usize, c: usize| {
        src.split_inclusive('\n')
            .take(l - 1)
            .map(str::len)
            .sum::<usize>()
            + src
                .lines()
                .nth(l - 1)
                .unwrap()
                .chars()
                .take(c - 1)
                .map(char::len_utf8)
                .sum::<usize>()
    };
    let mut fixed = src.to_owned();
    for d in ds.iter().rev() {
        assert_eq!(d.code, code, "{d:?}");
        assert!(d.help.is_some(), "{d:?}");
        let f = d.suggested_fix.as_ref().unwrap();
        fixed.replace_range(
            offset(f.line, f.col)..offset(f.end_line, f.end_col),
            &f.replacement,
        );
    }
    check_source_all(&fixed).unwrap_or_else(|e| panic!("{fixed}: {e:?}"));
}
#[test]
fn syntax_recovery() {
    repair(
        "pub fn total() -> u64 {\n let x = 4 // one\n let y = 6\n return x + y;\n}",
        "E-PARSE",
        2,
    );
    let ds = check_source_all("pub fn bad( { }\npub fn worse( { }\npub fn ok() {}").unwrap_err();
    assert_eq!(ds.len(), 2, "{ds:?}");
}
#[test]
fn local_repairs() {
    repair(
        "pub fn count() -> u64 {\n let n = 1;\n n += 1;\n return n;\n}",
        "E-CAPTURE-001",
        1,
    );
    for src in [
        "pub fn get(total:u64) -> u64 { return totla; }",
        "fn amount() -> u64 { return 7; }\npub fn get() -> u64 { return amunt(); }",
        "struct Point { height:u64 }\nfn get(p:Point) -> u64 { return p.heigth; }",
    ] {
        repair(src, "E-TYPE", 1);
    }
}
#[test]
fn bounded_recovery() {
    for stmt in ["let x = 1", "let x: u64 = true;"] {
        let src = format!(
            "pub fn bad() {{\n{}}}",
            (0..40)
                .map(|i| format!("{}\n", stmt.replace('x', &format!("x{i}"))))
                .collect::<String>()
        );
        assert_eq!(check_source_all(&src).unwrap_err().len(), 25);
    }
}
#[test]
fn independent_bodies() {
    let src = r#"struct Record { value: u64 }
trait Read { fn read(&self) -> u64; }
impl Read for Record { fn read(&self) -> u64 { return missing; } }
pub fn a() { let x:u64 = true;
let y:bool = 2; }
pub fn b() { let z:u64 = false; }
test "invalid" { assert(absent); }
bench "invalid" { let k:u64 = false; }"#;
    let ds = check_source_all(src).unwrap_err();
    assert!(ds.iter().all(|d| d.code == "E-TYPE"), "{ds:?}");
    for l in 3..=8 {
        assert!(ds.iter().any(|d| d.line == l), "{l}: {ds:?}");
    }
}
#[test]
fn project_spans() {
    let p = Package::new(
        "caps",
        "mod child;\npub fn a() {\n println(1);\n println(2);\n}\n",
    );
    fs::write(p.0.join("child.blz"), "pub fn b() {\n println(3);\n}\n").unwrap();
    let ds = check_project_all(&p.manifest()).unwrap_err();
    assert_eq!(ds.len(), 3, "{ds:?}");
    assert!(
        ds.iter()
            .any(|d| d.file.ends_with("child.blz") && d.line == 2)
    );
    for d in ds {
        assert_eq!(d.code, "E-CAP-001");
        assert_eq!(d.col, Some(2), "{d:?}");
        assert!(d.help.unwrap().contains("stdout"));
    }
    fs::write(
        p.0.join("main.blz"),
        "linear struct A {}\nlinear struct B {}\n",
    )
    .unwrap();
    let ds = check_project_all(&p.manifest()).unwrap_err();
    assert_eq!(ds.len(), 2, "{ds:?}");
    for d in ds {
        assert_eq!(d.code, "E-COMPAT-003");
        assert_eq!(d.end_col, Some(7));
        assert!(d.help.is_some());
    }
}
#[test]
fn cli() {
    let p = Package::new("cli", "pub fn f() {\n println(1);\n println(2);\n}");
    for (cmd, file) in [("check", "main.blz"), ("check-project", "blazar.toml")] {
        let run = |args: &[&str]| {
            Command::new(env!("CARGO_BIN_EXE_blazar"))
                .current_dir(p.0.parent().unwrap())
                .arg(cmd)
                .args(args)
                .arg(p.0.file_name().map(PathBuf::from).unwrap().join(file))
                .output()
                .unwrap()
        };
        let out = run(&["--json"]);
        assert!(!out.status.success() && out.stderr.is_empty(), "{out:?}");
        let j = json::parse(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        let ds = j.as_array().unwrap();
        assert_eq!(ds.len(), 2);
        for d in ds {
            for key in [
                "file", "line", "col", "end_line", "end_col", "code", "severity", "message", "help",
            ] {
                assert!(d.get(key).is_some(), "{d:?}");
            }
        }
        let out = run(&[]);
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        for token in ["main.blz:2:2: E-CAP-001:", "println(1);", "^", "help:"] {
            assert!(err.contains(token), "{err}");
        }
    }
}

fn exchange(path: &std::path::Path, text: &str, line: usize) -> (J, J) {
    let mut input = Vec::new();
    let uri = J::from(lsp::path_to_uri(path)).to_json_string();
    let source = J::from(text).to_json_string();
    for msg in [
        r#"{"jsonrpc":"2.0","method":"initialize","id":1,"params":{}}"#.to_string(),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/didOpen","params":{{"textDocument":{{"uri":{uri},"text":{source},"version":1,"languageId":"blazar"}}}}}}"#
        ),
        format!(
            r#"{{"jsonrpc":"2.0","method":"textDocument/codeAction","id":2,"params":{{"textDocument":{{"uri":{uri}}},"range":{{"start":{{"line":{line},"character":0}},"end":{{"line":{line},"character":100}}}},"context":{{"diagnostics":[]}}}}}}"#
        ),
        r#"{"jsonrpc":"2.0","method":"shutdown","id":3,"params":null}"#.to_string(),
    ] {
        lsp::write_message(&mut input, &json::parse(&msg).unwrap()).unwrap();
    }
    let mut output = Vec::new();
    assert_eq!(
        lsp::LspServer::new()
            .run(&mut Cursor::new(input), &mut output)
            .unwrap(),
        0
    );
    let mut reader = Cursor::new(output);
    let mut next = || lsp::read_message(&mut reader).unwrap().unwrap();
    let init = next();
    assert!(
        init.to_json_string()
            .contains("\"codeActionProvider\":true")
    );
    let published = next();
    let response = next();
    (
        published
            .get("params")
            .unwrap()
            .get("diagnostics")
            .unwrap()
            .clone(),
        response.get("result").unwrap().clone(),
    )
}

#[test]
fn utf16_overlay_actions() {
    let p = Package::new("lsp", "pub fn old() {}");
    let file = p.0.join("main.blz");
    let src = "pub fn get(total:u64) -> u64 {\n /* 🚀 */ let n = totla;\n return totla;\n}";
    let (errors, actions) = exchange(&file, src, 1);
    assert_eq!(errors.as_array().unwrap().len(), 2, "{errors:?}");
    let list = actions.as_array().unwrap();
    assert_eq!(list.len(), 1, "{actions:?}");
    let edit = &list[0]
        .get("edit")
        .unwrap()
        .get("changes")
        .unwrap()
        .get(&lsp::path_to_uri(&file))
        .unwrap()
        .as_array()
        .unwrap()[0];
    let range = edit.get("range").unwrap();
    assert_eq!(errors.as_array().unwrap()[0].get("range").unwrap(), range);
    let line = src.lines().nth(1).unwrap();
    let offset = |key: &str| {
        range
            .get(key)
            .unwrap()
            .get("character")
            .unwrap()
            .as_u64()
            .unwrap() as usize
    };
    let mut units: Vec<_> = line.encode_utf16().collect();
    units.splice(
        offset("start")..offset("end"),
        edit.get("newText")
            .unwrap()
            .as_str()
            .unwrap()
            .encode_utf16(),
    );
    let fixed = src.replace(line, &String::from_utf16(&units).unwrap());
    assert_eq!(fixed, src.replacen("totla", "total", 1));
    assert_eq!(exchange(&file, &fixed, 1).0.as_array().unwrap().len(), 1);
    assert!(exchange(&file, &fixed, 1).1.as_array().unwrap().is_empty());
}

#[test]
fn same_filename_in_dependency_never_edits_open_file() {
    let src = "use mathlib::two;\npub fn f() -> u64 { return two(); }\n";
    let p = Package::new("consumer", src);
    let dep = Package::new(
        "dep",
        "pub fn two() -> u64 {\n let total = 2;\n return totla;\n}",
    );
    fs::write(
        dep.manifest(),
        fs::read_to_string(dep.manifest())
            .unwrap()
            .replace("sample", "mathlib"),
    )
    .unwrap();
    let deps = format!(
        "\n[dependencies]\nmathlib = {{ path = \"../{}\" }}\n",
        dep.0.file_name().unwrap().to_str().unwrap()
    );
    fs::write(
        p.manifest(),
        fs::read_to_string(p.manifest()).unwrap() + &deps,
    )
    .unwrap();
    let ds = check_project_all(&p.manifest()).unwrap_err();
    assert_eq!(ds[0].code, "E-TYPE", "{ds:?}");
    assert!(ds[0].suggested_fix.is_some());
    let (errors, actions) = exchange(&p.0.join("main.blz"), src, 2);
    let d = &errors.as_array().unwrap()[0];
    assert!(
        d.get("message").unwrap().as_str().unwrap().starts_with('['),
        "{d:?}"
    );
    assert!(actions.as_array().unwrap().is_empty());
}

#[test]
fn comments_are_not_edit_targets() {
    repair(
        "pub fn f() -> u64 {\n /* let n = 99; */ let n = 1;\n n += 1;\n return n;\n}",
        "E-CAPTURE-001",
        1,
    );
    repair(
        "pub fn f(total:u64) -> u64 {\n /* totla */ return totla;\n}",
        "E-TYPE",
        1,
    );
}

#[test]
fn overlay_replaces_stale_core_errors() {
    let p = Package::new("stale", "linear struct A {}\nlinear struct B {}\n");
    let (ds, actions) = exchange(
        &p.0.join("main.blz"),
        "pub fn f() {\n println(1);\n println(2);\n}",
        1,
    );
    let errors = ds.as_array().unwrap();
    assert_eq!(errors.len(), 2);
    assert!(
        errors
            .iter()
            .all(|d| d.get("code").unwrap().as_str() == Some("E-CAP-001"))
    );
    assert!(actions.as_array().unwrap().is_empty());
}

#[test]
fn non_entry_core_profile() {
    let p = Package::new("nonentry", "pub fn main() {}");
    let file = p.0.join("helper.blz");
    fs::write(&file, "linear struct A {}\nlinear struct B {}\n").unwrap();
    let ds = check_project_all(&file).unwrap_err();
    assert!(ds.iter().all(|d| PathBuf::from(&d.file) == file));
    for target in ["blazar.toml", "main.blz", "helper.blz"] {
        let out = Command::new(env!("CARGO_BIN_EXE_blazar"))
            .arg("vet")
            .arg(p.0.join(target))
            .output()
            .unwrap();
        let err = String::from_utf8(out.stderr).unwrap();
        assert!(
            !out.status.success()
                && err.contains("helper.blz:1:")
                && err.contains("linear struct A {}")
                && err.contains('^'),
            "{target}: {err}"
        );
    }
    assert!(
        ds.len() == 2 && ds.iter().all(|d| d.code == "E-COMPAT-003"),
        "{ds:?}"
    );
}

#[test]
fn multiline_string_is_rejected_before_repairs() {
    let src = "pub fn main() {\n let n = \"hello\n\";\n n += 1;\n}";
    let errors = check_source_all(src).unwrap_err();
    assert_eq!(errors[0].code, "E-PARSE");
    assert!(errors[0].message.contains("unclosed string"));
}
