#![forbid(unsafe_code)]

use std::io::Cursor;

use blazar::json::{self, JsonValue};
use blazar::lsp::LspServer;

fn frame(msg: &JsonValue) -> Vec<u8> {
    let body = msg.to_json_string();
    format!("Content-Length: {}\r\n\r\n{body}", body.len()).into_bytes()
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

fn parse_frames(mut raw: &[u8]) -> Vec<JsonValue> {
    let mut out = Vec::new();
    while !raw.is_empty() {
        let sep = raw
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .expect("header sep");
        let hdr = std::str::from_utf8(&raw[..sep]).unwrap();
        let len: usize = hdr
            .lines()
            .find_map(|l| l.strip_prefix("Content-Length: "))
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let body = &raw[sep + 4..sep + 4 + len];
        out.push(json::parse(std::str::from_utf8(body).unwrap()).unwrap());
        raw = &raw[sep + 4 + len..];
    }
    out
}

#[test]
fn lsp_std_chan_completions_hover_vet_warnings_and_fix_code_actions() {
    let dir = std::env::temp_dir().join(format!("blazar_lsp_dx_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("demo.blz");
    let uri = format!("file://{}", file.display());

    // Line 0: use std::json;
    // Line 1: pub fn run() {
    // Line 2:     let unused_x: u64 = 1;
    // Line 3:     let _s = String::from("");
    // Line 4:     let ch: Chan<u64> = Chan::new(2);
    // Line 5:     let _v = json::get_string("{}", "k");
    // Line 6:     ch.
    // Line 7:     std::
    // Line 8:     std::http::
    // Line 9: }
    let valid_src = "\
use std::json;
pub fn run() {
    let unused_x: u64 = 1;
    let _s = String::from(\"\");
    let ch: Chan<u64> = Chan::new(2);
    let _v = json::get_string(\"{}\", \"k\");
    ch.close();
}
";
    let completion_src = "\
use std::json;
pub fn run() {
    let ch: Chan<u64> = Chan::new(2);
    ch.
    std::
    std::http::
}
";

    let mut input = Vec::new();
    input.extend(frame(&req(1, "initialize", JsonValue::from_obj([]))));
    input.extend(frame(&notif("initialized", JsonValue::from_obj([]))));
    // Open valid_src (triggers live vet warning W-VET-001!)
    input.extend(frame(&notif(
        "textDocument/didOpen",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([
                ("uri", JsonValue::from(uri.as_str())),
                ("languageId", JsonValue::from("blazar")),
                ("version", JsonValue::Int(1)),
                ("text", JsonValue::from(valid_src)),
            ]),
        )]),
    )));
    // Request codeAction -> should offer FIX-001 for String::from("")
    input.extend(frame(&req(
        2,
        "textDocument/codeAction",
        JsonValue::from_obj([(
            "textDocument",
            JsonValue::from_obj([("uri", JsonValue::from(uri.as_str()))]),
        )]),
    )));
    // Hover on `get_string` in `json::get_string` (line 5, col 20)
    input.extend(frame(&req(
        3,
        "textDocument/hover",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(5)),
                    ("character", JsonValue::Int(20)),
                ]),
            ),
        ]),
    )));
    // Switch buffer to completion_src
    input.extend(frame(&notif(
        "textDocument/didChange",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([
                    ("uri", JsonValue::from(uri.as_str())),
                    ("version", JsonValue::Int(2)),
                ]),
            ),
            (
                "contentChanges",
                JsonValue::Array(vec![JsonValue::from_obj([(
                    "text",
                    JsonValue::from(completion_src),
                )])]),
            ),
        ]),
    )));
    // Completion on `ch.` (line 3, col 7)
    input.extend(frame(&req(
        4,
        "textDocument/completion",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(3)),
                    ("character", JsonValue::Int(7)),
                ]),
            ),
        ]),
    )));
    // Completion on `std::` (line 4, col 9)
    input.extend(frame(&req(
        5,
        "textDocument/completion",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(4)),
                    ("character", JsonValue::Int(9)),
                ]),
            ),
        ]),
    )));
    // Completion on `std::http::` (line 5, col 15)
    input.extend(frame(&req(
        6,
        "textDocument/completion",
        JsonValue::from_obj([
            (
                "textDocument",
                JsonValue::from_obj([("uri", JsonValue::from(uri.as_str()))]),
            ),
            (
                "position",
                JsonValue::from_obj([
                    ("line", JsonValue::Int(5)),
                    ("character", JsonValue::Int(15)),
                ]),
            ),
        ]),
    )));
    input.extend(frame(&req(7, "shutdown", JsonValue::Null)));
    input.extend(frame(&notif("exit", JsonValue::Null)));

    let mut out_buf = Vec::new();
    let code = LspServer::new()
        .run(&mut Cursor::new(input), &mut out_buf)
        .unwrap();
    assert_eq!(code, 0);

    let msgs = parse_frames(&out_buf);
    let by_id = |target: i64| {
        msgs.iter()
            .find(|m| m.get("id").and_then(JsonValue::as_i64) == Some(target))
            .expect("response id")
    };

    // 1. Initialize advertises codeActionProvider: true
    let init = by_id(1);
    assert_eq!(
        init.get("result")
            .and_then(|r| r.get("capabilities"))
            .and_then(|c| c.get("codeActionProvider"))
            .and_then(JsonValue::as_bool),
        Some(true)
    );

    // 2. First publishDiagnostics contains live vet warning W-VET-001 (severity 2)
    let first_diag = msgs
        .iter()
        .find(|m| {
            m.get("method").and_then(JsonValue::as_str) == Some("textDocument/publishDiagnostics")
        })
        .expect("diagnostics notification");
    let diag_str = first_diag.to_json_string();
    assert!(
        diag_str.contains("W-VET-001") && diag_str.contains("blazar-vet"),
        "got: {diag_str}"
    );

    // 3. codeAction offers FIX-001 rewriting String::from("") -> String::new()
    let ca_str = by_id(2).to_json_string();
    assert!(
        ca_str.contains("FIX-001") && ca_str.contains("String::new()"),
        "got: {ca_str}"
    );

    // 4. Hover on json::get_string returns std::json doc & signature
    let hover_str = by_id(3).to_json_string();
    assert!(
        hover_str.contains("std::json::get_string") && hover_str.contains("Option<String>"),
        "got: {hover_str}"
    );

    // 5. Completions on `ch.`, `std::`, `std::http::`
    let ch_comp = by_id(4).to_json_string();
    assert!(
        ch_comp.contains("\"send\"")
            && ch_comp.contains("\"recv\"")
            && ch_comp.contains("\"close\""),
        "got: {ch_comp}"
    );

    let std_comp = by_id(5).to_json_string();
    assert!(
        std_comp.contains("\"json\"")
            && std_comp.contains("\"http\"")
            && std_comp.contains("\"crypto\""),
        "got: {std_comp}"
    );

    let http_comp = by_id(6).to_json_string();
    assert!(
        http_comp.contains("\"serve_once\"") && http_comp.contains("\"post_json\""),
        "got: {http_comp}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}
