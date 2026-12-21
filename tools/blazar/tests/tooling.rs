#![forbid(unsafe_code)]

use std::fs;
use std::io::{BufReader, Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use blazar::fmt::format_source;
use blazar::json::{self, JsonValue};
use blazar::lsp::{LspServer, path_to_uri, read_message, uri_to_path, write_message};

fn blazar_bin() -> &'static str {
    env!("CARGO_BIN_EXE_blazar")
}

fn examples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("examples")
}

fn frame(msg: &JsonValue) -> Vec<u8> {
    let mut buf = Vec::new();
    write_message(&mut buf, msg).unwrap();
    buf
}

fn req(id: i64, method: &str, params: JsonValue) -> JsonValue {
    JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", JsonValue::Int(id)),
        ("method", JsonValue::from(method)),
        ("params", params),
    ])
}

fn notif(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from(method)),
        ("params", params),
    ])
}

fn decode_all_messages(bytes: &[u8]) -> Vec<JsonValue> {
    let mut cursor = BufReader::new(Cursor::new(bytes));
    let mut out = Vec::new();
    while let Some(msg) = read_message(&mut cursor).unwrap() {
        out.push(msg);
    }
    out
}

#[test]
fn formatter_idempotent_and_preserves_compile_parity_on_all_examples() {
    let dir = examples_dir();
    let mut checked = 0usize;
    for entry in fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some("blz") {
            continue;
        }
        let orig = fs::read_to_string(&path).unwrap();
        let once = format_source(&orig);
        let twice = format_source(&once);
        assert_eq!(
            once,
            twice,
            "formatter not idempotent on {}",
            path.display()
        );

        // If the original compiles, the formatted version must also compile cleanly!
        if blazar::compile(&orig).is_ok() {
            blazar::compile(&once).unwrap_or_else(|e| {
                panic!(
                    "formatting broke compilation of {}: line {} {}: {}\n--- formatted ---\n{}",
                    path.display(),
                    e.line,
                    e.code,
                    e.message,
                    once
                )
            });
            checked += 1;
        }
    }
    assert!(
        checked >= 10,
        "expected to verify compile parity across at least 10 examples, got {checked}"
    );
}

#[test]
fn cli_fmt_check_and_stdin() {
    let tmp = std::env::temp_dir().join(format!("blazar_3g_fmt_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("messy.blz");
    fs::write(&file, "pub fn add(a:u64,b:u64)->u64{\nreturn a+b;\n}\n").unwrap();

    // --check fails on messy file
    let status = Command::new(blazar_bin())
        .args(["fmt", "--check"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(!status.status.success());

    // in-place format succeeds
    let status = Command::new(blazar_bin())
        .args(["fmt"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(status.status.success());

    // --check now passes
    let status = Command::new(blazar_bin())
        .args(["fmt", "--check"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(status.status.success());

    let formatted = fs::read_to_string(&file).unwrap();
    assert_eq!(
        formatted,
        "pub fn add(a: u64, b: u64) -> u64 {\n    return a + b;\n}\n"
    );

    // stdin mode (`blazar fmt -`)
    let mut child = Command::new(blazar_bin())
        .args(["fmt", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"pub fn f()->u64{\nreturn 1;\n}\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        "pub fn f() -> u64 {\n    return 1;\n}\n"
    );

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn cli_check_json_diagnostics() {
    let good = examples_dir().join("collections.blz");
    let out = Command::new(blazar_bin())
        .args(["check", "--json"])
        .arg(&good)
        .output()
        .unwrap();
    assert!(out.status.success());
    let parsed = json::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    assert_eq!(parsed.as_array().unwrap().len(), 0);

    // Failing file -> non-zero exit + structured JSON diagnostic with error code
    let tmp = std::env::temp_dir().join(format!("blazar_3g_json_diag_{}.blz", std::process::id()));
    fs::write(
        &tmp,
        "pub fn bad() -> u64 {\n    let xs: Vec<u64> = Vec::new();\n    xs.push(1);\n    return xs.len();\n}\n",
    )
    .unwrap();
    let out = Command::new(blazar_bin())
        .args(["check", "--json"])
        .arg(&tmp)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let parsed = json::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    let arr = parsed.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(
        arr[0].get("code").and_then(JsonValue::as_str),
        Some("E-CAPTURE-001")
    );
    assert_eq!(
        arr[0].get("severity").and_then(JsonValue::as_str),
        Some("error")
    );
    let _ = fs::remove_file(&tmp);
}

#[test]
fn lsp_in_process_full_lifecycle_diagnostics_hover_def_symbols_completion_fmt() {
    let proj_dir =
        std::env::temp_dir().join(format!("blazar_3g_lsp_inproc_{}", std::process::id()));
    let _ = fs::remove_dir_all(&proj_dir);
    fs::create_dir_all(&proj_dir).unwrap();

    let math_path = proj_dir.join("math.blz");
    let main_path = proj_dir.join("main.blz");
    let math_src = "\
// Adds two unsigned integers.
pub fn add_pair(a: u64, b: u64) -> u64 {
    return a + b;
}
";
    fs::write(&math_path, math_src).unwrap();

    let main_uri = path_to_uri(&main_path);
    let math_uri = path_to_uri(&math_path);
    assert_eq!(uri_to_path(&main_uri).unwrap(), main_path);

    let broken_src = "\
pub fn bad() -> u64 {
    let xs: Vec<u64> = Vec::new();
    xs.push(1);
    return xs.len();
}
";
    let fixed_src = "\
mod math;
use math::add_pair;

// Computes a bounded sum.
pub fn compute(n: u64) -> u64 {
    let mut xs: Vec<u64> = Vec::with_capacity(n);
    xs.push(add_pair(1, 2));
    return xs.len();
}
";

    let mut input = Vec::new();
    // 0. Request before initialize -> -32002
    input.extend(frame(&req(
        0,
        "textDocument/documentSymbol",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
        )]),
    )));
    // 1. initialize + initialized
    input.extend(frame(&req(1, "initialize", JsonValue::from_obj([]))));
    input.extend(frame(&notif("initialized", JsonValue::from_obj([]))));
    // 2. didOpen with broken code -> expect E-CAPTURE-001
    input.extend(frame(&notif(
        "textDocument/didOpen",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([
                ("uri", JsonValue::from(main_uri.as_str())),
                ("languageId", JsonValue::from("blazar")),
                ("version", JsonValue::Int(1)),
                ("text", JsonValue::from(broken_src)),
            ]),
        )]),
    )));
    // 3. didChange fixing the code -> expect empty diagnostics
    input.extend(frame(&notif(
        "textDocument/didChange",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([
                    ("uri", JsonValue::from(main_uri.as_str())),
                    ("version", JsonValue::Int(2)),
                ]),
            ),
            (
                "contentChanges",
                JsonValue::Array(vec![JsonValue::from_obj([(
                    "text",
                    JsonValue::from(fixed_src),
                )])]),
            ),
        ]),
    )));
    // 4. documentSymbol
    input.extend(frame(&req(
        2,
        "textDocument/documentSymbol",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
        )]),
    )));
    // 5. hover on cross-module `add_pair` at line 6, col 14
    input.extend(frame(&req(
        3,
        "textDocument/hover",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(6)),
                    ("character", JsonValue::Int(14)),
                ]),
            ),
        ]),
    )));
    // 6. go-to-definition on cross-module `add_pair` -> math.blz line 1
    input.extend(frame(&req(
        4,
        "textDocument/definition",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(6)),
                    ("character", JsonValue::Int(14)),
                ]),
            ),
        ]),
    )));
    // 7. completion after `xs.` (simulate typing on line 6 col 7)
    input.extend(frame(&req(
        5,
        "textDocument/completion",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(6)),
                    ("character", JsonValue::Int(7)),
                ]),
            ),
        ]),
    )));
    // 8. formatting on already-formatted doc -> empty edits
    input.extend(frame(&req(
        6,
        "textDocument/formatting",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
            ),
            (
                "options",
                JsonValue::from_obj([
                    ("tabSize", JsonValue::Int(4)),
                    ("insertSpaces", JsonValue::Bool(true)),
                ]),
            ),
        ]),
    )));
    // 9. unknown method -> -32601
    input.extend(frame(&req(
        7,
        "blazar/nonexistent",
        JsonValue::from_obj([]),
    )));
    // 10. didClose -> clears diagnostics
    input.extend(frame(&notif(
        "textDocument/didClose",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([("uri", JsonValue::from(main_uri.as_str()))]),
        )]),
    )));
    // 11. shutdown + exit
    input.extend(frame(&req(8, "shutdown", JsonValue::Null)));
    input.extend(frame(&notif("exit", JsonValue::Null)));

    let mut reader = BufReader::new(Cursor::new(input));
    let mut output = Vec::new();
    let mut server = LspServer::new();
    let exit_code = server.run(&mut reader, &mut output).unwrap();
    assert_eq!(exit_code, 0);

    let msgs = decode_all_messages(&output);

    // Pre-init error -32002
    let pre_init = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(0)))
        .unwrap();
    assert_eq!(
        pre_init
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32002)
    );

    // Initialize capabilities
    let init = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(1)))
        .unwrap();
    let caps = init
        .get("result")
        .and_then(|r| r.get("capabilities"))
        .unwrap();
    assert_eq!(
        caps.get("hoverProvider").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("definitionProvider").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(
        caps.get("documentFormattingProvider")
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // Diagnostics: 1st has E-CAPTURE-001, 2nd is empty, 3rd (didClose) is empty
    let pub_diags: Vec<&JsonValue> = msgs
        .iter()
        .filter(|m| {
            m.get("method").and_then(JsonValue::as_str) == Some("textDocument/publishDiagnostics")
        })
        .collect();
    assert_eq!(pub_diags.len(), 3);
    let d0 = pub_diags[0]
        .get("params")
        .unwrap()
        .get("diagnostics")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(d0.len(), 1);
    assert_eq!(
        d0[0].get("code").and_then(JsonValue::as_str),
        Some("E-CAPTURE-001")
    );
    let d1 = pub_diags[1]
        .get("params")
        .unwrap()
        .get("diagnostics")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        d1.is_empty(),
        "expected clean diagnostics after fix, got {d1:?}"
    );
    let d2 = pub_diags[2]
        .get("params")
        .unwrap()
        .get("diagnostics")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(d2.is_empty());

    // Document symbols
    let syms = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(2)))
        .unwrap()
        .get("result")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        syms.iter()
            .any(|s| s.get("name").and_then(JsonValue::as_str) == Some("compute"))
    );

    // Hover on cross-module `add_pair`
    let hover = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(3)))
        .unwrap()
        .get("result")
        .unwrap();
    let md = hover
        .get("contents")
        .unwrap()
        .get("value")
        .unwrap()
        .as_str()
        .unwrap();
    assert!(
        md.contains("pub fn add_pair(a: u64, b: u64) -> u64"),
        "unexpected hover: {md}"
    );
    assert!(md.contains("Adds two unsigned integers."));

    // Go-to-definition on cross-module `add_pair`
    let def = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(4)))
        .unwrap()
        .get("result")
        .unwrap();
    assert_eq!(
        def.get("uri").and_then(JsonValue::as_str),
        Some(math_uri.as_str())
    );
    assert_eq!(
        def.get("range")
            .unwrap()
            .get("start")
            .unwrap()
            .get("line")
            .and_then(JsonValue::as_i64),
        Some(1)
    );

    // Dot completions on `xs: Vec<u64>`
    let comp_items = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(5)))
        .unwrap()
        .get("result")
        .unwrap()
        .get("items")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(
        comp_items
            .iter()
            .any(|c| c.get("label").and_then(JsonValue::as_str) == Some("push"))
    );
    assert!(
        comp_items
            .iter()
            .any(|c| c.get("label").and_then(JsonValue::as_str) == Some("len"))
    );

    // Formatting on already-formatted doc -> []
    let edits = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(6)))
        .unwrap()
        .get("result")
        .unwrap()
        .as_array()
        .unwrap();
    assert!(edits.is_empty());

    // Unknown method -> -32601
    let unk = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(7)))
        .unwrap();
    assert_eq!(
        unk.get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32601)
    );

    let _ = fs::remove_dir_all(&proj_dir);
}

#[test]
fn lsp_real_binary_stdio_roundtrip() {
    let mut child = Command::new(blazar_bin())
        .arg("lsp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    stdin
        .write_all(&frame(&req(1, "initialize", JsonValue::from_obj([]))))
        .unwrap();
    stdin
        .write_all(&frame(&notif("initialized", JsonValue::from_obj([]))))
        .unwrap();
    stdin
        .write_all(&frame(&notif(
            "textDocument/didOpen",
            JsonValue::from_obj([(
                "textDocument",
                JsonValue::from_obj([
                    ("uri", JsonValue::from("file:///tmp/stdio_test.blz")),
                    ("languageId", JsonValue::from("blazar")),
                    ("version", JsonValue::Int(1)),
                    (
                        "text",
                        JsonValue::from("pub fn f(x:u64)->u64{\nreturn x+1;\n}\n"),
                    ),
                ]),
            )]),
        )))
        .unwrap();
    stdin
        .write_all(&frame(&req(
            2,
            "textDocument/formatting",
            JsonValue::from_obj([(
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from("file:///tmp/stdio_test.blz"))]),
            )]),
        )))
        .unwrap();
    stdin
        .write_all(&frame(&req(3, "shutdown", JsonValue::Null)))
        .unwrap();
    stdin
        .write_all(&frame(&notif("exit", JsonValue::Null)))
        .unwrap();
    drop(stdin);

    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "blazar lsp exited with {:?}, stderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let msgs = decode_all_messages(&output.stdout);
    let fmt_resp = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(2)))
        .unwrap()
        .get("result")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(fmt_resp.len(), 1);
    assert_eq!(
        fmt_resp[0].get("newText").and_then(JsonValue::as_str),
        Some("pub fn f(x: u64) -> u64 {\n    return x + 1;\n}\n")
    );
}

#[test]
fn council_regressions_block_comments_unicode_json_and_malformed_use() {
    // C1/H4: Nested block comments & Unicode in formatter + compile parity on Phase 1/2 parser
    let src_with_comments = "\
/* outer /* nested { } */ comment — € */
struct Router {
    region state { active: bool }
}

pub fn reset(router: view Router)
uses write(router.state)
{
    /* inline note */ router.state.active = false;
}
";
    let once = format_source(src_with_comments);
    assert_eq!(once, src_with_comments);
    blazar::compile(&once).unwrap();

    // H1: Multibyte Unicode operators never panic
    let _ = format_source("=😀\nf(€)\nx=é\n");

    // H6: Bounded indentation amplification
    let deep = "{\n".repeat(2000);
    let fmt_deep = format_source(&deep);
    assert!(fmt_deep.lines().all(|l| l.len() <= 260));

    // H2 & H3: Non-ASCII completion & malformed `use math::}{;` never panic
    let bad_src = "use math::}{;\npub fn f() {\n    let s = \"héllo😀\n}\n";
    let path = PathBuf::from("/tmp/malformed.blz");
    let docs = std::collections::HashMap::new();
    let _ = blazar::symbols::document_symbols(bad_src);
    let _ = blazar::symbols::completions_at(
        &path,
        bad_src,
        blazar::symbols::Position {
            line: 2,
            character: 20,
        },
        &docs,
    );

    // H4/H5 & L1: O(n) 1 MiB JSON string parse + reject `\u+123`
    let big = format!("\"{}\"", "a".repeat(1_000_000));
    let parsed = json::parse(&big).unwrap();
    assert_eq!(parsed.as_str().unwrap().len(), 1_000_000);
    assert!(json::parse(r#""\u+123""#).is_err());

    // H7/L2: Strict file URI parsing
    assert!(uri_to_path("file:///tmp/ok.blz").is_some());
    assert!(uri_to_path("file://localhost/tmp/ok.blz").is_some());
    assert!(uri_to_path("file://localhostevil/tmp/bad.blz").is_none());
    assert!(uri_to_path("file://remote/tmp/bad.blz").is_none());
    assert!(uri_to_path("file:///tmp/../etc/passwd").is_none());
    assert!(uri_to_path("file:///tmp/%+F.blz").is_none());
    assert!(uri_to_path("https://example.com/a.blz").is_none());
}

#[test]
fn council_regressions_lexical_scope_and_qualified_symbols() {
    let src = "\
pub struct Counter {
    pub val: u64,
}
impl Counter {
    pub fn make() -> u64 {
        return 0;
    }
}
pub fn helper() -> u64 {
    return 1;
}
pub fn demo() -> u64 {
    let x: u64 = 1;
    let y = x;
    let x: bool = true;
    return Counter::make();
}
";
    let path = PathBuf::from("/tmp/scope.blz");
    let docs = std::collections::HashMap::new();

    // Hovering `x` on line 13 (`let y = x;`) must see `u64`, NOT the later `let x: bool` on line 14!
    let hover_x = blazar::symbols::hover_at(
        &path,
        src,
        blazar::symbols::Position {
            line: 13,
            character: 12,
        },
        &docs,
    )
    .unwrap();
    assert!(
        hover_x.markdown.contains("u64"),
        "expected u64, got {}",
        hover_x.markdown
    );

    // Qualified `Counter::make` hover & definition work
    let hover_cm = blazar::symbols::hover_at(
        &path,
        src,
        blazar::symbols::Position {
            line: 15,
            character: 21,
        },
        &docs,
    )
    .unwrap();
    assert!(hover_cm.markdown.contains("pub fn make() -> u64"));

    // Missing qualified `other::helper` must NOT fall back to local `helper`
    let src_missing =
        "pub fn helper() -> u64 { return 1; }\npub fn g() -> u64 { return other::helper(); }\n";
    let no_def = blazar::symbols::goto_definition(
        &path,
        src_missing,
        blazar::symbols::Position {
            line: 1,
            character: 37,
        },
        &docs,
    );
    assert!(no_def.is_none());
}

#[test]
fn council_regressions_lsp_recoverable_parse_error_and_lifecycle() {
    let mut input = Vec::new();
    // 1. Recoverable malformed JSON body -> -32700, server stays alive!
    let bad_body = "{not valid json";
    input.extend_from_slice(
        format!("Content-Length: {}\r\n\r\n{}", bad_body.len(), bad_body).as_bytes(),
    );
    // 2. Premature shutdown before initialize -> -32002
    input.extend(frame(&req(1, "shutdown", JsonValue::Null)));
    // 3. Valid initialize
    input.extend(frame(&req(2, "initialize", JsonValue::from_obj([]))));
    // 4. Duplicate initialize -> -32600
    input.extend(frame(&req(3, "initialize", JsonValue::from_obj([]))));
    // 5. Clean shutdown + exit -> exit code 0
    input.extend(frame(&req(4, "shutdown", JsonValue::Null)));
    input.extend(frame(&notif("exit", JsonValue::Null)));

    let mut reader = BufReader::new(Cursor::new(input));
    let mut output = Vec::new();
    let mut server = LspServer::new();
    let exit_code = server.run(&mut reader, &mut output).unwrap();
    assert_eq!(
        exit_code, 0,
        "server should recover from -32700 and exit 0 after shutdown"
    );

    let msgs = decode_all_messages(&output);
    assert_eq!(
        msgs[0]
            .get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32700)
    );
    let r1 = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(1)))
        .unwrap();
    assert_eq!(
        r1.get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32002)
    );
    let r3 = msgs
        .iter()
        .find(|m| m.get("id") == Some(&JsonValue::Int(3)))
        .unwrap();
    assert_eq!(
        r3.get("error")
            .and_then(|e| e.get("code"))
            .and_then(JsonValue::as_i64),
        Some(-32600)
    );
}

#[test]
fn council_regressions_framing_limits_and_duplicate_content_length() {
    let dup = b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}";
    let mut r = BufReader::new(Cursor::new(dup.as_slice()));
    assert!(read_message(&mut r).is_err());

    let signed = b"Content-Length: +2\r\n\r\n{}";
    let mut r2 = BufReader::new(Cursor::new(signed.as_slice()));
    assert!(read_message(&mut r2).is_err());

    let huge_hdr = format!(
        "X-Pad: {}\r\nContent-Length: 2\r\n\r\n{{}}",
        "a".repeat(9000)
    );
    let mut r3 = BufReader::new(Cursor::new(huge_hdr.as_bytes()));
    assert!(read_message(&mut r3).is_err());
}
