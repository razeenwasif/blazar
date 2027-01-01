//! Zero-dependency stdio JSON-RPC 2.0 Language Server Protocol (LSP) server for Blazar.
//! `#![forbid(unsafe_code)]`.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Component, Path, PathBuf};

use crate::fmt::format_source;
use crate::json::{self, JsonValue};
use crate::query::{QueryDb, QueryStats, normalize_path};
use crate::symbols::{self, CompletionItem, DocumentSymbolInfo, Position, Range, utf16_col};

pub const MAX_CONTENT_LENGTH: usize = 16 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 8 * 1024;
const MAX_HEADERS: usize = 64;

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
    query_db: QueryDb,
}

impl LspServer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Snapshot of tracked query counters for this LSP session.
    pub fn query_stats(&self) -> QueryStats {
        self.query_db.stats()
    }

    /// Reset tracked query counters without discarding cached query memos.
    pub fn reset_query_stats(&mut self) {
        self.query_db.reset_stats();
    }

    /// Direct mutable access to the session's tracked [`QueryDb`].
    pub fn query_db_mut(&mut self) -> &mut QueryDb {
        &mut self.query_db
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
                    self.query_db.clear_active_stack();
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
                    self.query_db.set_overlay(&path, text);
                    self.query_db.refresh_from_disk();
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
                        self.query_db.set_overlay(&path, text);
                        self.query_db.refresh_from_disk();
                        self.publish_diagnostics(writer, uri, &path, text)?;
                        self.republish_other_open_docs(writer, &path)?;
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
                        self.query_db.set_overlay(&path, text);
                    }
                    self.query_db.refresh_from_disk();
                    if let Some(text) = self.open_docs.get(&path).cloned() {
                        self.publish_diagnostics(writer, uri, &path, &text)?;
                    }
                    self.republish_other_open_docs(writer, &path)?;
                }
                Ok(())
            }
            "textDocument/didClose" => {
                if let Some(uri) = params
                    .and_then(|p| p.get("textDocument"))
                    .and_then(|td| td.get("uri"))
                    .and_then(JsonValue::as_str)
                {
                    let closed_path = uri_to_path(uri);
                    if let Some(path) = &closed_path {
                        self.open_docs.remove(path);
                        self.query_db.clear_overlay(path);
                    }
                    let notif = notification(
                        "textDocument/publishDiagnostics",
                        JsonValue::from_obj([
                            ("uri", JsonValue::from(uri)),
                            ("diagnostics", JsonValue::Array(Vec::new())),
                        ]),
                    );
                    write_message(writer, &notif)?;
                    if let Some(path) = &closed_path {
                        self.republish_other_open_docs(writer, path)?;
                    }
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

    fn republish_other_open_docs<W: Write>(
        &mut self,
        writer: &mut W,
        skip_path: &Path,
    ) -> io::Result<()> {
        let mut others: Vec<(PathBuf, String)> = self
            .open_docs
            .iter()
            .filter(|(p, _)| p.as_path() != skip_path)
            .map(|(p, t)| (p.clone(), t.clone()))
            .collect();
        others.sort_by(|a, b| a.0.cmp(&b.0));
        for (other_path, other_text) in others {
            let other_uri = path_to_uri(&other_path);
            self.publish_diagnostics(writer, &other_uri, &other_path, &other_text)?;
        }
        Ok(())
    }

    fn publish_diagnostics<W: Write>(
        &mut self,
        writer: &mut W,
        uri: &str,
        path: &Path,
        text: &str,
    ) -> io::Result<()> {
        let diags = self.compute_diagnostics(path, text);
        let notif = notification(
            "textDocument/publishDiagnostics",
            JsonValue::from_obj([
                ("uri", JsonValue::from(uri)),
                ("diagnostics", JsonValue::Array(diags)),
            ]),
        );
        write_message(writer, &notif)
    }

    fn compute_diagnostics(&mut self, path: &Path, text: &str) -> Vec<JsonValue> {
        let errors = self.document_errors(path);
        if errors.is_empty() {
            return vet_warnings_to_json(path, text);
        }
        errors
            .into_iter()
            .map(|d| {
                let message = match &d.help {
                    Some(h) => format!("{}\nhelp: {h}", d.message),
                    None => d.message.clone(),
                };
                JsonValue::from_obj([
                    ("range", range_to_json(diagnostic_range(text, &d))),
                    ("severity", JsonValue::Int(1)),
                    ("code", JsonValue::from(d.code)),
                    ("source", JsonValue::from("blazar")),
                    ("message", JsonValue::from(message)),
                ])
            })
            .collect()
    }

    // Keep file identity through publication and code actions. Never retarget a
    // dependency edit to a same-named file in the active package.
    fn document_errors(&mut self, path: &Path) -> Vec<crate::ModuleDiagnostic> {
        let norm = normalize_path(path);
        let norm_str = norm.display().to_string();
        let active = self.query_db.check_module(&norm);
        let raw_errors = if !active.is_ok() {
            active.diagnostics.clone()
        } else {
            let mut dep_errors = Vec::new();
            for dep_path in &active.imported_paths {
                let dep_checked = self.query_db.check_module(dep_path);
                if !dep_checked.is_ok() {
                    dep_errors.extend(dep_checked.diagnostics.iter().cloned());
                    break;
                }
            }
            dep_errors
        };
        raw_errors
            .into_iter()
            .map(|d| {
                if d.file == norm_str {
                    d
                } else {
                    crate::ModuleDiagnostic::new(
                        d.file.clone(),
                        d.code,
                        1,
                        format!("[{}:{}] {}", d.file, d.line, d.message),
                    )
                }
            })
            .collect()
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

    fn handle_code_action(&mut self, params: Option<&JsonValue>) -> Result<JsonValue, String> {
        let uri = params
            .and_then(|p| p.get("textDocument"))
            .and_then(|td| td.get("uri"))
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "missing textDocument.uri".to_string())?;
        let path = uri_to_path(uri).ok_or_else(|| "invalid file URI".to_string())?;
        let Some(text) = self.open_docs.get(&path).cloned() else {
            return Ok(JsonValue::Array(Vec::new()));
        };
        let mut out = Vec::new();
        if let Some(range) = params.and_then(|p| p.get("range")) {
            for d in self.document_errors(&path) {
                let Some(fix) = &d.suggested_fix else {
                    continue;
                };
                if !overlaps(range, diagnostic_range(&text, &d))? {
                    continue;
                }
                let edit = JsonValue::from_obj([
                    (
                        "range",
                        range_to_json(Range {
                            start: position(&text, fix.line, Some(fix.col)),
                            end: position(&text, fix.end_line, Some(fix.end_col)),
                        }),
                    ),
                    ("newText", JsonValue::from(fix.replacement.as_str())),
                ]);
                let mut changes = JsonValue::object();
                changes.insert(uri.to_owned(), JsonValue::Array(vec![edit]));
                out.push(JsonValue::from_obj([
                    ("title", JsonValue::from(fix.description.as_str())),
                    ("kind", JsonValue::from("quickfix")),
                    ("isPreferred", JsonValue::Bool(true)),
                    (
                        "edit",
                        JsonValue::from_obj([("changes", JsonValue::Object(changes))]),
                    ),
                ]));
            }
            if !out.is_empty() {
                return Ok(JsonValue::Array(out));
            }
        }
        // Preserve whole-document migrations when no diagnostic repair applies.
        let (rewritten, actions) = crate::fix::fix_blz_source(&path.display().to_string(), &text);
        if let Some(range) = params.and_then(|p| p.get("range")) {
            let mut matches = false;
            for action in &actions {
                let span = Range {
                    start: position(&text, action.line, Some(1)),
                    end: position(&text, action.line, None),
                };
                matches |= overlaps(range, span)?;
            }
            if !matches {
                return Ok(JsonValue::Array(out));
            }
        }
        if actions.is_empty() || rewritten == text {
            return Ok(JsonValue::Array(out));
        }
        if crate::compile(&text).is_ok() && crate::compile(&rewritten).is_err() {
            return Ok(JsonValue::Array(out));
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
                    end: end_position_of(&text),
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
        out.push(code_action);
        Ok(JsonValue::Array(out))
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

fn position(text: &str, line: usize, col: Option<usize>) -> Position {
    let idx = line.saturating_sub(1);
    let Some(raw) = text.split('\n').nth(idx) else {
        return end_position_of(text);
    };
    let line_text = raw.strip_suffix('\r').unwrap_or(raw);
    let character = line_text
        .chars()
        .take(col.unwrap_or(usize::MAX).saturating_sub(1))
        .map(char::len_utf16)
        .sum::<usize>();
    Position {
        line: idx as u32,
        character: character as u32,
    }
}

fn diagnostic_range(text: &str, d: &crate::ModuleDiagnostic) -> Range {
    Range {
        start: position(text, d.line, Some(d.col.unwrap_or(1))),
        end: position(
            text,
            if d.col.is_some() {
                d.end_line.unwrap_or(d.line)
            } else {
                d.line
            },
            d.col.and(d.end_col),
        ),
    }
}

fn overlaps(request: &JsonValue, span: Range) -> Result<bool, String> {
    let point = |key: &str| -> Option<(u64, u64)> {
        let p = request.get(key)?;
        Some((p.get("line")?.as_u64()?, p.get("character")?.as_u64()?))
    };
    let start = point("start").ok_or("invalid range.start")?;
    let end = point("end").ok_or("invalid range.end")?;
    if start > end {
        return Err("reversed range".into());
    }
    let key = |p: Position| (u64::from(p.line), u64::from(p.character));
    let (a, b) = (key(span.start), key(span.end));
    Ok(if start == end || a == b {
        start <= b && a <= end
    } else {
        start < b && a < end
    })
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
