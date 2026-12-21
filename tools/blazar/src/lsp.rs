//! Zero-dependency stdio JSON-RPC 2.0 Language Server Protocol (LSP) server for Blazar.
//! `#![forbid(unsafe_code)]`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};

use crate::fmt::format_source;
use crate::json::{self, JsonValue};
use crate::symbols::{self, CompletionItem, DocumentSymbolInfo, Position, Range, utf16_col};

pub const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;
const MAX_SCAN_FILES: usize = 128;
const MAX_SCAN_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug)]
enum ReadFrameError {
    /// Unrecoverable transport / framing corruption.
    Fatal(io::Error),
    /// Complete frame received, but body had invalid UTF-8 or malformed JSON.
    Parse(String),
}

#[derive(Debug, Default)]
pub struct LspServer {
    initialized: bool,
    shutdown_requested: bool,
    open_docs: HashMap<PathBuf, String>,
}

impl LspServer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Run the LSP server over standard input and standard output.
    /// Returns the LSP-compliant process exit code (0 after clean shutdown, 1 otherwise).
    pub fn run_stdio() -> io::Result<i32> {
        let stdin = io::stdin();
        let stdout = io::stdout();
        let mut reader = BufReader::new(stdin.lock());
        let mut writer = BufWriter::new(stdout.lock());
        let mut server = Self::new();
        server.run(&mut reader, &mut writer)
    }

    /// Run the LSP message loop over arbitrary `BufRead` / `Write` streams.
    pub fn run<R: BufRead, W: Write>(&mut self, reader: &mut R, writer: &mut W) -> io::Result<i32> {
        loop {
            let msg = match read_frame(reader) {
                Ok(Some(m)) => m,
                Ok(None) => return Ok(if self.shutdown_requested { 0 } else { 1 }),
                Err(ReadFrameError::Parse(err_msg)) => {
                    // Recoverable parse error: emit -32700 and keep serving subsequent messages.
                    write_message(writer, &error_response(JsonValue::Null, -32700, &err_msg))?;
                    continue;
                }
                Err(ReadFrameError::Fatal(e)) => {
                    let err_resp = error_response(JsonValue::Null, -32700, &e.to_string());
                    let _ = write_message(writer, &err_resp);
                    return Ok(1);
                }
            };

            let id = msg.get("id").cloned();

            // Validate JSON-RPC 2.0 envelope
            if msg.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
                if let Some(req_id) = id {
                    write_message(
                        writer,
                        &error_response(req_id, -32600, "invalid JSON-RPC version (expected 2.0)"),
                    )?;
                }
                continue;
            }

            let Some(method) = msg.get("method").and_then(JsonValue::as_str) else {
                if let Some(req_id) = id {
                    write_message(
                        writer,
                        &error_response(req_id, -32600, "missing JSON-RPC method"),
                    )?;
                }
                continue;
            };
            let params = msg.get("params");

            if method == "exit" {
                return Ok(if self.shutdown_requested { 0 } else { 1 });
            }

            // After `shutdown`, reject all requests and ignore all notifications except `exit`.
            if self.shutdown_requested {
                if let Some(req_id) = id {
                    write_message(
                        writer,
                        &error_response(req_id, -32600, "server is shutting down"),
                    )?;
                }
                continue;
            }

            // Before `initialize`, reject all requests (including `shutdown`) with -32002.
            if !self.initialized && method != "initialize" {
                if let Some(req_id) = id {
                    write_message(
                        writer,
                        &error_response(req_id, -32002, "server not initialized"),
                    )?;
                }
                continue;
            }

            // Dispatch inside panic guard so no malformed input can crash the LSP process.
            let dispatch_res = panic::catch_unwind(AssertUnwindSafe(|| {
                self.dispatch_message(method, id.clone(), params, writer)
            }));

            match dispatch_res {
                Ok(Ok(())) => {}
                Ok(Err(io_err)) => return Err(io_err),
                Err(_) => {
                    if let Some(req_id) = id {
                        write_message(
                            writer,
                            &error_response(req_id, -32603, "internal server error"),
                        )?;
                    }
                }
            }
        }
    }

    fn dispatch_message<W: Write>(
        &mut self,
        method: &str,
        id: Option<JsonValue>,
        params: Option<&JsonValue>,
        writer: &mut W,
    ) -> io::Result<()> {
        match method {
            "initialize" => {
                let Some(req_id) = id else {
                    return Ok(());
                };
                if self.initialized {
                    return write_message(
                        writer,
                        &error_response(req_id, -32600, "server already initialized"),
                    );
                }
                self.initialized = true;
                write_message(writer, &ok_response(req_id, initialize_result()))
            }
            "initialized" => Ok(()),
            "shutdown" => {
                let Some(req_id) = id else {
                    return Ok(());
                };
                self.shutdown_requested = true;
                write_message(writer, &ok_response(req_id, JsonValue::Null))
            }
            "textDocument/didOpen" => {
                if let Some(td) = params.and_then(|p| p.get("textDocument"))
                    && let (Some(uri), Some(text)) = (
                        td.get("uri").and_then(JsonValue::as_str),
                        td.get("text").and_then(JsonValue::as_str),
                    )
                    && let Some(path) = uri_to_path(uri)
                {
                    self.open_docs.insert(path.clone(), text.to_string());
                    self.publish_diagnostics(writer, uri, &path, text)?;
                }
                Ok(())
            }
            "textDocument/didChange" => {
                if let Some(p) = params {
                    let uri = p
                        .get("textDocument")
                        .and_then(|td| td.get("uri"))
                        .and_then(JsonValue::as_str);
                    let text = p
                        .get("contentChanges")
                        .and_then(JsonValue::as_array)
                        .and_then(|arr| arr.last())
                        .and_then(|c| c.get("text"))
                        .and_then(JsonValue::as_str);
                    if let (Some(uri), Some(text)) = (uri, text)
                        && let Some(path) = uri_to_path(uri)
                    {
                        self.open_docs.insert(path.clone(), text.to_string());
                        self.publish_diagnostics(writer, uri, &path, text)?;
                    }
                }
                Ok(())
            }
            "textDocument/didSave" => {
                if let Some(p) = params
                    && let Some(uri) = p
                        .get("textDocument")
                        .and_then(|td| td.get("uri"))
                        .and_then(JsonValue::as_str)
                    && let Some(path) = uri_to_path(uri)
                {
                    if let Some(text) = p.get("text").and_then(JsonValue::as_str) {
                        self.open_docs.insert(path.clone(), text.to_string());
                    }
                    if let Some(text) = self.open_docs.get(&path).cloned() {
                        self.publish_diagnostics(writer, uri, &path, &text)?;
                    }
                }
                Ok(())
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|td| td.get("uri"))
                    .and_then(JsonValue::as_str)
                {
                    if let Some(path) = uri_to_path(uri) {
                        self.open_docs.remove(&path);
                    }
                    let notif = notification(
                        "textDocument/publishDiagnostics",
                        JsonValue::from_obj([
                            ("uri", JsonValue::from(uri)),
                            ("diagnostics", JsonValue::Array(Vec::new())),
                        ]),
                    );
                    write_message(writer, &notif)?;
                }
                Ok(())
            }
            "textDocument/hover" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_hover(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            "textDocument/definition" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_definition(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            "textDocument/documentSymbol" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_document_symbol(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            "textDocument/completion" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_completion(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            "textDocument/formatting" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_formatting(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            "textDocument/codeAction" => {
                if let Some(req_id) = id {
                    let resp = match self.handle_code_action(params) {
                        Ok(val) => ok_response(req_id, val),
                        Err(msg) => error_response(req_id, -32602, &msg),
                    };
                    write_message(writer, &resp)?;
                }
                Ok(())
            }
            _ => {
                if let Some(req_id) = id {
                    write_message(
                        writer,
                        &error_response(req_id, -32601, &format!("method not found: {method}")),
                    )?;
                }
                Ok(())
            }
        }
    }

    fn publish_diagnostics<W: Write>(
        &self,
        writer: &mut W,
        uri: &str,
        path: &Path,
        text: &str,
    ) -> io::Result<()> {
        let diags = compute_diagnostics(path, text, &self.open_docs);
        let notif = notification(
            "textDocument/publishDiagnostics",
            JsonValue::from_obj([
                ("uri", JsonValue::from(uri)),
                ("diagnostics", JsonValue::Array(diags)),
            ]),
        );
        write_message(writer, &notif)
    }

    fn handle_hover(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let (path, pos) = extract_doc_pos(params)?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::Null);
        };
        let Some(info) = symbols::hover_at(&path, text, pos, &self.open_docs) else {
            return Ok(JsonValue::Null);
        };
        Ok(JsonValue::from_obj([
            (
                "contents",
                JsonValue::from_obj([
                    ("kind", JsonValue::from("markdown")),
                    ("value", JsonValue::from(info.markdown)),
                ]),
            ),
            ("range", range_to_json(info.range)),
        ]))
    }

    fn handle_definition(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let (path, pos) = extract_doc_pos(params)?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::Null);
        };
        let Some(loc) = symbols::goto_definition(&path, text, pos, &self.open_docs) else {
            return Ok(JsonValue::Null);
        };
        Ok(JsonValue::from_obj([
            ("uri", JsonValue::from(path_to_uri(&loc.path))),
            ("range", range_to_json(loc.range)),
        ]))
    }

    fn handle_document_symbol(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let uri = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing textDocument.uri".to_string())?;
        let path = uri_to_path(uri).ok_or_else(|| "invalid file URI".to_string())?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let syms = symbols::document_symbols(text);
        Ok(JsonValue::Array(
            syms.into_iter().map(doc_symbol_to_json).collect(),
        ))
    }

    fn handle_completion(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let (path, pos) = extract_doc_pos(params)?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::from_obj([
                ("isIncomplete", JsonValue::Bool(false)),
                ("items", JsonValue::Array(Vec::new())),
            ]));
        };
        let items = symbols::completions_at(&path, text, pos, &self.open_docs);
        Ok(JsonValue::from_obj([
            ("isIncomplete", JsonValue::Bool(false)),
            (
                "items",
                JsonValue::Array(items.into_iter().map(completion_to_json).collect()),
            ),
        ]))
    }

    fn handle_code_action(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let uri = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing textDocument.uri".to_string())?;
        let path = uri_to_path(uri).ok_or_else(|| "invalid file URI".to_string())?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let (rewritten, actions) = crate::fix::fix_blz_source(&path.display().to_string(), text);
        if actions.is_empty() || rewritten == *text {
            return Ok(JsonValue::Array(Vec::new()));
        }
        if crate::compile(text).is_ok() && crate::compile(&rewritten).is_err() {
            return Ok(JsonValue::Array(Vec::new()));
        }
        let codes: Vec<&str> = actions.iter().map(|a| a.code).collect();
        let title = format!(
            "Blazar fix: apply {} fix(es) ({})",
            actions.len(),
            codes.join(", ")
        );
        let edit = JsonValue::from_obj([
            (
                "range",
                range_to_json(Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: end_position_of(text),
                }),
            ),
            ("newText", JsonValue::from(rewritten)),
        ]);
        let mut changes = JsonValue::object();
        changes.insert(uri.to_string(), JsonValue::Array(vec![edit]));
        let code_action = JsonValue::from_obj([
            ("title", JsonValue::from(title)),
            ("kind", JsonValue::from("quickfix")),
            ("isPreferred", JsonValue::Bool(true)),
            (
                "edit",
                JsonValue::from_obj([("changes", JsonValue::Object(changes))]),
            ),
        ]);
        Ok(JsonValue::Array(vec![code_action]))
    }

    fn handle_formatting(&self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let uri = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing textDocument.uri".to_string())?;
        let path = uri_to_path(uri).ok_or_else(|| "invalid file URI".to_string())?;
        let Some(text) = self.open_docs.get(&path) else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let formatted = format_source(text);
        if formatted == *text {
            return Ok(JsonValue::Array(Vec::new()));
        }
        let end_pos = end_position_of(text);
        let edit = JsonValue::from_obj([
            (
                "range",
                range_to_json(Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: end_pos,
                }),
            ),
            ("newText", JsonValue::from(formatted)),
        ]);
        Ok(JsonValue::Array(vec![edit]))
    }
}

fn initialize_result() -> JsonValue {
    JsonValue::from_obj([
        (
            "capabilities",
            JsonValue::from_obj([
                ("textDocumentSync", JsonValue::Int(1)), // Full document sync
                ("hoverProvider", JsonValue::Bool(true)),
                ("definitionProvider", JsonValue::Bool(true)),
                ("documentSymbolProvider", JsonValue::Bool(true)),
                ("documentFormattingProvider", JsonValue::Bool(true)),
                ("codeActionProvider", JsonValue::Bool(true)),
                (
                    "completionProvider",
                    JsonValue::from_obj([(
                        "triggerCharacters",
                        JsonValue::Array(vec![JsonValue::from("."), JsonValue::from(":")]),
                    )]),
                ),
            ]),
        ),
        (
            "serverInfo",
            JsonValue::from_obj([
                ("name", JsonValue::from("blazar-lsp")),
                ("version", JsonValue::from(env!("CARGO_PKG_VERSION"))),
            ]),
        ),
    ])
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false)
}

/// Locate an enclosing `blazar.toml` or crate root (`main.blz` / `lib.blz`) walking up at most 6 dirs.
fn find_project_root(
    path: &Path,
    open_docs: &HashMap<PathBuf, String>,
) -> Option<(PathBuf, String, bool)> {
    let mut probe = path.parent()?.to_path_buf();
    for _ in 0..6 {
        let manifest = probe.join("blazar.toml");
        if is_regular_file(&manifest) {
            return Some((probe, "blazar.toml".to_string(), true));
        }
        for root_file in ["main.blz", "lib.blz"] {
            let cand = probe.join(root_file);
            if open_docs.contains_key(&cand) || is_regular_file(&cand) {
                return Some((probe, root_file.to_string(), false));
            }
        }
        let Some(parent) = probe.parent() else { break };
        probe = parent.to_path_buf();
    }
    None
}

fn compute_diagnostics(
    path: &Path,
    text: &str,
    open_docs: &HashMap<PathBuf, String>,
) -> Vec<JsonValue> {
    let has_modules = text.lines().any(|l| {
        let t = l.trim_start();
        t.starts_with("mod ")
            || t.starts_with("pub mod ")
            || t.starts_with("pub use ")
            || (t.starts_with("use ") && !t.starts_with("use std::"))
    });

    if let Some((root_dir, root_entry, is_manifest)) = find_project_root(path, open_docs) {
        let rel_current = path
            .strip_prefix(&root_dir)
            .ok()
            .and_then(|p| p.to_str())
            .map(|s| s.replace('\\', "/"));

        // If this is a `blazar.toml` project and no unsaved open buffers diverge from disk,
        // use `compile_project` directly so external dependencies resolve identically to CLI.
        if is_manifest {
            let all_match_disk = open_docs.iter().all(|(p, content)| {
                !p.starts_with(&root_dir)
                    || fs::read_to_string(p)
                        .map(|d| d == *content)
                        .unwrap_or(false)
            });
            if all_match_disk {
                return match crate::compile_project(&root_dir.join(&root_entry)) {
                    Ok(_) => Vec::new(),
                    Err(d) => vec![map_module_diag(text, rel_current.as_deref(), d)],
                };
            }
        }

        if has_modules || rel_current.as_deref() != Some(&root_entry) {
            let entry_name = if is_manifest {
                "main.blz".to_string()
            } else {
                root_entry
            };
            let files = collect_bounded_overlay(&root_dir, path, text, open_docs);
            if files.contains_key(&entry_name) {
                return match crate::compile_modules(&entry_name, &files) {
                    Ok(_) => Vec::new(),
                    Err(d) => vec![map_module_diag(text, rel_current.as_deref(), d)],
                };
            }
        }
    } else if has_modules
        && let (Some(dir), Some(root_name)) =
            (path.parent(), path.file_name().and_then(|n| n.to_str()))
    {
        let files = collect_bounded_overlay(dir, path, text, open_docs);
        return match crate::compile_modules(root_name, &files) {
            Ok(_) => Vec::new(),
            Err(d) => vec![map_module_diag(text, Some(root_name), d)],
        };
    }

    match crate::compile(text) {
        Ok(_) => vet_warnings_to_json(path, text),
        Err(d) => vec![diag_to_json(
            text,
            d.line.saturating_sub(1),
            d.code,
            &d.message,
        )],
    }
}

fn map_module_diag(text: &str, rel_current: Option<&str>, d: crate::ModuleDiagnostic) -> JsonValue {
    let matches_current =
        rel_current.is_some_and(|rc| d.file == rc || d.file.ends_with(&format!("/{rc}")));
    let line_idx = if matches_current {
        d.line.saturating_sub(1)
    } else {
        0
    };
    let msg = if matches_current {
        d.message
    } else {
        format!("[{}:{}] {}", d.file, d.line, d.message)
    };
    diag_to_json(text, line_idx, d.code, &msg)
}

fn collect_bounded_overlay(
    root_dir: &Path,
    active_path: &Path,
    active_text: &str,
    open_docs: &HashMap<PathBuf, String>,
) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut total_bytes = 0usize;

    if root_dir.is_dir() {
        collect_dir_blz(root_dir, root_dir, 0, &mut files, &mut total_bytes);
    }

    for (doc_path, doc_src) in open_docs {
        if let Ok(rel) = doc_path.strip_prefix(root_dir)
            && let Some(rel_str) = rel.to_str()
        {
            files.insert(rel_str.replace('\\', "/"), doc_src.clone());
        }
    }
    if let Ok(rel) = active_path.strip_prefix(root_dir)
        && let Some(rel_str) = rel.to_str()
    {
        files.insert(rel_str.replace('\\', "/"), active_text.to_string());
    }
    files
}

fn collect_dir_blz(
    root: &Path,
    dir: &Path,
    depth: usize,
    out: &mut BTreeMap<String, String>,
    total_bytes: &mut usize,
) {
    if depth > 4 || out.len() >= MAX_SCAN_FILES || *total_bytes >= MAX_SCAN_BYTES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_SCAN_FILES || *total_bytes >= MAX_SCAN_BYTES {
            break;
        }
        let p = entry.path();
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "target" | ".git" | "node_modules" | ".local-data") {
                continue;
            }
            collect_dir_blz(root, &p, depth + 1, out, total_bytes);
        } else if meta.is_file() && p.extension().and_then(|e| e.to_str()) == Some("blz") {
            let len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
            if *total_bytes + len > MAX_SCAN_BYTES {
                continue;
            }
            if let (Ok(rel), Ok(src)) = (p.strip_prefix(root), fs::read_to_string(&p))
                && let Some(rel_str) = rel.to_str()
            {
                *total_bytes += src.len();
                out.insert(rel_str.replace('\\', "/"), src);
            }
        }
    }
}

fn vet_warnings_to_json(path: &Path, text: &str) -> Vec<JsonValue> {
    let Ok(warns) = crate::vet::vet_source(&path.display().to_string(), text) else {
        return Vec::new();
    };
    warns
        .into_iter()
        .map(|w| {
            let line_idx = w.line.saturating_sub(1);
            let line_len = text
                .lines()
                .nth(line_idx)
                .map(|l| l.encode_utf16().count() as u32)
                .unwrap_or(1)
                .max(1);
            JsonValue::from_obj([
                (
                    "range",
                    range_to_json(Range {
                        start: Position {
                            line: line_idx as u32,
                            character: 0,
                        },
                        end: Position {
                            line: line_idx as u32,
                            character: line_len,
                        },
                    }),
                ),
                ("severity", JsonValue::Int(2)),
                ("code", JsonValue::from(w.code)),
                ("source", JsonValue::from("blazar-vet")),
                ("message", JsonValue::from(w.message)),
            ])
        })
        .collect()
}

fn diag_to_json(text: &str, line_idx: usize, code: &str, message: &str) -> JsonValue {
    let lines: Vec<&str> = text.lines().collect();
    let clamped_line = if lines.is_empty() {
        0
    } else {
        line_idx.min(lines.len() - 1)
    };
    let line_text = lines.get(clamped_line).copied().unwrap_or("");
    let end_col = utf16_col(line_text, line_text.len());
    let range = Range {
        start: Position {
            line: u32::try_from(clamped_line).unwrap_or(u32::MAX),
            character: 0,
        },
        end: Position {
            line: u32::try_from(clamped_line).unwrap_or(u32::MAX),
            character: end_col,
        },
    };
    JsonValue::from_obj([
        ("range", range_to_json(range)),
        ("severity", JsonValue::Int(1)),
        ("code", JsonValue::from(code)),
        ("source", JsonValue::from("blazar")),
        ("message", JsonValue::from(message)),
    ])
}

fn extract_doc_pos(params: Option<&JsonValue>) -> Result<(PathBuf, Position), String> {
    let p = params.ok_or_else(|| "missing params".to_string())?;
    let uri = p
        .get("textDocument")
        .and_then(|td| td.get("uri"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing textDocument.uri".to_string())?;
    let pos_obj = p
        .get("position")
        .ok_or_else(|| "missing position".to_string())?;
    let line = pos_obj
        .get("line")
        .and_then(JsonValue::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "invalid position.line".to_string())?;
    let character = pos_obj
        .get("character")
        .and_then(JsonValue::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| "invalid position.character".to_string())?;
    let path = uri_to_path(uri).ok_or_else(|| "invalid file URI".to_string())?;
    Ok((path, Position { line, character }))
}

fn end_position_of(text: &str) -> Position {
    if text.is_empty() {
        return Position {
            line: 0,
            character: 0,
        };
    }
    let parts: Vec<&str> = text.split('\n').collect();
    let last_idx = parts.len() - 1;
    let last_line = parts[last_idx]
        .strip_suffix('\r')
        .unwrap_or(parts[last_idx]);
    Position {
        line: u32::try_from(last_idx).unwrap_or(u32::MAX),
        character: utf16_col(last_line, last_line.len()),
    }
}

fn range_to_json(r: Range) -> JsonValue {
    JsonValue::from_obj([
        (
            "start",
            JsonValue::from_obj([
                ("line", JsonValue::from(r.start.line)),
                ("character", JsonValue::from(r.start.character)),
            ]),
        ),
        (
            "end",
            JsonValue::from_obj([
                ("line", JsonValue::from(r.end.line)),
                ("character", JsonValue::from(r.end.character)),
            ]),
        ),
    ])
}

fn doc_symbol_to_json(sym: DocumentSymbolInfo) -> JsonValue {
    let mut map = JsonValue::object();
    map.insert("name".into(), JsonValue::from(sym.name));
    map.insert("detail".into(), JsonValue::from(sym.detail));
    map.insert("kind".into(), JsonValue::Int(sym.kind.lsp_kind()));
    map.insert("range".into(), range_to_json(sym.range));
    map.insert("selectionRange".into(), range_to_json(sym.selection_range));
    if !sym.children.is_empty() {
        map.insert(
            "children".into(),
            JsonValue::Array(sym.children.into_iter().map(doc_symbol_to_json).collect()),
        );
    }
    JsonValue::Object(map)
}

fn completion_to_json(item: CompletionItem) -> JsonValue {
    let mut map = JsonValue::object();
    map.insert("label".into(), JsonValue::from(item.label));
    map.insert("kind".into(), JsonValue::Int(item.kind.lsp_kind()));
    map.insert("detail".into(), JsonValue::from(item.detail));
    if let Some(doc) = item.documentation {
        map.insert("documentation".into(), JsonValue::from(doc));
    }
    JsonValue::Object(map)
}

fn ok_response(id: JsonValue, result: JsonValue) -> JsonValue {
    JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id),
        ("result", result),
    ])
}

fn error_response(id: JsonValue, code: i64, message: &str) -> JsonValue {
    JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("id", id),
        (
            "error",
            JsonValue::from_obj([
                ("code", JsonValue::Int(code)),
                ("message", JsonValue::from(message)),
            ]),
        ),
    ])
}

fn notification(method: &str, params: JsonValue) -> JsonValue {
    JsonValue::from_obj([
        ("jsonrpc", JsonValue::from("2.0")),
        ("method", JsonValue::from(method)),
        ("params", params),
    ])
}

// ---------------------------------------------------------------- Framing & URI helpers

/// Read one header line up to `MAX_HEADER_LINE_BYTES` without unbounded allocation.
fn read_bounded_header_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP header line",
            ));
        }
        if let Some(nl_pos) = available.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            if buf.len() + take > MAX_HEADER_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "LSP header line exceeds 8 KiB limit",
                ));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            let s = String::from_utf8(buf)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 LSP header"))?;
            return Ok(Some(s));
        }
        let avail_len = available.len();
        if buf.len() + avail_len > MAX_HEADER_LINE_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LSP header line exceeds 8 KiB limit",
            ));
        }
        buf.extend_from_slice(available);
        reader.consume(avail_len);
    }
}

fn read_frame<R: BufRead>(reader: &mut R) -> Result<Option<JsonValue>, ReadFrameError> {
    let mut content_length: Option<usize> = None;
    let mut header_count = 0usize;

    loop {
        let Some(line) = read_bounded_header_line(reader).map_err(ReadFrameError::Fatal)? else {
            if header_count == 0 {
                return Ok(None);
            }
            return Err(ReadFrameError::Fatal(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "EOF while reading LSP headers",
            )));
        };
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if header_count > 0 {
                break;
            }
            continue;
        }
        header_count += 1;
        if header_count > MAX_HEADERS {
            return Err(ReadFrameError::Fatal(io::Error::new(
                io::ErrorKind::InvalidData,
                "too many LSP headers",
            )));
        }
        if let Some((k, v)) = trimmed.split_once(':')
            && k.trim().eq_ignore_ascii_case("content-length")
        {
            if content_length.is_some() {
                return Err(ReadFrameError::Fatal(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "duplicate Content-Length header",
                )));
            }
            let val_str = v.trim();
            if val_str.is_empty() || !val_str.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ReadFrameError::Fatal(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Content-Length header",
                )));
            }
            let len = val_str.parse::<usize>().map_err(|_| {
                ReadFrameError::Fatal(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Content-Length overflow",
                ))
            })?;
            if len > MAX_CONTENT_LENGTH {
                return Err(ReadFrameError::Fatal(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Content-Length exceeds 16 MiB limit",
                )));
            }
            content_length = Some(len);
        }
    }

    let len = content_length.ok_or_else(|| {
        ReadFrameError::Fatal(io::Error::new(
            io::ErrorKind::InvalidData,
            "missing Content-Length header",
        ))
    })?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).map_err(ReadFrameError::Fatal)?;

    let body = String::from_utf8(buf)
        .map_err(|_| ReadFrameError::Parse("LSP body is not valid UTF-8".into()))?;
    let val =
        json::parse(&body).map_err(|e| ReadFrameError::Parse(format!("invalid JSON: {e}")))?;
    Ok(Some(val))
}

pub fn read_message<R: BufRead>(reader: &mut R) -> io::Result<Option<JsonValue>> {
    match read_frame(reader) {
        Ok(v) => Ok(v),
        Err(ReadFrameError::Fatal(e)) => Err(e),
        Err(ReadFrameError::Parse(msg)) => Err(io::Error::new(io::ErrorKind::InvalidData, msg)),
    }
}

pub fn write_message<W: Write>(writer: &mut W, msg: &JsonValue) -> io::Result<()> {
    let body = msg.to_json_string();
    write!(writer, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    writer.flush()
}

/// Strictly parse a local `file://` URI (`file:///...` or `file://localhost/...`),
/// rejecting remote authorities, malformed percent-escapes, and `..` traversal segments.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let after_scheme = uri.strip_prefix("file://")?;
    let raw_path = if after_scheme.starts_with('/') {
        after_scheme
    } else if after_scheme.starts_with("localhost/") {
        // Re-include the leading '/'
        &after_scheme["localhost".len()..]
    } else {
        return None;
    };
    let decoded = percent_decode(raw_path)?;
    if decoded.contains('\0') {
        return None;
    }
    let path = PathBuf::from(&decoded);
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return None;
        }
    }
    Some(path)
}

pub fn path_to_uri(path: &Path) -> String {
    let s = path.to_string_lossy();
    let mut out = String::from("file://");
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'~' | b':') {
            out.push(*b as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            let val = u8::from_str_radix(hex, 16).ok()?;
            out.push(val);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}
