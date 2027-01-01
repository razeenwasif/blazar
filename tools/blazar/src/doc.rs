//! Phase 3: Go-style zero-dependency documentation generator (`blazar doc`).
//!
//! Supports `blazar doc std`, `blazar doc std::<mod>`, and `blazar doc <path>`
//! in terminal text, `--markdown`, or `--json`.

use std::fs;
use std::path::Path;

use crate::json::JsonValue;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocItem {
    pub kind: String,
    pub name: String,
    pub signature: String,
    pub doc: String,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct DocPackage {
    pub title: String,
    pub summary: String,
    pub items: Vec<DocItem>,
}

pub fn doc_std_overview() -> DocPackage {
    let entries: &[(&str, &str)] = &[
        (
            "std::json",
            "RFC 8259 JSON validation, minification, encoding, and dotted-path lookups.",
        ),
        (
            "std::fs",
            "File and directory I/O (`read_to_string`, `write_string`, `mkdir_all`, `read_dir`).",
        ),
        (
            "std::path",
            "Cross-platform path joining, `dirname`, `basename`, `ext`, and `is_abs`.",
        ),
        (
            "std::time",
            "Unix wall clock (`now_unix_ms`), monotonic timer (`monotonic_ms`), and `sleep_ms`.",
        ),
        (
            "std::env",
            "Environment variable lookup, `temp_dir`, `cwd`, `os`, and `arch`.",
        ),
        (
            "std::crypto",
            "Zero-dep FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, constant-time eq, and hex.",
        ),
        (
            "std::log",
            "Structured stderr logging (`info`, `warn`, `error`, and JSON-line `kv`).",
        ),
        (
            "std::net",
            "Blocking TCP loopback & client helpers (`bind_free_port`, `tcp_exchange`, `tcp_listen_once`).",
        ),
        (
            "std::http",
            "Zero-dep blocking HTTP/1.1 client (`get`, `post_json`, `request`) and server (`serve_once`).",
        ),
        (
            "std::cli",
            "Command-line arguments, `--flag` / `--key=val` parsing, and stdin helpers.",
        ),
        (
            "std::sync",
            "Hardware concurrency helpers (`available_parallelism`, `yield_now`) complementing `WaitGroup` & `AtomicU64`.",
        ),
    ];
    DocPackage {
        title: "Blazar Standard Library (`std`)".into(),
        summary: "Zero-dependency, `#![forbid(unsafe_code)]` standard library with full interpreter & Rust 2024 parity.".into(),
        items: entries.iter().enumerate().map(|(i, (name, desc))| DocItem {
            kind: "module".into(), name: (*name).into(), signature: format!("use {name};"), doc: (*desc).into(), line: i + 1,
        }).collect(),
    }
}

pub fn doc_std_module(module: &str) -> Result<DocPackage, String> {
    let fns: &[(&str, &str, &str)] = match module {
        "json" => &[
            (
                "is_valid",
                "fn is_valid(src: &str) -> bool",
                "Return true if `src` is valid RFC 8259 JSON.",
            ),
            (
                "minify",
                "fn minify(src: &str) -> Result<String, String>",
                "Parse and serialize `src` into compact canonical JSON.",
            ),
            (
                "encode_string",
                "fn encode_string(s: &str) -> String",
                "Return a JSON-quoted and escaped string literal.",
            ),
            (
                "get_string",
                "fn get_string(src: &str, key: &str) -> Option<String>",
                "Look up a string value by top-level or dotted key.",
            ),
            (
                "get_i64",
                "fn get_i64(src: &str, key: &str) -> Option<i64>",
                "Look up an integer value by top-level or dotted key.",
            ),
            (
                "get_bool",
                "fn get_bool(src: &str, key: &str) -> Option<bool>",
                "Look up a boolean value by top-level or dotted key.",
            ),
            (
                "array_len",
                "fn array_len(src: &str) -> Option<u64>",
                "Return the length of a top-level JSON array.",
            ),
            (
                "array_get_string",
                "fn array_get_string(src: &str, idx: u64) -> Option<String>",
                "Return the string element at `idx` in a JSON array.",
            ),
        ],
        "fs" => &[
            (
                "read_to_string",
                "fn read_to_string(path: &str) -> Result<String, String>",
                "Read an entire UTF-8 text file.",
            ),
            (
                "write_string",
                "fn write_string(path: &str, content: &str) -> Result<(), String>",
                "Create or overwrite a UTF-8 file.",
            ),
            (
                "append_string",
                "fn append_string(path: &str, content: &str) -> Result<(), String>",
                "Append UTF-8 text to a file.",
            ),
            (
                "exists",
                "fn exists(path: &str) -> bool",
                "Return true if path exists on disk.",
            ),
            (
                "is_file",
                "fn is_file(path: &str) -> bool",
                "Return true if path is a regular file.",
            ),
            (
                "is_dir",
                "fn is_dir(path: &str) -> bool",
                "Return true if path is a directory.",
            ),
            (
                "mkdir_all",
                "fn mkdir_all(path: &str) -> Result<(), String>",
                "Recursively create directories.",
            ),
            (
                "remove_file",
                "fn remove_file(path: &str) -> Result<(), String>",
                "Remove a file.",
            ),
            (
                "remove_dir_all",
                "fn remove_dir_all(path: &str) -> Result<(), String>",
                "Recursively remove a directory tree.",
            ),
            (
                "read_dir",
                "fn read_dir(path: &str) -> Result<Vec<String>, String>",
                "Return sorted directory entry names.",
            ),
        ],
        "path" => &[
            (
                "join",
                "fn join(a: &str, b: &str) -> String",
                "Join two path segments.",
            ),
            (
                "dirname",
                "fn dirname(p: &str) -> String",
                "Return parent directory path.",
            ),
            (
                "basename",
                "fn basename(p: &str) -> String",
                "Return final file or directory name.",
            ),
            (
                "ext",
                "fn ext(p: &str) -> String",
                "Return file extension without leading dot.",
            ),
            (
                "is_abs",
                "fn is_abs(p: &str) -> bool",
                "Return true if path is absolute.",
            ),
        ],
        "time" => &[
            (
                "now_unix_ms",
                "fn now_unix_ms() -> u64",
                "Current wall-clock time in Unix milliseconds.",
            ),
            (
                "monotonic_ms",
                "fn monotonic_ms() -> u64",
                "Monotonic elapsed milliseconds since process start.",
            ),
            (
                "sleep_ms",
                "fn sleep_ms(ms: u64)",
                "Sleep the current thread for `ms` milliseconds.",
            ),
        ],
        "env" => &[
            (
                "get",
                "fn get(key: &str) -> Option<String>",
                "Read an environment variable if set.",
            ),
            (
                "get_or",
                "fn get_or(key: &str, fallback: &str) -> String",
                "Read an environment variable or return `fallback`.",
            ),
            (
                "temp_dir",
                "fn temp_dir() -> String",
                "Return the OS temporary directory.",
            ),
            (
                "cwd",
                "fn cwd() -> Result<String, String>",
                "Return the current working directory.",
            ),
            (
                "os",
                "fn os() -> String",
                "Return target operating system name.",
            ),
            (
                "arch",
                "fn arch() -> String",
                "Return target CPU architecture.",
            ),
        ],
        "crypto" => &[
            (
                "sha256_hex",
                "fn sha256_hex(input: &str) -> String",
                "Compute lowercase hex FIPS 180-4 SHA-256 digest.",
            ),
            (
                "sha256_bytes_hex",
                "fn sha256_bytes_hex(input: Bytes) -> String",
                "Compute SHA-256 hex digest of raw bytes.",
            ),
            (
                "hmac_sha256_hex",
                "fn hmac_sha256_hex(key: &str, msg: &str) -> String",
                "Compute RFC 2104 HMAC-SHA256 hex MAC.",
            ),
            (
                "constant_time_eq",
                "fn constant_time_eq(a: &str, b: &str) -> bool",
                "Constant-time byte equality comparison.",
            ),
            (
                "hex_encode",
                "fn hex_encode(data: Bytes) -> String",
                "Encode bytes to lowercase hex.",
            ),
            (
                "hex_decode",
                "fn hex_decode(hex: &str) -> Result<Bytes, String>",
                "Decode hex string into bytes.",
            ),
        ],
        "log" => &[
            (
                "info",
                "fn info(msg: &str)",
                "Emit `[INFO]` log line to stderr.",
            ),
            (
                "warn",
                "fn warn(msg: &str)",
                "Emit `[WARN]` log line to stderr.",
            ),
            (
                "error",
                "fn error(msg: &str)",
                "Emit `[ERROR]` log line to stderr.",
            ),
            (
                "kv",
                "fn kv(level: &str, msg: &str, key: &str, val: &str)",
                "Emit structured JSON log line to stderr.",
            ),
        ],
        "net" => &[
            (
                "bind_free_port",
                "fn bind_free_port() -> Result<u64, String>",
                "Reserve an ephemeral localhost TCP port.",
            ),
            (
                "tcp_exchange",
                "fn tcp_exchange(addr: &str, payload: &str) -> Result<String, String>",
                "Send payload over TCP and read reply.",
            ),
            (
                "tcp_listen_once",
                "fn tcp_listen_once(addr: &str, reply: &str) -> Result<String, String>",
                "Accept one TCP connection and write reply.",
            ),
        ],
        "http" => &[
            (
                "get",
                "fn get(url: &str) -> Result<(u64, String), String>",
                "Send blocking HTTP/1.1 GET and return `(status, body)`.",
            ),
            (
                "post_json",
                "fn post_json(url: &str, body: &str) -> Result<(u64, String), String>",
                "Send blocking HTTP/1.1 POST with `application/json`.",
            ),
            (
                "request",
                "fn request(method: &str, url: &str, ct: &str, body: &str) -> Result<(u64, String), String>",
                "Send custom HTTP/1.1 request and return `(status, body)`.",
            ),
            (
                "serve_once",
                "fn serve_once(addr: &str, status: u64, ct: &str, body: &str) -> Result<(String, String, String), String>",
                "Handle one HTTP/1.1 request and return `(method, path, body)`.",
            ),
        ],
        "cli" => &[
            (
                "args",
                "fn args() -> Vec<String>",
                "Return CLI arguments passed after the program name.",
            ),
            (
                "arg",
                "fn arg(idx: u64) -> Option<String>",
                "Return the CLI argument at 0-based `idx`, if present.",
            ),
            (
                "program_name",
                "fn program_name() -> String",
                "Return the program name (`argv[0]`).",
            ),
            (
                "flag",
                "fn flag(name: &str) -> Option<String>",
                "Parse `--name=val` or `--name val` from CLI arguments.",
            ),
            (
                "flag_or",
                "fn flag_or(name: &str, default: &str) -> String",
                "Return `--name` flag value or `default` if absent.",
            ),
            (
                "has_flag",
                "fn has_flag(name: &str) -> bool",
                "Return true if `--name` or `--name=...` is present.",
            ),
            (
                "stdin_read_line",
                "fn stdin_read_line() -> Option<String>",
                "Read one line from stdin (stripping trailing CR/LF).",
            ),
            (
                "stdin_read_all",
                "fn stdin_read_all() -> Result<String, String>",
                "Read all remaining UTF-8 text from stdin.",
            ),
        ],
        "sync" => &[
            (
                "available_parallelism",
                "fn available_parallelism() -> u64",
                "Return the host hardware thread count (at least 1).",
            ),
            (
                "yield_now",
                "fn yield_now()",
                "Cooperatively yield the current worker thread timeslice.",
            ),
        ],
        other => return Err(format!("unknown standard library module `std::{other}`")),
    };
    Ok(DocPackage {
        title: format!("std::{module}"),
        summary: format!("Zero-dependency Blazar standard library module `std::{module}`."),
        items: fns
            .iter()
            .enumerate()
            .map(|(i, (name, sig, doc))| DocItem {
                kind: "fn".into(),
                name: (*name).into(),
                signature: (*sig).into(),
                doc: (*doc).into(),
                line: i + 1,
            })
            .collect(),
    })
}

pub fn doc_source(title: &str, source: &str) -> DocPackage {
    let mut items = Vec::new();
    let mut pending_doc: Vec<String> = Vec::new();
    let mut file_summary: Vec<String> = Vec::new();
    let mut seen_item = false;

    for (idx, raw) in source.lines().enumerate() {
        let line_no = idx + 1;
        let t = raw.trim();
        if let Some(d) = t.strip_prefix("///") {
            pending_doc.push(d.trim().to_string());
            continue;
        }
        if !seen_item && let Some(d) = t.strip_prefix("//!") {
            file_summary.push(d.trim().to_string());
            continue;
        }
        if t.is_empty() {
            pending_doc.clear();
            continue;
        }
        if t.starts_with("//") {
            continue;
        }
        if let Some((kind, name, sig)) = extract_item_signature(t) {
            seen_item = true;
            items.push(DocItem {
                kind: kind.to_string(),
                name,
                signature: sig,
                doc: pending_doc.join(" "),
                line: line_no,
            });
        }
        pending_doc.clear();
    }

    DocPackage {
        title: title.to_string(),
        summary: file_summary.join(" "),
        items,
    }
}

pub fn doc_path(path: &Path) -> Result<DocPackage, String> {
    let resolved = crate::toolchain::resolve_input_path(Some(path))?;
    let target = if resolved.file_name().and_then(|s| s.to_str()) == Some("blazar.toml") {
        resolved
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("main.blz")
    } else {
        resolved
    };
    let src = fs::read_to_string(&target).map_err(|e| format!("{}: {e}", target.display()))?;
    Ok(doc_source(&target.display().to_string(), &src))
}

fn extract_item_signature(line: &str) -> Option<(&'static str, String, String)> {
    let sig_part = line.split('{').next().unwrap_or(line).trim().to_string();
    let rest = line.strip_prefix("pub ")?;
    for (kw, kind) in [
        ("fn ", "fn"),
        ("async fn ", "async fn"),
        ("asm fn ", "asm fn"),
        ("struct ", "struct"),
        ("enum ", "enum"),
        ("trait ", "trait"),
        ("type ", "type"),
    ] {
        if let Some(after) = rest.strip_prefix(kw) {
            let name: String = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                return Some((kind, name, sig_part));
            }
        }
    }
    None
}

pub fn format_text(pkg: &DocPackage) -> String {
    let mut out = format!("{}\n", pkg.title);
    if !pkg.summary.is_empty() {
        out.push_str(&format!("{}\n", pkg.summary));
    }
    out.push('\n');
    for item in &pkg.items {
        out.push_str(&format!("{}\n", item.signature));
        if !item.doc.is_empty() {
            out.push_str(&format!("    {}\n", item.doc));
        }
    }
    out
}

pub fn format_markdown(pkg: &DocPackage) -> String {
    let mut out = format!("# {}\n\n", pkg.title);
    if !pkg.summary.is_empty() {
        out.push_str(&format!("{}\n\n", pkg.summary));
    }
    for item in &pkg.items {
        out.push_str(&format!("### `{}`\n\n", item.signature));
        if !item.doc.is_empty() {
            out.push_str(&format!("{}\n\n", item.doc));
        }
    }
    out
}

pub fn format_json(pkg: &DocPackage) -> String {
    let items: Vec<JsonValue> = pkg
        .items
        .iter()
        .map(|it| {
            JsonValue::from_obj([
                ("kind", JsonValue::from(it.kind.as_str())),
                ("name", JsonValue::from(it.name.as_str())),
                ("signature", JsonValue::from(it.signature.as_str())),
                ("doc", JsonValue::from(it.doc.as_str())),
                ("line", JsonValue::from(it.line)),
            ])
        })
        .collect();
    JsonValue::from_obj([
        ("title", JsonValue::from(pkg.title.as_str())),
        ("summary", JsonValue::from(pkg.summary.as_str())),
        ("items", JsonValue::Array(items)),
    ])
    .to_json_string()
}
