//! Resilient, fault-tolerant Blazar symbol indexer & workspace analyzer for LSP.
//! Zero external dependencies, `#![forbid(unsafe_code)]`.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub line: u32,
    pub character: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub start: Position,
    pub end: Position,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub path: PathBuf,
    pub range: Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolKind {
    Module,
    Struct,
    LinearStruct,
    Enum,
    EnumMember,
    Trait,
    Function,
    AsyncFunction,
    ConsumeFunction,
    Method,
    Field,
    Variable,
    Parameter,
}

impl SymbolKind {
    /// Standard LSP `SymbolKind` numeric code.
    pub fn lsp_kind(self) -> i64 {
        match self {
            Self::Module => 2,
            Self::Struct | Self::LinearStruct => 23,
            Self::Enum => 10,
            Self::EnumMember => 22,
            Self::Trait => 11,
            Self::Function | Self::AsyncFunction | Self::ConsumeFunction => 12,
            Self::Method => 6,
            Self::Field => 8,
            Self::Variable | Self::Parameter => 13,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Module => "module",
            Self::Struct => "struct",
            Self::LinearStruct => "linear struct",
            Self::Enum => "enum",
            Self::EnumMember => "variant",
            Self::Trait => "trait",
            Self::Function => "fn",
            Self::AsyncFunction => "async fn",
            Self::ConsumeFunction => "consume fn",
            Self::Method => "method",
            Self::Field => "field",
            Self::Variable => "let",
            Self::Parameter => "param",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSymbolInfo {
    pub name: String,
    pub detail: String,
    pub kind: SymbolKind,
    pub range: Range,
    pub selection_range: Range,
    pub children: Vec<DocumentSymbolInfo>,
    pub public: bool,
    pub doc: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoverInfo {
    pub markdown: String,
    pub range: Range,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Keyword,
    Type,
    Function,
    Method,
    Field,
    Variable,
    Module,
    Snippet,
}

impl CompletionKind {
    /// Standard LSP `CompletionItemKind` numeric code.
    pub fn lsp_kind(self) -> i64 {
        match self {
            Self::Keyword => 14,
            Self::Type => 22,
            Self::Function => 3,
            Self::Method => 2,
            Self::Field => 5,
            Self::Variable => 6,
            Self::Module => 9,
            Self::Snippet => 15,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletionItem {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: String,
    pub documentation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModDeclInfo {
    pub name: String,
    pub public: bool,
    pub range: Range,
    pub name_range: Range,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseDeclInfo {
    pub path: Vec<String>,
    pub alias: Option<String>,
    pub public: bool,
    pub range: Range,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalBinding {
    pub name: String,
    pub ty: Option<String>,
    pub mutable: bool,
    pub is_param: bool,
    pub range: Range,
    pub scope_start_line: u32,
    pub scope_end_line: u32,
}

#[derive(Debug, Clone)]
pub struct DocumentIndex {
    pub symbols: Vec<DocumentSymbolInfo>,
    pub mods: Vec<ModDeclInfo>,
    pub uses: Vec<UseDeclInfo>,
    pub locals: Vec<LocalBinding>,
    pub struct_fields: BTreeMap<String, Vec<(String, String)>>,
    pub impl_methods: BTreeMap<String, Vec<(String, String)>>,
}

/// Convert a byte offset within a single line into a 0-based UTF-16 code-unit column.
pub fn utf16_col(line_text: &str, byte_offset: usize) -> u32 {
    let clamped = byte_offset.min(line_text.len());
    let mut end = clamped;
    while end > 0 && !line_text.is_char_boundary(end) {
        end -= 1;
    }
    let units: usize = line_text[..end].chars().map(char::len_utf16).sum();
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// Convert a 0-based UTF-16 column within a line into a valid UTF-8 byte offset.
pub fn byte_offset_from_utf16(line_text: &str, utf16_col: u32) -> usize {
    let target = utf16_col as usize;
    let mut units = 0usize;
    for (byte_idx, ch) in line_text.char_indices() {
        if units >= target {
            return byte_idx;
        }
        units += ch.len_utf16();
    }
    line_text.len()
}

fn line_range(line_idx: usize, line_text: &str) -> Range {
    let line = u32::try_from(line_idx).unwrap_or(u32::MAX);
    Range {
        start: Position { line, character: 0 },
        end: Position {
            line,
            character: utf16_col(line_text, line_text.len()),
        },
    }
}

fn name_range_on_line(line_idx: usize, line_text: &str, name: &str, search_from: usize) -> Range {
    let line = u32::try_from(line_idx).unwrap_or(u32::MAX);
    let from = search_from.min(line_text.len());
    if let Some(rel) = line_text[from..].find(name) {
        let start_b = from + rel;
        let end_b = start_b + name.len();
        return Range {
            start: Position {
                line,
                character: utf16_col(line_text, start_b),
            },
            end: Position {
                line,
                character: utf16_col(line_text, end_b),
            },
        };
    }
    line_range(line_idx, line_text)
}

fn strip_comments_on_line(line: &str, block_depth: &mut usize) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if *block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                *block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                *block_depth -= 1;
                i += 2;
            } else {
                let ch = line[i..].chars().next().unwrap();
                i += ch.len_utf8();
            }
            continue;
        }
        if esc {
            esc = false;
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'"' {
            in_str = true;
            out.push('"');
            i += 1;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            *block_depth = 1;
            i += 2;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            break;
        } else {
            let ch = line[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn strip_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if esc {
            esc = false;
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn count_brace_delta(code: &str) -> i32 {
    let bytes = code.as_bytes();
    let mut in_str = false;
    let mut esc = false;
    let mut delta = 0i32;
    for &b in bytes {
        if esc {
            esc = false;
            continue;
        }
        if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => delta += 1,
            b'}' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '_'
}

fn read_ident(s: &str) -> Option<&str> {
    let s = s.trim_start();
    let first = s.chars().next()?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        return None;
    }
    let len = s
        .char_indices()
        .take_while(|&(_, c)| is_ident_char(c))
        .last()
        .map(|(idx, c)| idx + c.len_utf8())
        .unwrap_or(0);
    if len == 0 { None } else { Some(&s[..len]) }
}

fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut paren = 0usize;
    let mut brace = 0usize;
    let mut angle = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '(' => paren += 1,
            ')' => paren = paren.saturating_sub(1),
            '{' => brace += 1,
            '}' => brace = brace.saturating_sub(1),
            '<' => angle += 1,
            '>' => angle = angle.saturating_sub(1),
            ',' if paren == 0 && brace == 0 && angle == 0 => {
                parts.push(&s[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    if start < s.len() {
        parts.push(&s[start..]);
    }
    parts
}

fn find_block_end(lines: &[&str], start_line: usize) -> usize {
    let mut depth = 0i32;
    let mut saw_open = false;
    for (idx, raw) in lines.iter().enumerate().skip(start_line) {
        let code = strip_line_comment(raw);
        let opens = code.chars().filter(|&c| c == '{').count();
        if opens > 0 {
            saw_open = true;
        }
        depth += count_brace_delta(code);
        if saw_open && depth <= 0 {
            return idx;
        }
        if !saw_open && code.trim_end().ends_with(';') {
            return idx;
        }
    }
    lines.len().saturating_sub(1)
}

fn collect_leading_doc(lines: &[&str], decl_line: usize) -> Option<String> {
    let mut docs = Vec::new();
    let mut i = decl_line;
    while i > 0 {
        i -= 1;
        let t = lines[i].trim();
        if let Some(rest) = t.strip_prefix("///") {
            docs.push(rest.trim().to_string());
        } else if let Some(rest) = t.strip_prefix("//") {
            docs.push(rest.trim().to_string());
        } else {
            break;
        }
    }
    if docs.is_empty() {
        None
    } else {
        docs.reverse();
        Some(docs.join("\n"))
    }
}

/// Parse a Blazar document fault-tolerantly into a `DocumentIndex`.
pub fn parse_document(source: &str) -> DocumentIndex {
    let lines: Vec<&str> = source.lines().collect();
    let mut symbols = Vec::new();
    let mut mods = Vec::new();
    let mut uses = Vec::new();
    let mut locals = Vec::new();
    let mut struct_fields: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut impl_methods: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();

    let mut depth = 0i32;
    let mut block_comment_depth = 0usize;
    let mut i = 0usize;

    while i < lines.len() {
        let raw = lines[i];
        let cleaned = strip_comments_on_line(raw, &mut block_comment_depth);
        let code = cleaned.trim();

        if depth == 0 && !code.is_empty() {
            // mod / pub mod
            if let Some((public, rest)) = strip_pub_keyword(code, "mod ") {
                if let Some(name) = read_ident(rest) {
                    let end_line = if code.contains('{') {
                        find_block_end(&lines, i)
                    } else {
                        i
                    };
                    let full_range = make_span(&lines, i, end_line);
                    let sel_range =
                        name_range_on_line(i, raw, name, raw.find("mod ").unwrap_or(0) + 4);
                    mods.push(ModDeclInfo {
                        name: name.to_string(),
                        public,
                        range: full_range,
                        name_range: sel_range,
                    });
                    symbols.push(DocumentSymbolInfo {
                        name: name.to_string(),
                        detail: if public {
                            format!("pub mod {name}")
                        } else {
                            format!("mod {name}")
                        },
                        kind: SymbolKind::Module,
                        range: full_range,
                        selection_range: sel_range,
                        children: Vec::new(),
                        public,
                        doc: collect_leading_doc(&lines, i),
                    });
                }
            }
            // use / pub use
            else if let Some((public, rest)) = strip_pub_keyword(code, "use ") {
                parse_use_line(rest, public, i, raw, &mut uses);
            }
            // struct / linear struct / row / snapshot
            else if let Some((public, kind, kw, rest)) = parse_struct_header(code) {
                if let Some(name) = read_ident(rest) {
                    let end_line = find_block_end(&lines, i);
                    let full_range = make_span(&lines, i, end_line);
                    let kw_pos = raw.find(kw).map(|p| p + kw.len()).unwrap_or(0);
                    let sel_range = name_range_on_line(i, raw, name, kw_pos);
                    let mut children = Vec::new();
                    let mut fields_list = Vec::new();
                    for (fl_idx, fl_raw) in lines.iter().enumerate().take(end_line).skip(i + 1) {
                        let fc = strip_line_comment(fl_raw).trim();
                        if fc.is_empty() || fc == "{" || fc == "}" || fc.starts_with("region ") {
                            continue;
                        }
                        if let Some((f_pub, fname, fty)) = parse_field_decl(fc) {
                            let f_sel = name_range_on_line(fl_idx, fl_raw, &fname, 0);
                            fields_list.push((fname.clone(), fty.clone()));
                            children.push(DocumentSymbolInfo {
                                name: fname,
                                detail: fty,
                                kind: SymbolKind::Field,
                                range: line_range(fl_idx, fl_raw),
                                selection_range: f_sel,
                                children: Vec::new(),
                                public: f_pub,
                                doc: collect_leading_doc(&lines, fl_idx),
                            });
                        }
                    }
                    struct_fields.insert(name.to_string(), fields_list);
                    let header_sig = code.split('{').next().unwrap_or(code).trim().to_string();
                    symbols.push(DocumentSymbolInfo {
                        name: name.to_string(),
                        detail: header_sig,
                        kind,
                        range: full_range,
                        selection_range: sel_range,
                        children,
                        public,
                        doc: collect_leading_doc(&lines, i),
                    });
                }
            }
            // enum / pub enum
            else if let Some((public, rest)) = strip_pub_keyword(code, "enum ") {
                if let Some(name) = read_ident(rest) {
                    let end_line = find_block_end(&lines, i);
                    let full_range = make_span(&lines, i, end_line);
                    let kw_pos = raw.find("enum ").map(|p| p + 5).unwrap_or(0);
                    let sel_range = name_range_on_line(i, raw, name, kw_pos);
                    let mut children = Vec::new();
                    if end_line == i {
                        if let Some(open) = code.find('{') {
                            let inner = code[open + 1..].trim();
                            let inner = inner.strip_suffix('}').unwrap_or(inner);
                            let mut search_from = raw.find('{').map(|p| p + 1).unwrap_or(0);
                            for seg in split_top_level_commas(inner) {
                                let seg_trim = seg.trim();
                                if let Some(vname) = read_ident(seg_trim) {
                                    let v_sel = name_range_on_line(i, raw, vname, search_from);
                                    if let Some(rel) = raw[search_from..].find(vname) {
                                        search_from += rel + vname.len();
                                    }
                                    children.push(DocumentSymbolInfo {
                                        name: vname.to_string(),
                                        detail: seg_trim.to_string(),
                                        kind: SymbolKind::EnumMember,
                                        range: v_sel,
                                        selection_range: v_sel,
                                        children: Vec::new(),
                                        public,
                                        doc: None,
                                    });
                                }
                            }
                        }
                    } else {
                        let mut nested_depth = 0usize;
                        for (vl_idx, vl_raw) in lines.iter().enumerate().take(end_line).skip(i + 1)
                        {
                            let vc = strip_line_comment(vl_raw).trim();
                            if vc.is_empty() || vc == "{" || vc == "}" {
                                if vc == "{" {
                                    nested_depth += 1;
                                } else if vc == "}" {
                                    nested_depth = nested_depth.saturating_sub(1);
                                }
                                continue;
                            }
                            if nested_depth == 0 {
                                let mut search_from = 0usize;
                                for seg in split_top_level_commas(vc) {
                                    let seg_trim = seg.trim();
                                    if let Some(vname) = read_ident(seg_trim) {
                                        let v_sel =
                                            name_range_on_line(vl_idx, vl_raw, vname, search_from);
                                        if let Some(rel) = vl_raw[search_from..].find(vname) {
                                            search_from += rel + vname.len();
                                        }
                                        children.push(DocumentSymbolInfo {
                                            name: vname.to_string(),
                                            detail: seg_trim.to_string(),
                                            kind: SymbolKind::EnumMember,
                                            range: line_range(vl_idx, vl_raw),
                                            selection_range: v_sel,
                                            children: Vec::new(),
                                            public,
                                            doc: collect_leading_doc(&lines, vl_idx),
                                        });
                                    }
                                }
                            }
                            for ch in vc.chars() {
                                if ch == '{' {
                                    nested_depth += 1;
                                } else if ch == '}' {
                                    nested_depth = nested_depth.saturating_sub(1);
                                }
                            }
                        }
                    }
                    let header_sig = code.split('{').next().unwrap_or(code).trim().to_string();
                    symbols.push(DocumentSymbolInfo {
                        name: name.to_string(),
                        detail: header_sig,
                        kind: SymbolKind::Enum,
                        range: full_range,
                        selection_range: sel_range,
                        children,
                        public,
                        doc: collect_leading_doc(&lines, i),
                    });
                }
            }
            // trait / [linear] trait
            else if let Some((public, rest)) = parse_trait_header(code) {
                if let Some(name) = read_ident(rest) {
                    let end_line = find_block_end(&lines, i);
                    let full_range = make_span(&lines, i, end_line);
                    let kw_pos = raw.find("trait ").map(|p| p + 6).unwrap_or(0);
                    let sel_range = name_range_on_line(i, raw, name, kw_pos);
                    let mut children = Vec::new();
                    for (ml_idx, ml_raw) in lines.iter().enumerate().take(end_line).skip(i + 1) {
                        let mc = strip_line_comment(ml_raw).trim();
                        if let Some((m_pub, m_kind, m_name, m_sig)) = parse_fn_header(mc) {
                            let m_sel = name_range_on_line(ml_idx, ml_raw, &m_name, 0);
                            children.push(DocumentSymbolInfo {
                                name: m_name,
                                detail: m_sig,
                                kind: if m_kind == SymbolKind::Function {
                                    SymbolKind::Method
                                } else {
                                    m_kind
                                },
                                range: line_range(ml_idx, ml_raw),
                                selection_range: m_sel,
                                children: Vec::new(),
                                public: m_pub,
                                doc: collect_leading_doc(&lines, ml_idx),
                            });
                        }
                    }
                    let header_sig = code.split('{').next().unwrap_or(code).trim().to_string();
                    symbols.push(DocumentSymbolInfo {
                        name: name.to_string(),
                        detail: header_sig,
                        kind: SymbolKind::Trait,
                        range: full_range,
                        selection_range: sel_range,
                        children,
                        public,
                        doc: collect_leading_doc(&lines, i),
                    });
                }
            }
            // impl block
            else if is_impl_header(code) {
                let end_line = find_block_end(&lines, i);
                let target_type = extract_impl_target_type(code);
                let mut j = i + 1;
                while j < end_line {
                    let ml_raw = lines[j];
                    let mc = strip_line_comment(ml_raw).trim();
                    if let Some((m_pub, m_kind, m_name, m_sig)) = parse_fn_header(mc) {
                        let m_end = find_block_end(&lines, j);
                        let m_sel = name_range_on_line(j, ml_raw, &m_name, 0);
                        extract_fn_locals(&lines, j, m_end, &mut locals);
                        if let Some(ref ty_name) = target_type {
                            impl_methods
                                .entry(ty_name.clone())
                                .or_default()
                                .push((m_name.clone(), m_sig.clone()));
                        }
                        symbols.push(DocumentSymbolInfo {
                            name: match &target_type {
                                Some(t) => format!("{t}::{m_name}"),
                                None => m_name,
                            },
                            detail: m_sig,
                            kind: if m_kind == SymbolKind::Function {
                                SymbolKind::Method
                            } else {
                                m_kind
                            },
                            range: make_span(&lines, j, m_end),
                            selection_range: m_sel,
                            children: Vec::new(),
                            public: m_pub,
                            doc: collect_leading_doc(&lines, j),
                        });
                        j = m_end + 1;
                        continue;
                    }
                    j += 1;
                }
            }
            // top-level fn / async fn / consume fn / comptime fn
            else if let Some((public, kind, name, sig)) = parse_fn_header(code) {
                let end_line = find_block_end(&lines, i);
                let full_range = make_span(&lines, i, end_line);
                let kw_pos = raw.find("fn ").map(|p| p + 3).unwrap_or(0);
                let sel_range = name_range_on_line(i, raw, &name, kw_pos);
                extract_fn_locals(&lines, i, end_line, &mut locals);
                symbols.push(DocumentSymbolInfo {
                    name,
                    detail: sig,
                    kind,
                    range: full_range,
                    selection_range: sel_range,
                    children: Vec::new(),
                    public,
                    doc: collect_leading_doc(&lines, i),
                });
            }
        }

        depth += count_brace_delta(code);
        if depth < 0 {
            depth = 0;
        }
        i += 1;
    }

    DocumentIndex {
        symbols,
        mods,
        uses,
        locals,
        struct_fields,
        impl_methods,
    }
}

fn make_span(lines: &[&str], start_line: usize, end_line: usize) -> Range {
    let end_text = lines.get(end_line).copied().unwrap_or("");
    Range {
        start: Position {
            line: u32::try_from(start_line).unwrap_or(u32::MAX),
            character: 0,
        },
        end: Position {
            line: u32::try_from(end_line).unwrap_or(u32::MAX),
            character: utf16_col(end_text, end_text.len()),
        },
    }
}

fn strip_pub_keyword<'a>(code: &'a str, kw: &str) -> Option<(bool, &'a str)> {
    if let Some(rest) = code.strip_prefix("pub ") {
        let rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix(kw) {
            return Some((true, after.trim_start()));
        }
    }
    if let Some(after) = code.strip_prefix(kw) {
        return Some((false, after.trim_start()));
    }
    None
}

fn parse_struct_header(code: &str) -> Option<(bool, SymbolKind, &'static str, &str)> {
    let (public, rest) = if let Some(r) = code.strip_prefix("pub ") {
        (true, r.trim_start())
    } else {
        (false, code)
    };
    if let Some(r) = rest.strip_prefix("linear struct ") {
        return Some((
            public,
            SymbolKind::LinearStruct,
            "linear struct ",
            r.trim_start(),
        ));
    }
    if let Some(r) = rest.strip_prefix("struct ") {
        return Some((public, SymbolKind::Struct, "struct ", r.trim_start()));
    }
    if let Some(r) = rest.strip_prefix("row ") {
        return Some((public, SymbolKind::Struct, "row ", r.trim_start()));
    }
    if let Some(r) = rest.strip_prefix("snapshot ") {
        return Some((public, SymbolKind::Struct, "snapshot ", r.trim_start()));
    }
    if let Some(r) = rest.strip_prefix("type ") {
        return Some((public, SymbolKind::Struct, "type ", r.trim_start()));
    }
    None
}

fn parse_trait_header(code: &str) -> Option<(bool, &str)> {
    let rest = code
        .strip_prefix("[linear]")
        .map(str::trim_start)
        .unwrap_or(code);
    strip_pub_keyword(rest, "trait ")
}

fn is_impl_header(code: &str) -> bool {
    let rest = code
        .strip_prefix("[move]")
        .map(str::trim_start)
        .unwrap_or(code);
    rest.starts_with("impl ") || rest.starts_with("impl<")
}

fn extract_impl_target_type(code: &str) -> Option<String> {
    let header = code.split('{').next().unwrap_or(code).trim();
    let header = header.split(" where ").next().unwrap_or(header).trim();
    if let Some((_, after_for)) = header.rsplit_once(" for ") {
        return read_ident(after_for).map(str::to_string);
    }
    let rest = header
        .strip_prefix("[move]")
        .map(str::trim_start)
        .unwrap_or(header);
    let rest = rest.strip_prefix("impl")?.trim_start();
    // Skip optional `<...>` generic params
    let rest = if rest.starts_with('<') {
        skip_angle_group(rest)
    } else {
        rest
    };
    read_ident(rest).map(str::to_string)
}

fn skip_angle_group(s: &str) -> &str {
    let mut depth = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return s[idx + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    s
}

fn parse_fn_header(code: &str) -> Option<(bool, SymbolKind, String, String)> {
    let (public, rest) = if let Some(r) = code.strip_prefix("pub ") {
        (true, r.trim_start())
    } else {
        (false, code)
    };
    let (kind, after_kw) = if let Some(r) = rest.strip_prefix("async fn ") {
        (SymbolKind::AsyncFunction, r)
    } else if let Some(r) = rest.strip_prefix("consume fn ") {
        (SymbolKind::ConsumeFunction, r)
    } else if let Some(r) = rest.strip_prefix("comptime fn ") {
        (SymbolKind::Function, r)
    } else if let Some(r) = rest.strip_prefix("asm fn ") {
        (SymbolKind::Function, r)
    } else {
        let r = rest.strip_prefix("fn ")?;
        (SymbolKind::Function, r)
    };
    let name = read_ident(after_kw)?.to_string();
    let sig = code
        .split('{')
        .next()
        .unwrap_or(code)
        .trim()
        .trim_end_matches(';')
        .trim()
        .to_string();
    Some((public, kind, name, sig))
}

fn parse_field_decl(code: &str) -> Option<(bool, String, String)> {
    let (public, rest) = if let Some(r) = code.strip_prefix("pub ") {
        (true, r.trim_start())
    } else {
        (false, code)
    };
    let (lhs, rhs) = rest.split_once(':')?;
    let fname = read_ident(lhs.trim())?;
    if fname != lhs.trim() {
        return None;
    }
    let fty = rhs
        .trim()
        .trim_end_matches(',')
        .trim_end_matches(';')
        .trim();
    if fty.is_empty() {
        return None;
    }
    Some((public, fname.to_string(), fty.to_string()))
}

fn parse_use_line(
    rest: &str,
    public: bool,
    line_idx: usize,
    raw: &str,
    out: &mut Vec<UseDeclInfo>,
) {
    let body = rest.trim().trim_end_matches(';').trim();
    let range = line_range(line_idx, raw);
    if let (Some(open), Some(close)) = (body.find('{'), body.rfind('}')) {
        if open >= close {
            return;
        }
        let prefix = body[..open].trim().trim_end_matches("::");
        let prefix_segs: Vec<String> = prefix
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        for item in body[open + 1..close].split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let (name_part, alias) = split_alias(item);
            let mut path = prefix_segs.clone();
            for seg in name_part
                .split("::")
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                path.push(seg.to_string());
            }
            if !path.is_empty() {
                out.push(UseDeclInfo {
                    path,
                    alias,
                    public,
                    range,
                });
            }
        }
    } else {
        let (path_part, alias) = split_alias(body);
        let path: Vec<String> = path_part
            .split("::")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        if !path.is_empty() {
            out.push(UseDeclInfo {
                path,
                alias,
                public,
                range,
            });
        }
    }
}

fn split_alias(item: &str) -> (&str, Option<String>) {
    if let Some((lhs, rhs)) = item.split_once(" as ") {
        (lhs.trim(), read_ident(rhs).map(str::to_string))
    } else {
        (item.trim(), None)
    }
}

fn extract_fn_locals(
    lines: &[&str],
    start_line: usize,
    end_line: usize,
    locals: &mut Vec<LocalBinding>,
) {
    let scope_start = u32::try_from(start_line).unwrap_or(u32::MAX);
    let scope_end = u32::try_from(end_line).unwrap_or(u32::MAX);

    // 1. Extract parameters from signature line
    if let Some(raw_sig) = lines.get(start_line) {
        let code = strip_line_comment(raw_sig);
        if let (Some(open), Some(close)) = (code.find('('), code.find(')'))
            && close > open
        {
            let params_str = &code[open + 1..close];
            for part in split_top_level(params_str, ',') {
                let part = part.trim();
                if part.is_empty() || part == "self" || part == "&self" || part == "&mut self" {
                    continue;
                }
                let (mutable, rest) = if let Some(r) = part.strip_prefix("mut ") {
                    (true, r.trim_start())
                } else {
                    (false, part)
                };
                if let Some((lhs, rhs)) = rest.split_once(':')
                    && let Some(pname) = read_ident(lhs.trim())
                {
                    let pty = rhs.trim().to_string();
                    let prange = name_range_on_line(start_line, raw_sig, pname, open);
                    locals.push(LocalBinding {
                        name: pname.to_string(),
                        ty: Some(pty),
                        mutable,
                        is_param: true,
                        range: prange,
                        scope_start_line: scope_start,
                        scope_end_line: scope_end,
                    });
                }
            }
        }
    }

    // 2. Extract `let [mut] name[: Type] = expr;` inside body
    for (idx, raw) in lines
        .iter()
        .enumerate()
        .take(end_line + 1)
        .skip(start_line + 1)
    {
        let code = strip_line_comment(raw).trim();
        let Some(rest) = code.strip_prefix("let ") else {
            continue;
        };
        let rest = rest.trim_start();
        let (mutable, rest) = if let Some(r) = rest.strip_prefix("mut ") {
            (true, r.trim_start())
        } else {
            (false, rest)
        };
        let Some(name) = read_ident(rest) else {
            continue;
        };
        let after_name = rest[name.len()..].trim_start();
        let mut ty = None;
        if let Some(after_colon) = after_name.strip_prefix(':') {
            let t = after_colon.split('=').next().unwrap_or(after_colon).trim();
            if !t.is_empty() {
                ty = Some(t.to_string());
            }
        }
        if ty.is_none()
            && let Some((_, rhs)) = after_name.split_once('=')
        {
            ty = infer_expr_type(rhs.trim().trim_end_matches(';').trim());
        }
        let search_from = raw.find("let ").map(|p| p + 4).unwrap_or(0);
        locals.push(LocalBinding {
            name: name.to_string(),
            ty,
            mutable,
            is_param: false,
            range: name_range_on_line(idx, raw, name, search_from),
            scope_start_line: scope_start,
            scope_end_line: scope_end,
        });
    }
}

fn infer_expr_type(expr: &str) -> Option<String> {
    if expr.starts_with("Vec::") {
        return Some("Vec<T>".into());
    }
    if expr.starts_with("Map::") {
        return Some("Map<K, V>".into());
    }
    if expr.starts_with("Bytes::") {
        return Some("Bytes".into());
    }
    if expr.starts_with("Some(") || expr == "None" {
        return Some("Option<T>".into());
    }
    if expr.starts_with("Ok(") || expr.starts_with("Err(") {
        return Some("Result<T, E>".into());
    }
    if expr.starts_with('"') {
        return Some("&str".into());
    }
    if expr == "true" || expr == "false" {
        return Some("bool".into());
    }
    if expr.chars().all(|c| c.is_ascii_digit() || c == '_') && !expr.is_empty() {
        return Some("u64".into());
    }
    // Struct literal `Name { ... }`
    if let Some(ident) = read_ident(expr) {
        let rest = expr[ident.len()..].trim_start();
        if rest.starts_with('{') && ident.chars().next().is_some_and(char::is_uppercase) {
            return Some(ident.to_string());
        }
    }
    None
}

fn split_top_level(s: &str, delim: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth_angle = 0usize;
    let mut depth_paren = 0usize;
    let mut start = 0usize;
    for (idx, ch) in s.char_indices() {
        match ch {
            '<' => depth_angle += 1,
            '>' => depth_angle = depth_angle.saturating_sub(1),
            '(' => depth_paren += 1,
            ')' => depth_paren = depth_paren.saturating_sub(1),
            c if c == delim && depth_angle == 0 && depth_paren == 0 => {
                parts.push(&s[start..idx]);
                start = idx + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&s[start..]);
    parts
}

/// Extract the identifier token and optional `prefix::` path at `pos`.
fn ident_at(source: &str, pos: Position) -> Option<(String, Option<String>, Range)> {
    let line_text = source.lines().nth(pos.line as usize)?;
    let byte_pos = byte_offset_from_utf16(line_text, pos.character);
    let bytes = line_text.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut anchor = byte_pos.min(bytes.len());
    if anchor == bytes.len() || !(bytes[anchor].is_ascii_alphanumeric() || bytes[anchor] == b'_') {
        if anchor > 0 && (bytes[anchor - 1].is_ascii_alphanumeric() || bytes[anchor - 1] == b'_') {
            anchor -= 1;
        } else {
            return None;
        }
    }
    let mut start = anchor;
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    let mut end = anchor + 1;
    while end < bytes.len() && (bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_') {
        end += 1;
    }
    let ident = line_text[start..end].to_string();
    let range = Range {
        start: Position {
            line: pos.line,
            character: utf16_col(line_text, start),
        },
        end: Position {
            line: pos.line,
            character: utf16_col(line_text, end),
        },
    };
    // Check if preceded by `qualifier::`
    let before = line_text[..start].trim_end();
    let qualifier = if let Some(prefix) = before.strip_suffix("::") {
        let mut q_start = prefix.len();
        let pb = prefix.as_bytes();
        while q_start > 0 && (pb[q_start - 1].is_ascii_alphanumeric() || pb[q_start - 1] == b'_') {
            q_start -= 1;
        }
        let q = &prefix[q_start..];
        if q.is_empty() {
            None
        } else {
            Some(q.to_string())
        }
    } else {
        None
    };
    Some((ident, qualifier, range))
}

fn read_workspace_file(path: &Path, open_docs: &HashMap<PathBuf, String>) -> Option<String> {
    if let Some(text) = open_docs.get(path) {
        return Some(text.clone());
    }
    if let Ok(canon) = fs::canonicalize(path)
        && let Some(text) = open_docs.get(&canon)
    {
        return Some(text.clone());
    }
    // Reject symlinks for safety parity with Phase 3c module resolver.
    let meta = fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    fs::read_to_string(path).ok()
}

fn is_valid_ident_seg(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn resolve_module_file(
    current_file: &Path,
    mod_name: &str,
    open_docs: &HashMap<PathBuf, String>,
) -> Option<PathBuf> {
    if !is_valid_ident_seg(mod_name) {
        return None;
    }
    let dir = current_file.parent().unwrap_or_else(|| Path::new("."));
    let candidate1 = dir.join(format!("{mod_name}.blz"));
    if open_docs.contains_key(&candidate1) || is_regular_file(&candidate1) {
        return Some(candidate1);
    }
    let candidate2 = dir.join(mod_name).join("mod.blz");
    if open_docs.contains_key(&candidate2) || is_regular_file(&candidate2) {
        return Some(candidate2);
    }
    // Phase 3c non-mod.blz submodule directory: `foo.blz` -> `foo/bar.blz`
    if let Some(stem) = current_file.file_stem().and_then(|s| s.to_str())
        && stem != "mod"
        && stem != "main"
        && stem != "lib"
        && is_valid_ident_seg(stem)
    {
        let sub1 = dir.join(stem).join(format!("{mod_name}.blz"));
        if open_docs.contains_key(&sub1) || is_regular_file(&sub1) {
            return Some(sub1);
        }
        let sub2 = dir.join(stem).join(mod_name).join("mod.blz");
        if open_docs.contains_key(&sub2) || is_regular_file(&sub2) {
            return Some(sub2);
        }
    }
    None
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.is_file())
        .unwrap_or(false)
}

fn resolve_module_path(
    current_file: &Path,
    segs: &[String],
    open_docs: &HashMap<PathBuf, String>,
) -> Option<PathBuf> {
    let mut cur_dir = current_file
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .to_path_buf();
    let mut idx = 0;
    while idx < segs.len() {
        match segs[idx].as_str() {
            "crate" => {
                // Walk up until we find `main.blz` or `lib.blz` or `blazar.toml`, else stay in cur_dir
                let mut probe = cur_dir.clone();
                for _ in 0..8 {
                    if is_regular_file(&probe.join("blazar.toml"))
                        || is_regular_file(&probe.join("main.blz"))
                        || open_docs.contains_key(&probe.join("main.blz"))
                    {
                        cur_dir = probe;
                        break;
                    }
                    let Some(p) = probe.parent() else { break };
                    probe = p.to_path_buf();
                }
                idx += 1;
            }
            "super" => {
                cur_dir = cur_dir.parent()?.to_path_buf();
                idx += 1;
            }
            seg => {
                if !is_valid_ident_seg(seg) {
                    return None;
                }
                let is_last = idx + 1 == segs.len();
                let file_cand = cur_dir.join(format!("{seg}.blz"));
                let mod_cand = cur_dir.join(seg).join("mod.blz");
                if is_last {
                    if open_docs.contains_key(&file_cand) || is_regular_file(&file_cand) {
                        return Some(file_cand);
                    }
                    if open_docs.contains_key(&mod_cand) || is_regular_file(&mod_cand) {
                        return Some(mod_cand);
                    }
                    return None;
                }
                cur_dir = cur_dir.join(seg);
                idx += 1;
            }
        }
    }
    None
}

// ---------------------------------------------------------------- Public LSP Queries

pub fn document_symbols(source: &str) -> Vec<DocumentSymbolInfo> {
    parse_document(source).symbols
}

fn local_visible_at(local: &LocalBinding, pos: Position) -> bool {
    pos.line >= local.scope_start_line
        && pos.line <= local.scope_end_line
        && (local.range.start.line < pos.line
            || (local.range.start.line == pos.line && local.range.start.character <= pos.character))
}

pub fn hover_at(
    file_path: &Path,
    source: &str,
    pos: Position,
    open_docs: &HashMap<PathBuf, String>,
) -> Option<HoverInfo> {
    let (ident, qualifier, range) = ident_at(source, pos)?;
    let doc_idx = parse_document(source);

    // 1. Qualified item (`mod_name::item` or `Type::method`) — NEVER fall back to unqualified!
    if let Some(ref q) = qualifier {
        if let Some(builtin) = builtin_qualified_hover(q, &ident) {
            return Some(HoverInfo {
                markdown: builtin,
                range,
            });
        }
        let qualified_name = format!("{q}::{ident}");
        if let Some(sym) = doc_idx.symbols.iter().find(|s| s.name == qualified_name) {
            return Some(HoverInfo {
                markdown: format_symbol_hover(sym, None),
                range,
            });
        }
        if let Some(target_file) = resolve_module_file(file_path, q, open_docs)
            && let Some(target_src) = read_workspace_file(&target_file, open_docs)
        {
            let target_idx = parse_document(&target_src);
            if let Some(sym) = target_idx.symbols.iter().find(|s| s.name == ident) {
                return Some(HoverInfo {
                    markdown: format_symbol_hover(sym, Some(q)),
                    range,
                });
            }
        }
        return None;
    }

    // 2. Local variable / parameter in enclosing scope declared at or before cursor
    if let Some(local) = doc_idx
        .locals
        .iter()
        .rev()
        .find(|l| l.name == ident && local_visible_at(l, pos))
    {
        let kw = if local.is_param {
            "param"
        } else if local.mutable {
            "let mut"
        } else {
            "let"
        };
        let ty_str = local.ty.as_deref().unwrap_or("_");
        return Some(HoverInfo {
            markdown: format!("```blazar\n{kw} {}: {ty_str}\n```", local.name),
            range,
        });
    }

    // 3. Same-file symbol
    if let Some(sym) = doc_idx.symbols.iter().find(|s| s.name == ident) {
        return Some(HoverInfo {
            markdown: format_symbol_hover(sym, None),
            range,
        });
    }

    // 4. Imported symbol via `use ...::ident` or alias
    for u in &doc_idx.uses {
        let bound = u
            .alias
            .as_deref()
            .or_else(|| u.path.last().map(String::as_str));
        if bound == Some(ident.as_str()) && u.path.len() >= 2 {
            let item_name = u.path.last().unwrap();
            let mod_segs = &u.path[..u.path.len() - 1];
            if let Some(target_file) = resolve_module_path(file_path, mod_segs, open_docs)
                && let Some(target_src) = read_workspace_file(&target_file, open_docs)
            {
                let target_idx = parse_document(&target_src);
                if let Some(sym) = target_idx.symbols.iter().find(|s| &s.name == item_name) {
                    return Some(HoverInfo {
                        markdown: format_symbol_hover(sym, Some(&mod_segs.join("::"))),
                        range,
                    });
                }
            }
        }
    }

    // 5. Built-in Blazar types, constructors, and async/linear primitives
    builtin_hover(&ident).map(|md| HoverInfo {
        markdown: md.to_string(),
        range,
    })
}

fn format_symbol_hover(sym: &DocumentSymbolInfo, origin: Option<&str>) -> String {
    let mut md = format!("```blazar\n{}\n```", sym.detail);
    if sym.kind == SymbolKind::LinearStruct {
        md.push_str("\n\n*Linear resource type* — must be explicitly consumed before scope exit (`E-LIN-001`).");
    } else if sym.kind == SymbolKind::AsyncFunction {
        md.push_str("\n\n*Resource-safe async function* — returns a linear future with structured cancellation.");
    }
    if let Some(orig) = origin {
        md.push_str(&format!("\n\nDefined in `{orig}`"));
    }
    if let Some(ref doc) = sym.doc {
        md.push_str("\n\n");
        md.push_str(doc);
    }
    md
}

fn builtin_hover(name: &str) -> Option<&'static str> {
    match name {
        "Vec" => Some(
            "```blazar\nstruct Vec<T>\n```\nGrowable contiguous array (`Vec::new()`, `Vec::with_capacity(n)`).",
        ),
        "Map" => Some(
            "```blazar\nstruct Map<K, V>\n```\nDeterministic ordered map backed by `BTreeMap` (`Map::new()`).",
        ),
        "Option" => Some(
            "```blazar\nenum Option<T> { Some(T), None }\n```\nOptional value with zero heap allocation.",
        ),
        "Result" => Some(
            "```blazar\nenum Result<T, E> { Ok(T), Err(E) }\n```\nFallible result type with zero heap allocation.",
        ),
        "Bytes" => Some(
            "```blazar\nstruct Bytes\n```\nOwned byte buffer (`Bytes::new()`, `Bytes::with_capacity(n)`).",
        ),
        "Chan" => Some(
            "```blazar\nstruct Chan<T>\n```\nBounded thread-safe channel (`Chan::new(cap)`, `.send(v)`, `.recv()`, `.close()`).",
        ),
        "WaitGroup" => Some(
            "```blazar\nstruct WaitGroup\n```\nGo-style task synchronization barrier (`WaitGroup::new()`, `.add(n)`, `.done()`, `.wait()`).",
        ),
        "AtomicU64" => Some(
            "```blazar\nstruct AtomicU64\n```\nLock-free thread-safe `u64` counter (`AtomicU64::new(v)`, `.load()`, `.store(v)`, `.add(d)`, `.sub(d)`, `.cas(exp, new)`).",
        ),
        "bench" => Some(
            "```blazar\nbench \"name\" { ... }\n```\nMicrobenchmark executed with `blazar bench` (`--compiled -O3` or `--fast`).",
        ),
        "std" => Some(
            "```blazar\nmodule std\n```\nZero-dep standard library (`json`, `fs`, `path`, `time`, `env`, `crypto`, `log`, `net`, `http`, `cli`, `sync`).",
        ),
        "scope" => Some(
            "```blazar\nscope { spawn { ... } }\n```\nStructured concurrency scope: all spawned workers join before exiting.",
        ),
        "spawn" => Some(
            "```blazar\nspawn { ... }\n```\nSpawn a scoped worker thread (only valid inside `scope { ... }`).",
        ),
        "select" => Some(
            "```blazar\nselect { recv(ch) as v => { ... }, timeout(ms) => { ... }, default => { ... } }\n```\nFair blocking multi-channel multiplexer.",
        ),
        "defer" => Some(
            "```blazar\ndefer { ... }\n```\nExecute cleanup block in strict LIFO order on scope exit.",
        ),
        "test" => Some(
            "```blazar\ntest \"name\" { ... }\n```\nNative unit test block runnable via `blazar test --fast` or `--compiled`.",
        ),
        "assert" => {
            Some("```blazar\nassert(cond: bool);\n```\nFail test or panic if `cond` is false.")
        }
        "assert_eq" => {
            Some("```blazar\nassert_eq(left, right);\n```\nFail test or panic if `left != right`.")
        }
        "println" => Some("```blazar\nprintln(value);\n```\nPrint a formatted value to stdout."),
        "LinearFuture" => Some(
            "```blazar\nlinear struct LinearFuture<T>\n```\nMust be awaited or explicitly cancelled via `cancel(fut)` (`E-CANCEL-001`).",
        ),
        "Some" => Some(
            "```blazar\nfn Some<T>(value: T) -> Option<T>\n```\nConstructs a present `Option<T>`.",
        ),
        "None" => Some("```blazar\nNone: Option<T>\n```\nConstructs an empty `Option<T>`."),
        "Ok" => Some(
            "```blazar\nfn Ok<T, E>(value: T) -> Result<T, E>\n```\nConstructs a success `Result<T, E>`.",
        ),
        "Err" => Some(
            "```blazar\nfn Err<T, E>(err: E) -> Result<T, E>\n```\nConstructs an error `Result<T, E>`.",
        ),
        "cancel" => Some(
            "```blazar\nfn cancel<T>(fut: LinearFuture<T>)\n```\nExplicitly cancels a `LinearFuture` and runs its `on cancel` handler.",
        ),
        "join" => Some(
            "```blazar\njoin(a, b)\n```\nStructured concurrency: awaits both futures and returns their tuple.",
        ),
        "race" => Some(
            "```blazar\nrace(a, b)\n```\nStructured concurrency: returns the first completed future and cancels the loser.",
        ),
        "u64" => Some("```blazar\nprimitive u64\n```\n64-bit unsigned integer."),
        "i64" => Some("```blazar\nprimitive i64\n```\n64-bit signed integer."),
        "bool" => Some("```blazar\nprimitive bool\n```\nBoolean value (`true` or `false`)."),
        "str" => Some("```blazar\nprimitive str\n```\nUTF-8 string slice."),
        _ => None,
    }
}

fn builtin_qualified_hover(ty: &str, member: &str) -> Option<String> {
    if ty == "std" && crate::stdlib::is_std_module(member) {
        let pkg = crate::doc::doc_std_module(member).ok()?;
        return Some(format!(
            "```blazar\nuse std::{member};\n```\n{}",
            pkg.summary
        ));
    }
    if crate::stdlib::is_std_module(ty)
        && let Ok(pkg) = crate::doc::doc_std_module(ty)
        && let Some(item) = pkg.items.iter().find(|it| it.name == member)
    {
        return Some(format!(
            "```blazar\n{} // std::{ty}::{member}\n```\n{}",
            item.signature, item.doc
        ));
    }
    let sig = match (ty, member) {
        ("Vec", "new") => "fn Vec::new<T>() -> Vec<T>",
        ("Vec", "with_capacity") => "fn Vec::with_capacity<T>(cap: u64) -> Vec<T>",
        ("Map", "new") => "fn Map::new<K, V>() -> Map<K, V>",
        ("Bytes", "new") => "fn Bytes::new() -> Bytes",
        ("Bytes", "with_capacity") => "fn Bytes::with_capacity(cap: u64) -> Bytes",
        ("Chan", "new") => "fn Chan::new<T>(cap: u64) -> Chan<T>",
        ("WaitGroup", "new") => "fn WaitGroup::new() -> WaitGroup",
        ("AtomicU64", "new") => "fn AtomicU64::new(init: u64) -> AtomicU64",
        _ => return None,
    };
    Some(format!("```blazar\n{sig}\n```"))
}

pub fn goto_definition(
    file_path: &Path,
    source: &str,
    pos: Position,
    open_docs: &HashMap<PathBuf, String>,
) -> Option<Location> {
    let (ident, qualifier, _range) = ident_at(source, pos)?;
    let doc_idx = parse_document(source);

    // 1. Clicking on `mod foo;` declaration jumps directly to `foo.blz` or `foo/mod.blz`.
    for m in &doc_idx.mods {
        if m.name == ident
            && m.range.start.line == pos.line
            && let Some(target_file) = resolve_module_file(file_path, &m.name, open_docs)
        {
            return Some(Location {
                path: target_file,
                range: Range {
                    start: Position {
                        line: 0,
                        character: 0,
                    },
                    end: Position {
                        line: 0,
                        character: 0,
                    },
                },
            });
        }
    }

    // 2. Qualified `Type::method` or `mod_name::item` — NEVER fall back to unqualified!
    if let Some(ref q) = qualifier {
        let qualified_name = format!("{q}::{ident}");
        if let Some(sym) = doc_idx.symbols.iter().find(|s| s.name == qualified_name) {
            return Some(Location {
                path: file_path.to_path_buf(),
                range: sym.selection_range,
            });
        }
        if let Some(target_file) = resolve_module_file(file_path, q, open_docs)
            && let Some(target_src) = read_workspace_file(&target_file, open_docs)
        {
            let target_idx = parse_document(&target_src);
            if let Some(sym) = target_idx.symbols.iter().find(|s| s.name == ident) {
                return Some(Location {
                    path: target_file,
                    range: sym.selection_range,
                });
            }
        }
        return None;
    }

    // 3. Local binding / parameter in enclosing scope declared at or before cursor.
    if let Some(local) = doc_idx
        .locals
        .iter()
        .rev()
        .find(|l| l.name == ident && local_visible_at(l, pos))
    {
        return Some(Location {
            path: file_path.to_path_buf(),
            range: local.range,
        });
    }

    // 4. Same-file symbol.
    if let Some(sym) = doc_idx.symbols.iter().find(|s| s.name == ident) {
        return Some(Location {
            path: file_path.to_path_buf(),
            range: sym.selection_range,
        });
    }

    // 5. Cross-module imported symbol via `use ...::ident` (with optional alias).
    for u in &doc_idx.uses {
        let bound = u
            .alias
            .as_deref()
            .or_else(|| u.path.last().map(String::as_str));
        if bound == Some(ident.as_str()) && u.path.len() >= 2 {
            let item_name = u.path.last().unwrap();
            let mod_segs = &u.path[..u.path.len() - 1];
            if let Some(target_file) = resolve_module_path(file_path, mod_segs, open_docs)
                && let Some(target_src) = read_workspace_file(&target_file, open_docs)
            {
                let target_idx = parse_document(&target_src);
                if let Some(sym) = target_idx.symbols.iter().find(|s| &s.name == item_name) {
                    return Some(Location {
                        path: target_file,
                        range: sym.selection_range,
                    });
                }
            }
        }
    }

    None
}

pub fn completions_at(
    file_path: &Path,
    source: &str,
    pos: Position,
    open_docs: &HashMap<PathBuf, String>,
) -> Vec<CompletionItem> {
    let line_text = source.lines().nth(pos.line as usize).unwrap_or("");
    let byte_pos = byte_offset_from_utf16(line_text, pos.character);
    let prefix_slice = &line_text[..byte_pos.min(line_text.len())];

    // Split current partial identifier being typed (UTF-8 safe: advance by ch.len_utf8()).
    let typed_start = prefix_slice
        .char_indices()
        .rfind(|&(_, c)| !is_ident_char(c))
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(0);
    let typed = &prefix_slice[typed_start..];
    let before_typed = prefix_slice[..typed_start].trim_end();

    let doc_idx = parse_document(source);

    // 1. Dot completion: `receiver.`
    if let Some(before_dot) = before_typed.strip_suffix('.') {
        let recv = trailing_ident(before_dot);
        let mut items = Vec::new();
        if let Some(recv_name) = recv
            && let Some(ty) = lookup_local_type(&doc_idx, recv_name, pos)
        {
            add_member_completions(&ty, &doc_idx, &mut items);
        }
        return filter_and_sort_completions(items, typed);
    }

    // 2. Path completion: `Prefix::`
    if let Some(before_colons) = before_typed.strip_suffix("::") {
        let mut items = Vec::new();
        if let Some(prefix_ident) = trailing_ident(before_colons) {
            match prefix_ident {
                "Vec" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn Vec::new<T>() -> Vec<T>",
                    ));
                    items.push(comp(
                        "with_capacity",
                        CompletionKind::Function,
                        "fn Vec::with_capacity<T>(cap: u64) -> Vec<T>",
                    ));
                }
                "Map" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn Map::new<K, V>() -> Map<K, V>",
                    ));
                }
                "Bytes" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn Bytes::new() -> Bytes",
                    ));
                    items.push(comp(
                        "with_capacity",
                        CompletionKind::Function,
                        "fn Bytes::with_capacity(cap: u64) -> Bytes",
                    ));
                }
                "Chan" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn Chan::new<T>(cap: u64) -> Chan<T>",
                    ));
                }
                "WaitGroup" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn WaitGroup::new() -> WaitGroup",
                    ));
                }
                "AtomicU64" => {
                    items.push(comp(
                        "new",
                        CompletionKind::Function,
                        "fn AtomicU64::new(init: u64) -> AtomicU64",
                    ));
                }
                "std" => {
                    for item in crate::doc::doc_std_overview().items {
                        let short = item.name.strip_prefix("std::").unwrap_or(&item.name);
                        items.push(comp(short, CompletionKind::Module, &item.doc));
                    }
                }
                m if crate::stdlib::is_std_module(m) => {
                    if let Ok(pkg) = crate::doc::doc_std_module(m) {
                        for item in pkg.items {
                            items.push(comp(
                                &item.name,
                                CompletionKind::Function,
                                &format!("{} — {}", item.signature, item.doc),
                            ));
                        }
                    }
                }
                other => {
                    if let Some(methods) = doc_idx.impl_methods.get(other) {
                        for (mname, msig) in methods {
                            items.push(comp(mname, CompletionKind::Method, msig));
                        }
                    }
                    if let Some(target_file) = resolve_module_file(file_path, other, open_docs)
                        && let Some(target_src) = read_workspace_file(&target_file, open_docs)
                    {
                        let target_idx = parse_document(&target_src);
                        for sym in &target_idx.symbols {
                            if sym.public {
                                items.push(comp(
                                    &sym.name,
                                    symbol_to_completion_kind(sym.kind),
                                    &sym.detail,
                                ));
                            }
                        }
                    }
                }
            }
        }
        return filter_and_sort_completions(items, typed);
    }

    // 3. General identifier completions
    let mut items = Vec::new();
    let mut seen = HashSet::new();

    for local in &doc_idx.locals {
        if local_visible_at(local, pos) && seen.insert(local.name.clone()) {
            items.push(comp(
                &local.name,
                CompletionKind::Variable,
                local.ty.as_deref().unwrap_or("local"),
            ));
        }
    }

    for sym in &doc_idx.symbols {
        if !sym.name.contains("::") && seen.insert(sym.name.clone()) {
            items.push(comp(
                &sym.name,
                symbol_to_completion_kind(sym.kind),
                &sym.detail,
            ));
        }
    }

    for u in &doc_idx.uses {
        if let Some(bound) = u
            .alias
            .as_deref()
            .or_else(|| u.path.last().map(String::as_str))
            && seen.insert(bound.to_string())
        {
            items.push(comp(
                bound,
                CompletionKind::Function,
                &format!("use {}", u.path.join("::")),
            ));
        }
    }

    for (name, detail) in [
        ("Vec", "struct Vec<T>"),
        ("Map", "struct Map<K, V>"),
        ("Option", "enum Option<T>"),
        ("Result", "enum Result<T, E>"),
        ("Bytes", "struct Bytes"),
        ("Chan", "struct Chan<T>"),
        ("WaitGroup", "struct WaitGroup"),
        ("AtomicU64", "struct AtomicU64"),
        ("std", "module std (zero-dep stdlib)"),
        ("LinearFuture", "linear struct LinearFuture<T>"),
        ("Some", "Option::Some(v)"),
        ("None", "Option::None"),
        ("Ok", "Result::Ok(v)"),
        ("Err", "Result::Err(e)"),
        ("cancel", "fn cancel(fut)"),
        ("join", "join(a, b)"),
        ("race", "race(a, b)"),
        ("u64", "primitive u64"),
        ("i32", "primitive i32"),
        ("i64", "primitive i64"),
        ("bool", "primitive bool"),
        ("str", "primitive str"),
        ("String", "owned UTF-8 String"),
    ] {
        if seen.insert(name.to_string()) {
            items.push(comp(name, CompletionKind::Type, detail));
        }
    }

    for kw in [
        "fn",
        "pub",
        "struct",
        "enum",
        "linear",
        "trait",
        "impl",
        "async",
        "await",
        "consume",
        "on",
        "let",
        "mut",
        "if",
        "else",
        "match",
        "for",
        "in",
        "while",
        "break",
        "continue",
        "return",
        "where",
        "as",
        "mod",
        "use",
        "comptime",
        "scope",
        "spawn",
        "select",
        "defer",
        "test",
        "assert",
        "assert_eq",
        "println",
    ] {
        if seen.insert(kw.to_string()) {
            items.push(comp(kw, CompletionKind::Keyword, "keyword"));
        }
    }

    filter_and_sort_completions(items, typed)
}

fn trailing_ident(s: &str) -> Option<&str> {
    let s = s.trim_end();
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        start -= 1;
    }
    if start == bytes.len() {
        None
    } else {
        Some(&s[start..])
    }
}

fn lookup_local_type(doc_idx: &DocumentIndex, name: &str, pos: Position) -> Option<String> {
    doc_idx
        .locals
        .iter()
        .rev()
        .find(|l| l.name == name && local_visible_at(l, pos))
        .and_then(|l| l.ty.clone())
}

fn add_member_completions(ty: &str, doc_idx: &DocumentIndex, items: &mut Vec<CompletionItem>) {
    let base = ty
        .trim()
        .trim_start_matches('&')
        .trim_start_matches("mut ")
        .trim();
    let head = base.split('<').next().unwrap_or(base).trim();
    match head {
        "Vec" => {
            for (m, d) in [
                ("push", "fn push(&mut self, value: T)"),
                ("pop", "fn pop(&mut self) -> Option<T>"),
                ("len", "fn len(&self) -> u64"),
                ("is_empty", "fn is_empty(&self) -> bool"),
                ("get", "fn get(&self, idx: u64) -> Option<T>"),
                ("clear", "fn clear(&mut self)"),
                ("capacity", "fn capacity(&self) -> u64"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "Map" => {
            for (m, d) in [
                ("insert", "fn insert(&mut self, key: K, value: V)"),
                ("get", "fn get(&self, key: K) -> Option<V>"),
                ("contains_key", "fn contains_key(&self, key: K) -> bool"),
                ("remove", "fn remove(&mut self, key: K) -> Option<V>"),
                ("len", "fn len(&self) -> u64"),
                ("is_empty", "fn is_empty(&self) -> bool"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "Chan" => {
            for (m, d) in [
                ("send", "fn send(&self, val: T) -> bool"),
                ("try_send", "fn try_send(&self, val: T) -> bool"),
                ("recv", "fn recv(&self) -> Option<T>"),
                ("try_recv", "fn try_recv(&self) -> Option<T>"),
                ("close", "fn close(&self)"),
                ("len", "fn len(&self) -> u64"),
                ("is_closed", "fn is_closed(&self) -> bool"),
                ("clone", "fn clone(&self) -> Chan<T>"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "WaitGroup" => {
            for (m, d) in [
                ("add", "fn add(&self, delta: u64)"),
                ("done", "fn done(&self)"),
                ("wait", "fn wait(&self)"),
                ("clone", "fn clone(&self) -> WaitGroup"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "AtomicU64" => {
            for (m, d) in [
                ("load", "fn load(&self) -> u64"),
                ("store", "fn store(&self, value: u64)"),
                ("add", "fn add(&self, delta: u64) -> u64"),
                ("sub", "fn sub(&self, delta: u64) -> u64"),
                ("cas", "fn cas(&self, expected: u64, new_val: u64) -> bool"),
                ("clone", "fn clone(&self) -> AtomicU64"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "Bytes" => {
            for (m, d) in [
                ("push_byte", "fn push_byte(&mut self, byte: u64)"),
                ("get_byte", "fn get_byte(&self, idx: u64) -> Option<u64>"),
                (
                    "find_byte",
                    "fn find_byte(&self, byte: u64, from: u64) -> Option<u64>",
                ),
                (
                    "find_byte2",
                    "fn find_byte2(&self, a: u64, b: u64, from: u64) -> Option<u64>",
                ),
                (
                    "rfind_byte",
                    "fn rfind_byte(&self, byte: u64, start: u64, end: u64) -> Option<u64>",
                ),
                (
                    "count_byte",
                    "fn count_byte(&self, byte: u64, start: u64, end: u64) -> u64",
                ),
                (
                    "find_json_escape",
                    "fn find_json_escape(&self, from: u64) -> Option<u64>",
                ),
                ("extend_str", "fn extend_str(&mut self, s: &str)"),
                ("len", "fn len(&self) -> u64"),
                ("is_empty", "fn is_empty(&self) -> bool"),
                (
                    "to_ascii_lowercase",
                    "fn to_ascii_lowercase(&self) -> Bytes",
                ),
                ("contains", "fn contains(&self, needle: Bytes) -> bool"),
                (
                    "starts_with",
                    "fn starts_with(&self, prefix: Bytes) -> bool",
                ),
                ("ends_with", "fn ends_with(&self, suffix: Bytes) -> bool"),
                ("reserve", "fn reserve(&mut self, additional: u64)"),
                ("clear", "fn clear(&mut self)"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "String" | "str" => {
            for (m, d) in [
                ("len", "fn len(&self) -> u64"),
                ("is_empty", "fn is_empty(&self) -> bool"),
                ("contains", "fn contains(&self, pat: &str) -> bool"),
                ("starts_with", "fn starts_with(&self, pat: &str) -> bool"),
                ("ends_with", "fn ends_with(&self, pat: &str) -> bool"),
                (
                    "to_ascii_lowercase",
                    "fn to_ascii_lowercase(&self) -> String",
                ),
                ("as_bytes", "fn as_bytes(&self) -> Bytes"),
                ("trim", "fn trim(&self) -> String"),
                (
                    "eq_ignore_ascii_case",
                    "fn eq_ignore_ascii_case(&self, other: &str) -> bool",
                ),
                ("push_str", "fn push_str(&mut self, s: &str)"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "i32" | "i64" | "u64" => {
            for (m, d) in [
                (
                    "saturating_add",
                    "fn saturating_add(self, rhs: Self) -> Self",
                ),
                (
                    "saturating_sub",
                    "fn saturating_sub(self, rhs: Self) -> Self",
                ),
                ("wrapping_add", "fn wrapping_add(self, rhs: Self) -> Self"),
                ("wrapping_sub", "fn wrapping_sub(self, rhs: Self) -> Self"),
                ("wrapping_mul", "fn wrapping_mul(self, rhs: Self) -> Self"),
                (
                    "checked_add",
                    "fn checked_add(self, rhs: Self) -> Option<Self>",
                ),
                (
                    "checked_sub",
                    "fn checked_sub(self, rhs: Self) -> Option<Self>",
                ),
                (
                    "checked_mul",
                    "fn checked_mul(self, rhs: Self) -> Option<Self>",
                ),
                (
                    "checked_div",
                    "fn checked_div(self, rhs: Self) -> Option<Self>",
                ),
                (
                    "checked_rem",
                    "fn checked_rem(self, rhs: Self) -> Option<Self>",
                ),
                ("try_to_i32", "fn try_to_i32(self) -> Option<i32>"),
                ("try_to_i64", "fn try_to_i64(self) -> Option<i64>"),
                ("try_to_u64", "fn try_to_u64(self) -> Option<u64>"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "Option" => {
            for (m, d) in [
                ("is_some", "fn is_some(&self) -> bool"),
                ("is_none", "fn is_none(&self) -> bool"),
                ("unwrap_or", "fn unwrap_or(self, default: T) -> T"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        "Result" => {
            for (m, d) in [
                ("is_ok", "fn is_ok(&self) -> bool"),
                ("is_err", "fn is_err(&self) -> bool"),
                ("unwrap_or", "fn unwrap_or(self, default: T) -> T"),
            ] {
                items.push(comp(m, CompletionKind::Method, d));
            }
        }
        other => {
            if let Some(fields) = doc_idx.struct_fields.get(other) {
                for (fname, fty) in fields {
                    items.push(comp(fname, CompletionKind::Field, fty));
                }
            }
            if let Some(methods) = doc_idx.impl_methods.get(other) {
                for (mname, msig) in methods {
                    items.push(comp(mname, CompletionKind::Method, msig));
                }
            }
        }
    }
}

fn symbol_to_completion_kind(k: SymbolKind) -> CompletionKind {
    match k {
        SymbolKind::Module => CompletionKind::Module,
        SymbolKind::Struct | SymbolKind::LinearStruct | SymbolKind::Enum | SymbolKind::Trait => {
            CompletionKind::Type
        }
        SymbolKind::EnumMember | SymbolKind::Field => CompletionKind::Field,
        SymbolKind::Function | SymbolKind::AsyncFunction | SymbolKind::ConsumeFunction => {
            CompletionKind::Function
        }
        SymbolKind::Method => CompletionKind::Method,
        SymbolKind::Variable | SymbolKind::Parameter => CompletionKind::Variable,
    }
}

fn comp(label: &str, kind: CompletionKind, detail: &str) -> CompletionItem {
    CompletionItem {
        label: label.to_string(),
        kind,
        detail: detail.to_string(),
        documentation: None,
    }
}

fn filter_and_sort_completions(mut items: Vec<CompletionItem>, typed: &str) -> Vec<CompletionItem> {
    if !typed.is_empty() {
        items.retain(|it| it.label.starts_with(typed));
    }
    items.sort_by(|a, b| a.label.cmp(&b.label));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_symbols_hover_and_dot_completions() {
        let src = "\
// A 2D point.
pub struct Point {
    pub x: u64,
    pub y: u64,
}

pub fn demo(p: Point) -> u64 {
    let mut xs = Vec::new();
    xs.
    return p.x;
}
";
        let syms = document_symbols(src);
        assert_eq!(syms.len(), 2);
        assert_eq!(syms[0].name, "Point");
        assert_eq!(syms[0].children.len(), 2);
        assert_eq!(syms[0].doc.as_deref(), Some("A 2D point."));

        let docs = HashMap::new();
        let path = PathBuf::from("/tmp/demo.blz");
        let hover = hover_at(
            &path,
            src,
            Position {
                line: 1,
                character: 12,
            },
            &docs,
        )
        .unwrap();
        assert!(hover.markdown.contains("pub struct Point"));
        assert!(hover.markdown.contains("A 2D point."));

        let comps = completions_at(
            &path,
            src,
            Position {
                line: 8,
                character: 7,
            },
            &docs,
        );
        assert!(comps.iter().any(|c| c.label == "push"));
        assert!(comps.iter().any(|c| c.label == "len"));
    }

    #[test]
    fn cross_module_goto_definition() {
        let main_path = PathBuf::from("/proj/main.blz");
        let math_path = PathBuf::from("/proj/math.blz");
        let main_src =
            "mod math;\nuse math::add;\npub fn run() -> u64 {\n    return add(1, 2);\n}\n";
        let math_src = "pub fn add(a: u64, b: u64) -> u64 {\n    return a + b;\n}\n";
        let mut docs = HashMap::new();
        docs.insert(main_path.clone(), main_src.to_string());
        docs.insert(math_path.clone(), math_src.to_string());

        let loc = goto_definition(
            &main_path,
            main_src,
            Position {
                line: 3,
                character: 12,
            },
            &docs,
        )
        .unwrap();
        assert_eq!(loc.path, math_path);
        assert_eq!(loc.range.start.line, 0);
    }
}
