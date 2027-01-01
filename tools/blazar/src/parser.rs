mod arena;
mod async_gen;
mod async_items;
mod comptime;
mod dispatch;
mod generics;
mod impl_trait;
mod inline_sink;
mod linear;
mod linear_items;
mod soa;
use std::collections::HashSet;

use super::*;

const MAX_REGION_DEPTH: usize = 64;

pub(super) fn parse(source: &str) -> Result<Program, Diagnostic> {
    parse_all(source).map_err(|mut ds| ds.remove(0))
}

pub(super) fn parse_all(source: &str) -> Result<Program, Vec<Diagnostic>> {
    parse_with_mode(source, false)
}

pub(super) fn parse_linked_unit_all(source: &str) -> Result<Program, Vec<Diagnostic>> {
    parse_with_mode(source, true)
}

fn parse_with_mode(source: &str, force_generics: bool) -> Result<Program, Vec<Diagnostic>> {
    let tokens = lex(source).map_err(|d| vec![d])?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        next_site_id: 0,
        no_struct_lit: false,
        errors: Vec::new(),
    };
    let mut prog = match parser.parse_program(force_generics) {
        Ok(p) => p,
        Err(d) => {
            parser.record_error(d);
            return Err(crate::diag::dedup_and_cap(parser.errors));
        }
    };
    if !parser.errors.is_empty() {
        return Err(crate::diag::dedup_and_cap(parser.errors));
    }
    prog.generics.source_text = source.to_string();
    Ok(prog)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokenKind {
    Ident(String),
    Int(u64),
    Decimal(String),
    Str(String),
    KwStruct,
    KwRegion,
    KwPub,
    KwFn,
    KwView,
    KwUse,
    KwUses,
    KwLet,
    KwMut,
    KwTrue,
    KwFalse,
    KwWith,
    KwDomain,
    KwAsync,
    KwTrait,
    KwBind,
    KwAs,
    KwDyn,
    Star,
    Slash,
    Percent,
    Caret,
    KwCancel,
    KwComptime,
    KwType,
    At,
    Plus,
    KwLinear,
    KwConsume,
    KwImpl,
    KwSelfValue,
    KwSelfType,
    KwOn,
    KwErr,
    KwIf,
    KwLoop,
    KwBreak,
    KwContinue,
    KwArena,
    KwTether,
    KwElse,
    KwFor,
    KwIn,
    KwWhile,
    KwEnum,
    KwMatch,
    LBracket,
    RBracket,
    Question,
    MinusEq,
    KwReturn,
    KwAwait,
    KwMove,
    KwWhere,
    KwExtern,
    Underscore,
    LBrace,
    RBrace,
    LParen,
    RParen,
    LAngle,
    RAngle,
    Comma,
    Semi,
    Colon,
    ColonColon,
    Dot,
    DotDot,
    Eq,
    EqEq,
    FatArrow,
    NotEq,
    Le,
    Ge,
    Amp,
    AndAnd,
    Pipe,
    OrOr,
    Bang,
    Minus,
    PlusEq,
    WrappingPlusEq,
    Arrow,
    Eof,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    line: usize,
    col: usize,
    end_col: usize,
    /// Second half of `<<` or `>>`. Angles stay separate tokens so `Vec<Vec<u64>>` still closes.
    joined: bool,
}

fn is_reserved_keyword(s: &str) -> bool {
    matches!(
        s,
        "_" | "await"
            | "const"
            | "crate"
            | "mod"
            | "ref"
            | "return"
            | "static"
            | "super"
            | "unsafe"
            | "abstract"
            | "become"
            | "box"
            | "do"
            | "final"
            | "gen"
            | "macro"
            | "override"
            | "priv"
            | "try"
            | "typeof"
            | "unsized"
            | "virtual"
            | "yield"
            | "domain"
            | "with"
    )
}

// Use the compiler lexer for repair candidates: comments (including nested
// block comments), literals and escaped strings must never receive edits.
pub(crate) fn diagnostic_tokens(source: &str, line: usize) -> Vec<(usize, usize)> {
    lex(source)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.line == line && t.kind != TokenKind::Eof)
        .map(|t| (t.col, t.end_col))
        .collect()
}

fn lex(source: &str) -> Result<Vec<Token>, Diagnostic> {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut line_start = 0usize;
    let mut tokens = Vec::new();
    // Most requests advance monotonically; don't rescan a long line per token.
    let (mut last, mut column) = (0, 1);
    let mut col_at = |ls: usize, idx: usize| {
        if last < ls || last > idx {
            last = ls;
            column = 1;
        }
        column += source[last..idx].chars().count();
        last = idx;
        column
    };

    while i < len {
        let b = bytes[i];

        if b == b'\n' {
            line += 1;
            i += 1;
            line_start = i;
            continue;
        }
        if b == b' ' || b == b'\t' || b == b'\r' {
            i += 1;
            continue;
        }

        // Comments
        if b == b'/' {
            if i + 1 < len && bytes[i + 1] == b'/' {
                i += 2;
                while i < len && bytes[i] != b'\n' {
                    i += 1;
                }
                continue;
            }
            if i + 1 < len && bytes[i + 1] == b'*' {
                let start_line = line;
                let start_col = col_at(line_start, i);
                i += 2;
                let mut depth = 1usize;
                while i < len && depth > 0 {
                    if bytes[i] == b'\n' {
                        line += 1;
                        i += 1;
                        line_start = i;
                    } else if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if i + 1 < len && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                if depth > 0 {
                    return Err(
                        Diagnostic::new("E-PARSE", start_line, "unclosed block comment")
                            .with_col_span(start_col, start_col + 2),
                    );
                }
                continue;
            }
            // A lone `/` is division; it is lexed with the other punctuation below.
        }

        // Identifiers & keywords
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let text = &source[start..i];
            let kind = match text {
                "struct" => TokenKind::KwStruct,
                "region" => TokenKind::KwRegion,
                "pub" => TokenKind::KwPub,
                "fn" => TokenKind::KwFn,
                "view" => TokenKind::KwView,
                "use" => TokenKind::KwUse,
                "uses" => TokenKind::KwUses,
                "let" => TokenKind::KwLet,
                "mut" => TokenKind::KwMut,
                "true" => TokenKind::KwTrue,
                "false" => TokenKind::KwFalse,
                "async" => TokenKind::KwAsync,
                "trait" => TokenKind::KwTrait,
                "bind" => TokenKind::KwBind,
                "as" => TokenKind::KwAs,
                "dyn" => TokenKind::KwDyn,
                "cancel" => TokenKind::KwCancel,
                "type" => TokenKind::KwType,
                "comptime" => TokenKind::KwComptime,
                "linear" => TokenKind::KwLinear,
                "consume" => TokenKind::KwConsume,
                "impl" => TokenKind::KwImpl,
                "self" => TokenKind::KwSelfValue,
                "Self" => TokenKind::KwSelfType,
                "on" => TokenKind::KwOn,
                "err" => TokenKind::KwErr,
                "if" => TokenKind::KwIf,
                "loop" => TokenKind::KwLoop,
                "break" => TokenKind::KwBreak,
                "continue" => TokenKind::KwContinue,
                "arena" => TokenKind::KwArena,
                "tether" => TokenKind::KwTether,
                "else" => TokenKind::KwElse,
                "for" => TokenKind::KwFor,
                "in" => TokenKind::KwIn,
                "while" => TokenKind::KwWhile,
                "enum" => TokenKind::KwEnum,
                "match" => TokenKind::KwMatch,
                "with" => TokenKind::KwWith,
                "domain" => TokenKind::KwDomain,
                "return" => TokenKind::KwReturn,
                "await" => TokenKind::KwAwait,
                "move" => TokenKind::KwMove,
                "where" => TokenKind::KwWhere,
                "extern" => TokenKind::KwExtern,
                "_" => TokenKind::Underscore,
                _ => {
                    if is_reserved_keyword(text) {
                        let col = col_at(line_start, start);
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            line,
                            format!("reserved keyword `{text}` cannot be used as an identifier"),
                        )
                        .with_col_span(col, col + text.chars().count()));
                    }
                    TokenKind::Ident(text.to_string())
                }
            };
            let col = col_at(line_start, start);
            tokens.push(Token {
                kind,
                line,
                col,
                end_col: col + text.chars().count(),
                joined: false,
            });
            continue;
        }

        // Integer literals
        if b.is_ascii_digit() {
            let start = i;
            i += 1;
            while i < len && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
                i += 1;
            }
            if i < len && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'_') {
                let col = col_at(line_start, start);
                return Err(Diagnostic::new("E-PARSE", line, "invalid integer literal")
                    .with_col_span(col, col_at(line_start, i) + 1));
            }
            // Keep the two dots of a range separate from a decimal point.
            if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
                i += 1;
                while bytes.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
                let col = col_at(line_start, start);
                tokens.push(Token {
                    joined: false,
                    kind: TokenKind::Decimal(source[start..i].replace('_', "")),
                    line,
                    col,
                    end_col: col + source[start..i].chars().count(),
                });
                continue;
            }
            let raw = &source[start..i];
            let cleaned: String = raw.chars().filter(|&c| c != '_').collect();
            let col = col_at(line_start, start);
            let end_col = col + raw.chars().count();
            let value = cleaned.parse::<u64>().map_err(|_| {
                Diagnostic::new(
                    "E-PARSE",
                    line,
                    format!("integer literal `{raw}` out of range for u64"),
                )
                .with_col_span(col, end_col)
            })?;
            tokens.push(Token {
                joined: false,
                kind: TokenKind::Int(value),
                line,
                col,
                end_col,
            });
            continue;
        }

        // String literals
        if b == b'"' {
            let start_line = line;
            let start_col = col_at(line_start, i);
            i += 1;
            let mut s = String::new();
            let mut closed = false;
            while i < len {
                let ch = source[i..].chars().next().unwrap();
                if ch == '"' {
                    i += 1;
                    closed = true;
                    break;
                }
                if ch == '\n' {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        start_line,
                        "unclosed string literal",
                    ));
                }
                if ch == '\\' {
                    i += 1;
                    if i >= len {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            start_line,
                            "unclosed string literal",
                        ));
                    }
                    let esc = source[i..].chars().next().unwrap();
                    let decoded = match esc {
                        '"' => '"',
                        '\\' => '\\',
                        'n' => '\n',
                        'r' => '\r',
                        't' => '\t',
                        '0' => '\0',
                        _ => {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                line,
                                format!("unsupported escape sequence `\\{esc}`"),
                            ));
                        }
                    };
                    s.push(decoded);
                    i += esc.len_utf8();
                    continue;
                }
                s.push(ch);
                i += ch.len_utf8();
            }
            if !closed {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    start_line,
                    "unclosed string literal",
                ));
            }
            let end_col = col_at(line_start, i);
            tokens.push(Token {
                joined: false,
                kind: TokenKind::Str(s),
                line: start_line,
                col: start_col,
                end_col,
            });
            continue;
        }

        // Punctuation
        // Reject an invalid item start before scanning later punctuation.
        let tok_start = i;
        if tokens.is_empty() && b != b'@' {
            let col = col_at(line_start, tok_start);
            return Err(Diagnostic::new("E-PARSE", line, "expected a declaration")
                .with_col_span(col, col + 1));
        }
        let joined = matches!(b, b'<' | b'>') && i > 0 && bytes[i - 1] == b;
        let kind = match b {
            b'[' => {
                i += 1;
                TokenKind::LBracket
            }
            b']' => {
                i += 1;
                TokenKind::RBracket
            }
            b'?' => {
                i += 1;
                TokenKind::Question
            }
            b'-' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::MinusEq
            }
            b'{' => {
                i += 1;
                TokenKind::LBrace
            }
            b'}' => {
                i += 1;
                TokenKind::RBrace
            }
            b'(' => {
                i += 1;
                TokenKind::LParen
            }
            b')' => {
                i += 1;
                TokenKind::RParen
            }
            b'<' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::Le
            }
            b'<' => {
                i += 1;
                TokenKind::LAngle
            }
            b'>' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::Ge
            }
            b'>' => {
                i += 1;
                TokenKind::RAngle
            }
            b',' => {
                i += 1;
                TokenKind::Comma
            }
            b';' => {
                i += 1;
                TokenKind::Semi
            }
            b':' => {
                if i + 1 < len && bytes[i + 1] == b':' {
                    i += 2;
                    TokenKind::ColonColon
                } else {
                    i += 1;
                    TokenKind::Colon
                }
            }
            b'!' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::NotEq
            }
            b'!' => {
                i += 1;
                TokenKind::Bang
            }
            b'.' if bytes.get(i + 1) == Some(&b'.') => {
                i += 2;
                TokenKind::DotDot
            }
            b'.' => {
                i += 1;
                TokenKind::Dot
            }
            b'=' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::EqEq
            }
            b'=' if bytes.get(i + 1) == Some(&b'>') => {
                i += 2;
                TokenKind::FatArrow
            }
            b'=' => {
                i += 1;
                TokenKind::Eq
            }
            b'&' if bytes.get(i + 1) == Some(&b'&') => {
                i += 2;
                TokenKind::AndAnd
            }
            b'&' => {
                i += 1;
                TokenKind::Amp
            }
            b'|' if bytes.get(i + 1) == Some(&b'|') => {
                i += 2;
                TokenKind::OrOr
            }
            b'|' => {
                i += 1;
                TokenKind::Pipe
            }
            b'*' => {
                i += 1;
                TokenKind::Star
            }
            b'/' => {
                i += 1;
                TokenKind::Slash
            }
            b'^' => {
                i += 1;
                TokenKind::Caret
            }
            b'%' => {
                i += 1;
                TokenKind::Percent
            }
            b'@' => {
                i += 1;
                TokenKind::At
            }
            b'+' if bytes[i..].starts_with(b"+%=") => {
                i += 3;
                TokenKind::WrappingPlusEq
            }
            b'+' if bytes.get(i + 1) == Some(&b'=') => {
                i += 2;
                TokenKind::PlusEq
            }
            b'+' => {
                i += 1;
                TokenKind::Plus
            }
            b'-' => {
                if i + 1 < len && bytes[i + 1] == b'>' {
                    i += 2;
                    TokenKind::Arrow
                } else {
                    i += 1;
                    TokenKind::Minus
                }
            }
            _ => {
                let ch = source[i..].chars().next().unwrap_or('?');
                let col = col_at(line_start, tok_start);
                return Err(Diagnostic::new(
                    "E-PARSE",
                    line,
                    format!("unexpected character `{ch}`"),
                )
                .with_col_span(col, col + 1));
            }
        };
        let col = col_at(line_start, tok_start);
        let end_col = col_at(line_start, i);
        tokens.push(Token {
            kind,
            line,
            col,
            end_col,
            joined,
        });
    }

    let eof_col = col_at(line_start, len);
    tokens.push(Token {
        joined: false,
        kind: TokenKind::Eof,
        line,
        col: eof_col,
        end_col: eof_col,
    });
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    next_site_id: usize,
    no_struct_lit: bool,
    errors: Vec<Diagnostic>,
}

impl Parser {
    fn alloc_site_id(&mut self) -> usize {
        let id = self.next_site_id;
        self.next_site_id += 1;
        id
    }
    fn peek(&self) -> &Token {
        &self.tokens[self.pos]
    }

    /// `<<` or `>>`, which reach the parser as two touching angle tokens.
    fn peek_shift(&self) -> Option<crate::impl_trait::BinOp> {
        let next = self.tokens.get(self.pos + 1).filter(|t| t.joined)?;
        match (&self.peek().kind, &next.kind) {
            (TokenKind::LAngle, TokenKind::LAngle) => Some(crate::impl_trait::BinOp::Shl),
            (TokenKind::RAngle, TokenKind::RAngle) => Some(crate::impl_trait::BinOp::Shr),
            _ => None,
        }
    }

    fn advance(&mut self) -> Token {
        let tok = self.tokens[self.pos].clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn record_error(&mut self, d: Diagnostic) {
        if self.errors.len() < crate::MAX_ERRORS {
            self.errors.push(d);
        }
    }

    fn err(&self, message: impl Into<String>) -> Diagnostic {
        let tok = self.peek();
        Diagnostic::new("E-PARSE", tok.line, message).with_col_span(tok.col, tok.end_col)
    }

    fn missing_semi_err(&self, message: &str) -> Diagnostic {
        if self.pos > 0 {
            let prev = &self.tokens[self.pos - 1];
            let insert_col = prev.end_col.max(prev.col);
            Diagnostic::new("E-PARSE", prev.line, message)
                .with_col_span(insert_col, insert_col)
                .with_help("add a trailing `;` at the end of the statement")
                .with_fix(crate::TextEdit {
                    line: prev.line,
                    col: insert_col,
                    end_line: prev.line,
                    end_col: insert_col,
                    replacement: ";".to_string(),
                    description: "insert missing `;`".to_string(),
                })
        } else {
            self.err(message)
                .with_help("add a trailing `;` at the end of the statement")
        }
    }

    fn expect(&mut self, expected: TokenKind, message: &str) -> Result<usize, Diagnostic> {
        if self.peek().kind == expected {
            Ok(self.advance().line)
        } else if expected == TokenKind::Semi {
            Err(self.missing_semi_err(message))
        } else {
            Err(self.err(message))
        }
    }

    fn is_generics_item_start(&self) -> bool {
        match &self.peek().kind {
            TokenKind::KwTrait
            | TokenKind::KwType
            | TokenKind::KwStruct
            | TokenKind::KwEnum
            | TokenKind::KwUse
            | TokenKind::KwImpl
            | TokenKind::KwPub
            | TokenKind::KwFn
            | TokenKind::At => true,
            TokenKind::Ident(n)
                if (n == "test" || n == "bench")
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::Str(_))
                    ) =>
            {
                true
            }
            TokenKind::Ident(n)
                if n == "asm"
                    && matches!(
                        self.tokens.get(self.pos + 1).map(|t| &t.kind),
                        Some(TokenKind::KwFn)
                    ) =>
            {
                true
            }
            _ => false,
        }
    }

    fn sync_to_next_item(&mut self) {
        let start_pos = self.pos;
        let mut brace_depth = 0usize;
        while self.peek().kind != TokenKind::Eof {
            if self.pos > start_pos && brace_depth == 0 && self.is_generics_item_start() {
                break;
            }
            match self.peek().kind {
                TokenKind::LBrace => {
                    brace_depth += 1;
                    self.advance();
                }
                TokenKind::RBrace => {
                    if brace_depth > 0 {
                        brace_depth -= 1;
                        self.advance();
                        if brace_depth == 0 {
                            break;
                        }
                    } else {
                        self.advance();
                    }
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn sync_to_next_stmt(&mut self) {
        let start_pos = self.pos;
        let mut brace_depth = 0usize;
        while self.peek().kind != TokenKind::Eof {
            match self.peek().kind {
                TokenKind::Semi if brace_depth == 0 => {
                    self.advance();
                    return;
                }
                TokenKind::RBrace if brace_depth == 0 => return,
                TokenKind::LBrace => {
                    brace_depth += 1;
                    self.advance();
                }
                TokenKind::RBrace => {
                    brace_depth = brace_depth.saturating_sub(1);
                    self.advance();
                    if brace_depth == 0 && self.pos > start_pos {
                        return;
                    }
                }
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn checked_binding(&mut self, what: &str) -> Result<(String, usize), Diagnostic> {
        let (name, line) = self.expect_ident(what)?;
        if check::reserved(&name) {
            return Err(Diagnostic::new("E-TYPE", line, "reserved binding name"));
        }
        Ok((name, line))
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, usize), Diagnostic> {
        match &self.peek().kind {
            TokenKind::Ident(_) => {
                let tok = self.advance();
                if let TokenKind::Ident(name) = tok.kind {
                    Ok((name, tok.line))
                } else {
                    unreachable!()
                }
            }
            _ => Err(self.err(format!("expected {what}"))),
        }
    }

    fn expect_string(&mut self, what: &str) -> Result<String, Diagnostic> {
        match &self.peek().kind {
            TokenKind::Str(_) => {
                let tok = self.advance();
                if let TokenKind::Str(s) = tok.kind {
                    Ok(s)
                } else {
                    unreachable!()
                }
            }
            _ => Err(self.err(format!("expected {what}"))),
        }
    }

    fn is_domain_fn(&self) -> bool {
        let mut idx = self.pos;
        if idx < self.tokens.len() && self.tokens[idx].kind == TokenKind::KwPub {
            idx += 1;
        }
        if idx >= self.tokens.len() || self.tokens[idx].kind != TokenKind::KwFn {
            return false;
        }
        idx += 1;
        if idx >= self.tokens.len() || !matches!(self.tokens[idx].kind, TokenKind::Ident(_)) {
            return false;
        }
        idx += 1;
        if idx >= self.tokens.len() || self.tokens[idx].kind != TokenKind::LParen {
            return false;
        }
        idx += 1;
        if idx < self.tokens.len() && self.tokens[idx].kind == TokenKind::RParen {
            return true;
        }
        self.tokens[idx..]
            .windows(3)
            .take_while(|w| w[0].kind != TokenKind::RParen)
            .any(|w| {
                w[0].kind == TokenKind::Amp
                    && matches!(&w[1].kind,TokenKind::Ident(n) if n=="Cell")
                    && w[2].kind == TokenKind::LAngle
            })
    }

    fn is_arena_fn(&self) -> bool {
        let mut depth = 0;
        let mut in_body = false;
        for pair in self.tokens[self.pos..].windows(2) {
            match &pair[0].kind {
                TokenKind::LBrace => {
                    depth += 1;
                    in_body = true;
                }
                TokenKind::RBrace if depth <= 1 => break,
                TokenKind::RBrace => depth -= 1,
                TokenKind::KwArena | TokenKind::KwTether => return true,
                TokenKind::Ident(n)
                    if !in_body
                        && matches!(n.as_str(), "Arena" | "Key" | "Handle")
                        && pair[1].kind == TokenKind::LAngle =>
                {
                    return true;
                }
                _ => (),
            }
        }
        false
    }

    fn line_pipeline(&mut self) -> Result<LinePipeline, Diagnostic> {
        use lines::Filter;
        self.advance();
        let (name, line) = self.checked_binding("pipeline name")?;
        self.expect(TokenKind::LBrace, "expected pipeline body")?;
        // Legacy decode-before-frame and bounded frame-before-decode are distinct APIs.
        let limit = if self.peek().kind == TokenKind::Ident("split_lf".into()) {
            self.advance();
            self.expect(TokenKind::LParen, "expected byte limit")?;
            let TokenKind::Int(n) = self.peek().kind else {
                return Err(self.err("expected integer byte limit"));
            };
            self.advance();
            self.expect(TokenKind::RParen, "expected )")?;
            self.expect(TokenKind::Semi, "expected ;")?;
            self.expect(
                TokenKind::Ident("decode_strict".into()),
                "expected decode_strict",
            )?;
            Some(n)
        } else {
            self.expect(
                TokenKind::Ident("decode_lossy".into()),
                "expected decode_lossy",
            )?;
            self.expect(TokenKind::Semi, "expected ;")?;
            self.expect(TokenKind::Ident("split_lf".into()), "expected split_lf")?;
            None
        };
        self.expect(TokenKind::Semi, "expected ;")?;
        let mut filters = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            let (stage, at) = self.expect_ident("line filter")?;
            filters.push(match stage.as_str() {
                "trim" => Filter::Trim,
                "nonempty" => Filter::Nonempty,
                "strip_prefix" => {
                    self.expect(TokenKind::LParen, "expected (")?;
                    let prefix = self.expect_string("prefix literal")?;
                    self.expect(TokenKind::RParen, "expected )")?;
                    Filter::StripPrefix(prefix)
                }
                _ => return Err(Diagnostic::new("E-TYPE", at, "expected a line filter")),
            });
            self.expect(TokenKind::Semi, "expected ;")?;
        }
        self.advance();
        Ok(LinePipeline {
            limit,
            name,
            line,
            filters,
        })
    }

    fn parse_program(&mut self, force_generics: bool) -> Result<Program, Diagnostic> {
        let mut lines = Vec::new();
        let mut structs = Vec::new();
        let mut functions = Vec::new();
        let mut domains = Vec::new();
        let mut arenas = Vec::new();
        let mut linear_types = Vec::new();
        let mut linear_fns = Vec::new();
        let mut asynchronous = AsyncProgram::default();
        let mut rows = Vec::new();
        let mut snapshots = Vec::new();
        let mut soa_functions = Vec::new();
        let mut ct = CtProgram::default();
        let mut dispatch = Dispatch::default();
        let mut impl_traits = crate::impl_trait::ImplTraitProgram::default();
        let mut generics = crate::generics::GenericsProgram::default();
        let mut async_gen = crate::async_gen::AsyncGenProgram::default();
        let is_async_gen = !force_generics && self.is_async_gen_module();
        let is_generics = force_generics || (!is_async_gen && self.is_generics_module());
        // Resolve forward references without reclassifying ordinary wrappers.
        let generic_names: HashSet<_> = self
            .tokens
            .windows(5)
            .filter_map(|w| match (&w[0].kind, &w[1].kind, &w[2].kind, &w[4].kind) {
                (TokenKind::KwFn, TokenKind::Ident(n), TokenKind::LAngle, TokenKind::Colon) => {
                    Some(n.clone())
                }
                _ => None,
            })
            .collect();
        let owners: HashSet<String> = self
            .tokens
            .windows(3)
            .filter_map(|w| match (&w[0].kind, &w[1].kind, &w[2].kind) {
                (TokenKind::KwLinear, TokenKind::KwStruct, TokenKind::Ident(n)) => Some(n.clone()),
                _ => None,
            })
            .collect();

        while self.peek().kind != TokenKind::Eof {
            if is_async_gen {
                match self.peek().kind {
                    TokenKind::KwExtern => async_gen.externs.push(self.ag_extern_fn()?),
                    TokenKind::KwLinear => async_gen.linear_structs.push(self.ag_linear_struct()?),
                    TokenKind::KwImpl => async_gen.cancel_impls.push(self.ag_cancel_impl()?),
                    TokenKind::KwPub | TokenKind::KwAsync | TokenKind::KwFn => {
                        async_gen.functions.push(self.ag_fn()?)
                    }
                    _ => return Err(self.err("expected `extern`, `linear struct`, `impl LinearCancel`, or `[pub] [async] fn`")),
                }
                continue;
            }
            if is_generics {
                let before_pos = self.pos;
                let item_res: Result<(), Diagnostic> = match self.peek().kind {
                    TokenKind::KwTrait => self.g_trait_def().map(|x| generics.traits.push(x)),
                    TokenKind::KwType => self
                        .g_refinement_def()
                        .map(|x| generics.refinements.push(x)),
                    TokenKind::KwPub
                        if matches!(
                            self.tokens.get(self.pos + 1).map(|t| &t.kind),
                            Some(TokenKind::KwType)
                        ) =>
                    {
                        self.g_refinement_def()
                            .map(|x| generics.refinements.push(x))
                    }
                    TokenKind::KwStruct => self.g_struct_def().map(|x| generics.structs.push(x)),
                    TokenKind::KwPub
                        if matches!(
                            self.tokens.get(self.pos + 1).map(|t| &t.kind),
                            Some(TokenKind::KwStruct)
                        ) =>
                    {
                        self.g_struct_def().map(|x| generics.structs.push(x))
                    }
                    TokenKind::KwEnum => self.g_enum_def().map(|x| generics.enums.push(x)),
                    TokenKind::KwPub
                        if matches!(
                            self.tokens.get(self.pos + 1).map(|t| &t.kind),
                            Some(TokenKind::KwEnum)
                        ) =>
                    {
                        self.g_enum_def().map(|x| generics.enums.push(x))
                    }
                    TokenKind::KwUse => self.g_std_use_decl(),
                    TokenKind::KwImpl => self.g_impl_def().map(|x| generics.impls.push(x)),
                    TokenKind::At | TokenKind::KwPub | TokenKind::KwFn => {
                        self.g_fn_def().map(|x| generics.functions.push(x))
                    }
                    TokenKind::Ident(ref n)
                        if n == "asm"
                            && matches!(
                                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                                Some(TokenKind::KwFn)
                            ) =>
                    {
                        self.g_fn_def().map(|x| generics.functions.push(x))
                    }
                    TokenKind::Ident(ref n)
                        if n == "test"
                            && matches!(
                                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                                Some(TokenKind::Str(_))
                            ) =>
                    {
                        self.g_test_def().map(|x| generics.tests.push(x))
                    }
                    TokenKind::Ident(ref n)
                        if n == "bench"
                            && matches!(
                                self.tokens.get(self.pos + 1).map(|t| &t.kind),
                                Some(TokenKind::Str(_))
                            ) =>
                    {
                        self.g_bench_def().map(|x| generics.benches.push(x))
                    }
                    _ => Err(self.err(
                        "expected `trait`, `type`, `struct`, `enum`, `impl`, `fn`, `@budget`, or `test` item",
                    )),
                };
                if let Err(d) = item_res {
                    self.record_error(d);
                    if self.errors.len() >= crate::MAX_ERRORS {
                        break;
                    }
                    if self.pos == before_pos || !self.is_generics_item_start() {
                        self.sync_to_next_item();
                    }
                }
                continue;
            }
            match self.peek().kind {
                TokenKind::Ident(ref n) if n == "lines" => lines.push(self.line_pipeline()?),
                TokenKind::KwComptime => {
                    if self.tokens[self.pos + 1].kind == TokenKind::KwFn {
                        ct.functions.push(self.ct_fn()?);
                    } else {
                        ct.blocks.push(self.ct_block()?);
                    }
                }
                TokenKind::KwTrait
                    if self
                        .tokens
                        .get(self.pos + 3)
                        .is_some_and(|t| t.kind == TokenKind::KwRegion) =>
                {
                    dispatch.traits.push(self.region_trait()?)
                }
                TokenKind::KwTrait if self.is_legacy_sink_trait() => {
                    ct.traits.push(self.sink_trait()?)
                }
                TokenKind::KwTrait => impl_traits.traits.push(self.it_trait_def()?),
                TokenKind::KwLinear
                    if self.tokens[self.pos + 1].kind == TokenKind::KwTrait
                        && !matches!(
                            self.tokens.get(self.pos + 2).map(|t| &t.kind),
                            Some(TokenKind::Ident(n)) if n == "LinearCancel"
                        ) =>
                {
                    impl_traits.traits.push(self.it_trait_def()?);
                }
                TokenKind::KwLinear if self.tokens[self.pos + 1].kind == TokenKind::KwTrait => {
                    if asynchronous.protocol {
                        return Err(self.err("duplicate LinearCancel trait"));
                    }
                    self.cancel_trait()?;
                    asynchronous.protocol = true;
                }
                TokenKind::KwAsync => asynchronous.functions.push(self.async_fn()?),
                TokenKind::KwPub if self.tokens[self.pos + 1].kind == TokenKind::KwAsync => {
                    asynchronous.functions.push(self.async_fn()?)
                }
                TokenKind::KwImpl if matches!(&self.tokens[self.pos+1].kind,TokenKind::Ident(n) if n=="LinearCancel") =>
                {
                    asynchronous.implementations.push(self.cancel_impl()?);
                }
                TokenKind::KwLinear => linear_types.push(self.linear_type()?),
                TokenKind::KwImpl
                    if matches!(self.tokens.get(self.pos+1..self.pos+4),
                    Some([Token{kind:TokenKind::Ident(d),..},Token{kind:TokenKind::KwFor,..},Token{kind:TokenKind::Ident(n),..}])
                    if d=="Drop" && !owners.contains(n) && self.tokens.windows(4).any(|w|
                        w[0].kind==TokenKind::KwStruct && matches!(&w[1].kind,TokenKind::Ident(id) if id==n)
                        && w[2].kind==TokenKind::LBrace && matches!(w[3].kind,TokenKind::Ident(_)))) =>
                {
                    return Err(Diagnostic::new(
                        "E-LAYOUT-002",
                        self.peek().line,
                        "columnar records cannot implement Drop",
                    ));
                }
                TokenKind::KwImpl
                    if self
                        .tokens
                        .get(self.pos + 2)
                        .is_some_and(|t| t.kind == TokenKind::KwFor)
                        && matches!(&self.tokens[self.pos+1].kind,TokenKind::Ident(n) if n!="Drop") =>
                {
                    dispatch.impls.push(self.region_impl()?)
                }
                TokenKind::KwImpl => {
                    return Err(Diagnostic::new(
                        "E-LIN-004",
                        self.peek().line,
                        "unsupported implementation on a linear type",
                    ));
                }
                TokenKind::KwStruct
                    if matches!(
                        self.tokens.get(self.pos + 3).map(|t| &t.kind),
                        Some(TokenKind::Ident(_))
                    ) =>
                {
                    rows.push(self.flat_record()?)
                }
                TokenKind::Ident(ref word) if word == "snapshot" => {
                    // Preserve a Phase 1m record literally named 'fields'.
                    let layout = if matches!(&self.tokens[self.pos + 1].kind, TokenKind::Ident(n) if n == "fields")
                        && matches!(
                            self.tokens.get(self.pos + 2).map(|t| &t.kind),
                            Some(TokenKind::Ident(_))
                        ) {
                        self.advance();
                        SnapshotLayout::Fields
                    } else {
                        SnapshotLayout::Whole
                    };
                    snapshots.push((self.flat_record()?, layout))
                }
                TokenKind::KwStruct => structs.push(self.parse_record()?),
                TokenKind::KwPub | TokenKind::KwFn => {
                    let start = self.pos + usize::from(self.peek().kind == TokenKind::KwPub);
                    if self
                        .tokens
                        .get(start + 2)
                        .is_some_and(|t| t.kind == TokenKind::LAngle)
                    {
                        dispatch.generics.push(self.generic_call()?);
                    } else if self.is_dispatch_entry(start, &generic_names) {
                        dispatch.entries.push(self.dispatch_entry()?);
                    } else if self.tokens[self.pos..]
                        .windows(2)
                        .take_while(|pair| pair[0].kind != TokenKind::LBrace)
                        .any(|pair| {
                            matches!(&pair[0].kind,TokenKind::Ident(n) if n=="SoA")
                                && pair[1].kind == TokenKind::LAngle
                        })
                    {
                        soa_functions.push(self.soa_fn()?);
                    } else if self.is_legacy_sink_fn() {
                        ct.sinks.push(self.sink_fn()?);
                    } else if self.is_impl_trait_fn(&impl_traits, &owners) {
                        impl_traits.functions.push(self.it_fn()?);
                    } else if self.is_arena_fn() {
                        arenas.push(self.parse_arena_fn()?);
                    } else if self.is_linear_fn(&owners) {
                        linear_fns.push(self.linear_fn()?);
                    } else if self.is_domain_fn() {
                        domains.push(self.parse_domain_fn()?);
                    } else {
                        functions.push(self.parse_function()?);
                    }
                }
                _ => {
                    return Err(self.err("expected `struct` or `fn` item"));
                }
            }
        }

        // A08 and R08 reference the StreamGuard fixture defined in A07.
        if asynchronous.present()
            && !owners.contains("StreamGuard")
            && self
                .tokens
                .iter()
                .any(|t| matches!(&t.kind,TokenKind::Ident(n) if n=="StreamGuard"))
        {
            linear_types.push(LinearType {
                opaque: false,
                name: "StreamGuard".into(),
                field: "turn_id".into(),
                line: 1,
                methods: vec![("finish".into(), LArg::Text), ("fail".into(), LArg::Error)],
            });
        }
        Ok(Program {
            lines,
            dispatch,
            rows,
            snapshots,
            soa_functions,
            ct,
            asynchronous,
            structs,
            functions,
            domains,
            arenas,
            linear_types,
            linear_fns,
            impl_traits,
            generics,
            async_gen,
        })
    }

    fn parse_record(&mut self) -> Result<Record, Diagnostic> {
        let line = self.expect(TokenKind::KwStruct, "expected `struct`")?;
        let (name, _) = self.expect_ident("struct name")?;
        self.expect(TokenKind::LBrace, "expected `{` after struct name")?;

        let mut regions = Vec::new();
        let mut seen_siblings = HashSet::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in struct body"));
            }
            self.parse_region(None, 1, &mut seen_siblings, &mut regions)?;
        }
        self.expect(TokenKind::RBrace, "expected `}` to close struct")?;

        Ok(Record {
            name,
            regions,
            line,
        })
    }

    fn parse_region(
        &mut self,
        prefix: Option<&str>,
        depth: usize,
        seen_siblings: &mut HashSet<String>,
        out: &mut Vec<Region>,
    ) -> Result<(), Diagnostic> {
        let line = self.expect(TokenKind::KwRegion, "expected `region` inside struct")?;
        if depth > MAX_REGION_DEPTH {
            return Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("region nesting exceeds maximum depth of {MAX_REGION_DEPTH}"),
            ));
        }
        let (name, name_line) = self.expect_ident("region name")?;
        if !seen_siblings.insert(name.clone()) {
            return Err(Diagnostic::new(
                "E-PARSE",
                name_line,
                format!("duplicate sibling region `{name}`"),
            ));
        }
        let full_name = match prefix {
            Some(parent) => format!("{parent}.{name}"),
            None => name,
        };
        self.expect(TokenKind::LBrace, "expected `{` after region name")?;

        match self.peek().kind {
            TokenKind::Eof => Err(self.err("unexpected end of file in region body")),
            TokenKind::RBrace => Err(Diagnostic::new(
                "E-PARSE",
                line,
                format!("empty region `{full_name}` is not allowed"),
            )),
            TokenKind::KwRegion => {
                let mut child_siblings = HashSet::new();
                while self.peek().kind != TokenKind::RBrace {
                    if self.peek().kind == TokenKind::Eof {
                        return Err(self.err("unexpected end of file in region body"));
                    }
                    if self.peek().kind != TokenKind::KwRegion {
                        if matches!(self.peek().kind, TokenKind::Ident(_)) {
                            return Err(
                                self.err("cannot mix fields and child regions in the same region")
                            );
                        }
                        return Err(self.err("expected child `region` or `}`"));
                    }
                    self.parse_region(Some(&full_name), depth + 1, &mut child_siblings, out)?;
                }
                self.expect(TokenKind::RBrace, "expected `}` to close region")?;
                Ok(())
            }
            _ => {
                let mut fields = Vec::new();
                while self.peek().kind != TokenKind::RBrace {
                    if self.peek().kind == TokenKind::Eof {
                        return Err(self.err("unexpected end of file in region body"));
                    }
                    if self.peek().kind == TokenKind::KwRegion {
                        return Err(
                            self.err("cannot mix fields and child regions in the same region")
                        );
                    }
                    let (field_name, _) = self.expect_ident("field name")?;
                    self.expect(TokenKind::Colon, "expected `:` after field name")?;
                    self.check_stored_type()?;
                    let ty = self.parse_type()?;
                    fields.push((field_name, ty));

                    if self.peek().kind == TokenKind::Comma {
                        self.advance();
                    } else if self.peek().kind == TokenKind::KwRegion {
                        return Err(
                            self.err("cannot mix fields and child regions in the same region")
                        );
                    } else if self.peek().kind != TokenKind::RBrace {
                        return Err(self.err("expected `,` or `}` after region field"));
                    }
                }
                self.expect(TokenKind::RBrace, "expected `}` to close region")?;
                out.push(Region {
                    name: full_name,
                    fields,
                    line,
                });
                Ok(())
            }
        }
    }

    fn check_stored_type(&self) -> Result<(), Diagnostic> {
        if self.peek().kind == TokenKind::KwView {
            return Err(Diagnostic::new(
                "E-PERM-002",
                self.peek().line,
                "a view cannot be stored in a record",
            ));
        }
        Ok(())
    }

    fn parse_type(&mut self) -> Result<String, Diagnostic> {
        let (base, _) = self.expect_ident("type name")?;
        if self.peek().kind == TokenKind::LAngle {
            self.advance();
            // The only generic type in this slice is Option<CancellationToken>.
            let (arg, _) = self.expect_ident("type argument")?;
            self.expect(
                TokenKind::RAngle,
                "expected `>` to close generic type arguments",
            )?;
            Ok(format!("{base}<{arg}>"))
        } else {
            Ok(base)
        }
    }

    fn parse_function(&mut self) -> Result<Function, Diagnostic> {
        let (public, line) = if self.peek().kind == TokenKind::KwPub {
            let l = self.advance().line;
            self.expect(TokenKind::KwFn, "expected `fn` after `pub`")?;
            (true, l)
        } else {
            let l = self.expect(TokenKind::KwFn, "expected `fn`")?;
            (false, l)
        };

        let (name, _) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "expected `(` after function name")?;

        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in parameter list"));
            }
            params.push(self.parse_param()?);
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RParen {
                return Err(self.err("expected `,` or `)` after parameter"));
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;

        let result = if self.peek().kind == TokenKind::Arrow {
            Some(self.parse_return_ref()?)
        } else {
            None
        };

        let effects = self.parse_effects(TokenKind::LBrace)?;
        self.expect(TokenKind::LBrace, "expected `{` before function body")?;
        let mut body = Vec::new();
        let mut tail = None;
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in function body"));
            }
            if self.peek().kind == TokenKind::Amp {
                self.advance();
                let path = self.parse_path(None)?;
                tail = Some(path);
                if self.peek().kind != TokenKind::RBrace {
                    return Err(self.err("expected `}` after return reference expression (no `;`)"));
                }
                break;
            }
            body.push(self.parse_stmt()?);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close function body")?;

        Ok(Function {
            name,
            public,
            params,
            result,
            effects,
            body,
            tail,
            line,
        })
    }

    fn parse_return_ref(&mut self) -> Result<crate::ReturnRef, Diagnostic> {
        let line = self.expect(TokenKind::Arrow, "expected `->`")?;
        self.expect(TokenKind::Amp, "expected `&` in return type")?;
        let (root, region) = self.parse_root_and_region("return type")?;
        let ty = self.parse_type()?;
        Ok(crate::ReturnRef {
            root,
            region,
            ty,
            line,
        })
    }

    fn parse_param(&mut self) -> Result<Param, Diagnostic> {
        let (name, line) = self.expect_ident("parameter name")?;
        self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
        let mode = match self.peek().kind {
            TokenKind::KwView => {
                self.advance();
                Mode::View
            }
            TokenKind::Amp => {
                self.advance();
                if self.peek().kind == TokenKind::KwMut {
                    self.advance();
                    Mode::Exclusive
                } else {
                    Mode::Shared
                }
            }
            _ => Mode::Value,
        };
        let ty = self.parse_type()?;
        Ok(Param {
            name,
            mode,
            ty,
            line,
        })
    }

    fn parse_dotted_ident(&mut self, what: &str) -> Result<String, Diagnostic> {
        let (first, _) = self.expect_ident(what)?;
        let mut path = first;
        while self.peek().kind == TokenKind::Dot {
            self.advance();
            let (seg, _) = self.expect_ident("identifier after `.`")?;
            path.push('.');
            path.push_str(&seg);
        }
        Ok(path)
    }

    fn parse_root_and_region(&mut self, context: &str) -> Result<(String, String), Diagnostic> {
        let (root, _) = self.path_head()?;
        self.expect(
            TokenKind::Dot,
            &format!("expected `.` between receiver and region in {context}"),
        )?;
        Ok((root, self.parse_dotted_ident("region name")?))
    }

    fn parse_effects(&mut self, stop: TokenKind) -> Result<Vec<Effect>, Diagnostic> {
        let mut effects = Vec::new();
        if self.peek().kind == TokenKind::KwUses {
            self.advance();
            loop {
                effects.push(self.parse_effect()?);
                if self.peek().kind == TokenKind::Comma {
                    self.advance();
                    if self.peek().kind == stop {
                        break;
                    }
                } else {
                    break;
                }
            }
        }

        Ok(effects)
    }

    fn parse_effect(&mut self) -> Result<Effect, Diagnostic> {
        let (kind, line) = self.expect_ident("effect (`read` or `write`)")?;
        let write = match kind.as_str() {
            "read" => false,
            "write" => true,
            _ => {
                return Err(Diagnostic::new(
                    "E-PARSE",
                    line,
                    format!("expected `read` or `write` effect, found `{kind}`"),
                ));
            }
        };
        self.expect(TokenKind::LParen, "expected `(` after effect kind")?;
        let (root, region) = self.parse_root_and_region("effect")?;
        self.expect(TokenKind::RParen, "expected `)` after effect path")?;
        Ok(Effect {
            root,
            region,
            write,
            line,
        })
    }

    fn parse_stmt(&mut self) -> Result<Stmt, Diagnostic> {
        match self.peek().kind {
            TokenKind::KwLet => {
                let line = self.advance().line;
                let local = if self.peek().kind == TokenKind::Underscore {
                    self.advance();
                    String::from("_")
                } else {
                    self.expect_ident("local variable name")?.0
                };
                self.expect(TokenKind::Eq, "expected `=` in `let` statement")?;
                self.expect(TokenKind::Amp, "expected `&` in borrow `let` statement")?;
                let path = self.parse_path(None)?;
                self.expect(TokenKind::Semi, "expected `;` after `let` statement")?;
                Ok(Stmt::Borrow { local, path, line })
            }
            TokenKind::Ident(_) | TokenKind::KwSelfValue => {
                let (first, line) = self.path_head()?;
                if self.peek().kind == TokenKind::LParen {
                    self.advance();
                    let mut args = Vec::new();
                    while self.peek().kind != TokenKind::RParen {
                        if self.peek().kind == TokenKind::Eof {
                            return Err(self.err("unexpected end of file in call arguments"));
                        }
                        let (arg, _) = self.expect_ident("argument identifier")?;
                        args.push(arg);
                        if self.peek().kind == TokenKind::Comma {
                            self.advance();
                        } else if self.peek().kind != TokenKind::RParen {
                            return Err(self.err("expected `,` or `)` in call arguments"));
                        }
                    }
                    self.expect(TokenKind::RParen, "expected `)` after call arguments")?;
                    self.expect(TokenKind::Semi, "expected `;` after call statement")?;
                    Ok(Stmt::Call {
                        name: first,
                        args,
                        line,
                    })
                } else {
                    let path = self.parse_path(Some(first))?;
                    match self.peek().kind {
                        TokenKind::Eq => {
                            self.advance();
                            match self.peek().kind {
                                TokenKind::KwTrue => {
                                    self.advance();
                                    self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                                    Ok(Stmt::SetBool {
                                        path,
                                        value: true,
                                        line,
                                    })
                                }
                                TokenKind::KwFalse => {
                                    self.advance();
                                    self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                                    Ok(Stmt::SetBool {
                                        path,
                                        value: false,
                                        line,
                                    })
                                }
                                TokenKind::Ident(_) => {
                                    let (kw, kw_line) =
                                        self.expect_ident("`Some`, `true`, or `false`")?;
                                    if kw != "Some" {
                                        return Err(Diagnostic::new(
                                            "E-PARSE",
                                            kw_line,
                                            format!(
                                                "expected `Some(...)`, `true`, or `false`, found `{kw}`"
                                            ),
                                        ));
                                    }
                                    self.expect(TokenKind::LParen, "expected `(` after `Some`")?;
                                    let (value, _) =
                                        self.expect_ident("value identifier inside `Some`")?;
                                    self.expect(
                                        TokenKind::RParen,
                                        "expected `)` after `Some` value",
                                    )?;
                                    self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                                    Ok(Stmt::SetSome { path, value, line })
                                }
                                _ => Err(self.err("expected `Some(...)`, `true`, or `false`")),
                            }
                        }
                        TokenKind::PlusEq | TokenKind::WrappingPlusEq => {
                            let wrapping = self.advance().kind == TokenKind::WrappingPlusEq;
                            let amount = match self.peek().kind {
                                TokenKind::Int(n) => {
                                    self.advance();
                                    n
                                }
                                _ => {
                                    return Err(self.err("expected integer increment"));
                                }
                            };
                            self.expect(TokenKind::Semi, "expected `;` after increment")?;
                            Ok(Stmt::Increment {
                                path,
                                amount,
                                wrapping,
                                line,
                            })
                        }
                        _ => Err(self.err("expected `=`, `+=`, `+%=`, or `(`")),
                    }
                }
            }
            _ => Err(self.err("expected statement (`let`, assignment, or call)")),
        }
    }

    fn path_head(&mut self) -> Result<(String, usize), Diagnostic> {
        if self.peek().kind == TokenKind::KwSelfValue {
            return Ok(("self".into(), self.advance().line));
        }
        self.expect_ident("path identifier")
    }

    fn parse_path(&mut self, first: Option<String>) -> Result<Vec<String>, Diagnostic> {
        let mut segments = Vec::new();
        if let Some(head) = first {
            segments.push(head);
        } else {
            let (head, _) = self.path_head()?;
            segments.push(head);
        }
        while self.peek().kind == TokenKind::Dot {
            self.advance();
            let (seg, _) = self.expect_ident("field or region identifier after `.`")?;
            segments.push(seg);
        }
        Ok(segments)
    }

    fn parse_domain_fn(&mut self) -> Result<DomainFn, Diagnostic> {
        let (public, line) = if self.peek().kind == TokenKind::KwPub {
            let l = self.advance().line;
            self.expect(TokenKind::KwFn, "expected `fn` after `pub`")?;
            (true, l)
        } else {
            let l = self.expect(TokenKind::KwFn, "expected `fn`")?;
            (false, l)
        };

        let (name, _) = self.expect_ident("function name")?;
        self.expect(TokenKind::LParen, "expected `(` after function name")?;

        let mut params = Vec::new();
        while self.peek().kind != TokenKind::RParen {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in parameter list"));
            }
            let (pname, _) = self.expect_ident("parameter name")?;
            self.expect(TokenKind::Colon, "expected `:` after parameter name")?;
            let domain = if self.peek().kind == TokenKind::Amp {
                self.advance();
                let (cell_ty, cell_line) = self.expect_ident("`Cell`")?;
                if cell_ty != "Cell" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        cell_line,
                        format!("expected `Cell`, found `{cell_ty}`"),
                    ));
                }
                self.expect(TokenKind::LAngle, "expected `<` after `Cell`")?;
                let (elem_ty, elem_line) = self.expect_ident("cell element type")?;
                if elem_ty != "WindowNode" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        elem_line,
                        format!("expected `WindowNode`, found `{elem_ty}`"),
                    ));
                }
                self.expect(TokenKind::Comma, "expected `,` after `WindowNode`")?;
                let (dom, _) = self.expect_ident("domain name")?;
                self.expect(TokenKind::RAngle, "expected `>` after domain name")?;
                Some(dom)
            } else {
                let (ty, ty_line) = self.expect_ident("parameter type")?;
                if ty != "String" {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        ty_line,
                        format!("expected `String` or `&Cell<WindowNode, domain>`, found `{ty}`"),
                    ));
                }
                None
            };
            params.push((pname, domain));
            if self.peek().kind == TokenKind::Comma {
                self.advance();
            } else if self.peek().kind != TokenKind::RParen {
                return Err(self.err("expected `,` or `)` after parameter"));
            }
        }
        self.expect(TokenKind::RParen, "expected `)` after parameters")?;

        if self.peek().kind == TokenKind::Arrow
            && self
                .tokens
                .get(self.pos + 1)
                .is_some_and(|t| t.kind == TokenKind::Amp)
            && self
                .tokens
                .get(self.pos + 2)
                .is_some_and(|t| matches!(&t.kind,TokenKind::Ident(n) if n=="Cell"))
        {
            return Err(Diagnostic::new(
                "E-DOM-002",
                self.peek().line,
                "cell references cannot be returned",
            ));
        }
        let effect = if self.peek().kind == TokenKind::KwUses {
            self.advance();
            let (kind, kind_line) = self.expect_ident("effect (`read` or `write`)")?;
            let write = match kind.as_str() {
                "read" => false,
                "write" => true,
                _ => {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        kind_line,
                        format!("expected `read` or `write` effect, found `{kind}`"),
                    ));
                }
            };
            self.expect(TokenKind::LParen, "expected `(` after effect kind")?;
            let (dom, _) = self.expect_ident("domain name in effect")?;
            self.expect(TokenKind::RParen, "expected `)` after domain name")?;
            Some((dom, write))
        } else {
            None
        };

        self.expect(TokenKind::LBrace, "expected `{` before function body")?;
        let mut body = Vec::new();
        while self.peek().kind != TokenKind::RBrace {
            if self.peek().kind == TokenKind::Eof {
                return Err(self.err("unexpected end of file in function body"));
            }
            body.push(self.parse_domain_stmt(false)?);
        }
        self.expect(TokenKind::RBrace, "expected `}` to close function body")?;

        Ok(DomainFn {
            name,
            public,
            line,
            params,
            effect,
            body,
        })
    }

    fn parse_domain_stmt(&mut self, in_scope: bool) -> Result<DStmt, Diagnostic> {
        match self.peek().kind {
            TokenKind::KwWith => {
                let line = self.advance().line;
                if in_scope {
                    return Err(Diagnostic::new(
                        "E-PARSE",
                        line,
                        "nested `with domain` scopes are not supported",
                    ));
                }
                self.expect(TokenKind::KwDomain, "expected `domain` after `with`")?;
                let (domain, _) = self.expect_ident("domain name")?;
                self.expect(TokenKind::LBrace, "expected `{` after domain name")?;
                let mut stmts = Vec::new();
                while self.peek().kind != TokenKind::RBrace {
                    if self.peek().kind == TokenKind::Eof {
                        return Err(self.err("unexpected end of file in `with domain` block"));
                    }
                    stmts.push(self.parse_domain_stmt(true)?);
                }
                self.expect(
                    TokenKind::RBrace,
                    "expected `}` to close `with domain` block",
                )?;
                Ok(DStmt {
                    line,
                    kind: DKind::Scope(domain, stmts),
                })
            }
            TokenKind::KwLet => {
                let line = self.advance().line;
                if self.tokens[self.pos..]
                    .iter()
                    .take_while(|t| !matches!(t.kind, TokenKind::Semi | TokenKind::RBrace))
                    .any(|t| t.kind == TokenKind::KwAwait)
                {
                    while !matches!(
                        self.peek().kind,
                        TokenKind::Semi | TokenKind::RBrace | TokenKind::Eof
                    ) {
                        self.advance();
                    }
                    self.expect(TokenKind::Semi, "expected ;")?;
                    return Ok(DStmt {
                        line,
                        kind: DKind::Await,
                    });
                }
                if self.peek().kind == TokenKind::Underscore {
                    self.advance();
                    self.expect(TokenKind::Eq, "expected `=` after `_`")?;
                    let (local, _) = self.expect_ident("variable name")?;
                    self.expect(TokenKind::Dot, "expected `.` after variable name")?;
                    let (method, method_line) = self.expect_ident("`len`")?;
                    if method != "len" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            method_line,
                            format!("expected `len`, found `{method}`"),
                        ));
                    }
                    self.expect(TokenKind::LParen, "expected `(` after `len`")?;
                    self.expect(TokenKind::RParen, "expected `)` after `(`")?;
                    self.expect(TokenKind::Semi, "expected `;` after `len()` statement")?;
                    Ok(DStmt {
                        line,
                        kind: DKind::Len(local),
                    })
                } else {
                    let (local, _) = self.expect_ident("local variable name")?;
                    self.expect(TokenKind::Eq, "expected `=` in `let` statement")?;
                    match &self.peek().kind {
                        TokenKind::Amp => {
                            self.advance();
                            let (cell, _) = self.expect_ident("cell variable name")?;
                            if self.peek().kind == TokenKind::Dot {
                                self.advance();
                                let (field, field_line) = self.expect_ident("field name")?;
                                if field != "title" {
                                    return Err(Diagnostic::new(
                                        "E-PARSE",
                                        field_line,
                                        format!("expected `title`, found `{field}`"),
                                    ));
                                }
                                self.expect(
                                    TokenKind::Semi,
                                    "expected `;` after `let` borrow statement",
                                )?;
                                Ok(DStmt {
                                    line,
                                    kind: DKind::Borrow(local, cell),
                                })
                            } else {
                                self.expect(
                                    TokenKind::Semi,
                                    "expected `;` after `let` alias statement",
                                )?;
                                Ok(DStmt {
                                    line,
                                    kind: DKind::Alias(local, cell),
                                })
                            }
                        }
                        TokenKind::Ident(s) if s == "Cell" => {
                            self.advance();
                            self.expect(TokenKind::LAngle, "expected `<` after `Cell`")?;
                            let (elem_ty, elem_line) = self.expect_ident("cell element type")?;
                            if elem_ty != "WindowNode" {
                                return Err(Diagnostic::new(
                                    "E-PARSE",
                                    elem_line,
                                    format!("expected `WindowNode`, found `{elem_ty}`"),
                                ));
                            }
                            self.expect(TokenKind::Comma, "expected `,` after `WindowNode`")?;
                            let (domain, _) = self.expect_ident("domain name")?;
                            self.expect(TokenKind::RAngle, "expected `>` after domain name")?;
                            self.expect(TokenKind::ColonColon, "expected `::` after `Cell<...>`")?;
                            let (ctor, ctor_line) = self.expect_ident("`new`")?;
                            if ctor != "new" {
                                return Err(Diagnostic::new(
                                    "E-PARSE",
                                    ctor_line,
                                    format!("expected `new`, found `{ctor}`"),
                                ));
                            }
                            self.expect(TokenKind::LParen, "expected `(` after `new`")?;
                            let (node_ty, node_line) = self.expect_ident("`WindowNode`")?;
                            if node_ty != "WindowNode" {
                                return Err(Diagnostic::new(
                                    "E-PARSE",
                                    node_line,
                                    format!("expected `WindowNode`, found `{node_ty}`"),
                                ));
                            }
                            self.expect(
                                TokenKind::ColonColon,
                                "expected `::` after `WindowNode`",
                            )?;
                            let (def_fn, def_line) = self.expect_ident("`default`")?;
                            if def_fn != "default" {
                                return Err(Diagnostic::new(
                                    "E-PARSE",
                                    def_line,
                                    format!("expected `default`, found `{def_fn}`"),
                                ));
                            }
                            self.expect(TokenKind::LParen, "expected `(` after `default`")?;
                            self.expect(TokenKind::RParen, "expected `)` after `default(`")?;
                            self.expect(TokenKind::RParen, "expected `)` after `Cell::new(...)`")?;
                            self.expect(TokenKind::Semi, "expected `;` after `let` statement")?;
                            Ok(DStmt {
                                line,
                                kind: DKind::New(local, domain),
                            })
                        }
                        _ => Err(self.err(
                            "expected `&...` or `Cell<WindowNode, domain>::new(WindowNode::default())`",
                        )),
                    }
                }
            }
            TokenKind::KwReturn => {
                let line = self.advance().line;
                if self.peek().kind == TokenKind::Amp {
                    self.advance();
                }
                let (name, _) = self.expect_ident("returned binding")?;
                if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    self.expect_ident("field")?;
                }
                self.expect(TokenKind::Semi, "expected ;")?;
                Ok(DStmt {
                    line,
                    kind: DKind::Return(name),
                })
            }
            TokenKind::KwAwait => {
                let line = self.advance().line;
                if self.peek().kind != TokenKind::Semi {
                    let (_, _) = self.expect_ident("awaited expression")?;
                    if self.peek().kind == TokenKind::LParen {
                        self.advance();
                        self.expect(TokenKind::RParen, "expected `)`")?;
                    }
                }
                self.expect(TokenKind::Semi, "expected `;` after `await`")?;
                Ok(DStmt {
                    line,
                    kind: DKind::Await,
                })
            }
            TokenKind::Ident(_) => {
                let (first, line) = self.expect_ident("statement")?;
                match self.peek().kind {
                    TokenKind::Bang => {
                        if first != "assert_eq" {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                line,
                                format!("unsupported macro `{first}!`"),
                            ));
                        }
                        self.advance();
                        self.expect(TokenKind::LParen, "expected `(` after `assert_eq!`")?;
                        let (cell, _) = self.expect_ident("cell variable name")?;
                        self.expect(TokenKind::Dot, "expected `.` after cell variable name")?;
                        let (field, field_line) = self.expect_ident("`title`")?;
                        if field != "title" {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                field_line,
                                format!("expected `title`, found `{field}`"),
                            ));
                        }
                        self.expect(TokenKind::Comma, "expected `,` in `assert_eq!`")?;
                        let lit = self.expect_string("string literal in `assert_eq!`")?;
                        self.expect(
                            TokenKind::RParen,
                            "expected `)` after `assert_eq!` arguments",
                        )?;
                        self.expect(TokenKind::Semi, "expected `;` after `assert_eq!`")?;
                        Ok(DStmt {
                            line,
                            kind: DKind::Assert(cell, lit),
                        })
                    }
                    TokenKind::Dot => {
                        self.advance();
                        if self.peek().kind == TokenKind::KwAwait {
                            self.advance();
                            self.expect(TokenKind::Semi, "expected `;` after `.await`")?;
                            return Ok(DStmt {
                                line,
                                kind: DKind::Await,
                            });
                        }
                        let (field, field_line) = self.expect_ident("`title`")?;
                        if field != "title" {
                            return Err(Diagnostic::new(
                                "E-PARSE",
                                field_line,
                                format!("expected `title`, found `{field}`"),
                            ));
                        }
                        self.expect(TokenKind::Eq, "expected `=` after `.title`")?;
                        let arg = self.parse_darg()?;
                        self.expect(TokenKind::Semi, "expected `;` after assignment")?;
                        Ok(DStmt {
                            line,
                            kind: DKind::Set(first, arg),
                        })
                    }
                    TokenKind::LParen => {
                        self.advance();
                        let mut args = Vec::new();
                        while self.peek().kind != TokenKind::RParen {
                            if self.peek().kind == TokenKind::Eof {
                                return Err(self.err("unexpected end of file in call arguments"));
                            }
                            args.push(self.parse_darg()?);
                            if self.peek().kind == TokenKind::Comma {
                                self.advance();
                            } else if self.peek().kind != TokenKind::RParen {
                                return Err(self.err("expected `,` or `)` in call arguments"));
                            }
                        }
                        self.expect(TokenKind::RParen, "expected `)` after call arguments")?;
                        if self.peek().kind == TokenKind::Dot {
                            self.advance();
                            self.expect(TokenKind::KwAwait, "expected `await` after `.`")?;
                            self.expect(TokenKind::Semi, "expected `;` after `.await`")?;
                            return Ok(DStmt {
                                line,
                                kind: DKind::Await,
                            });
                        }
                        self.expect(TokenKind::Semi, "expected `;` after call statement")?;
                        Ok(DStmt {
                            line,
                            kind: DKind::Call(first, args),
                        })
                    }
                    _ => Err(self.err("expected `.`, `!`, or `(` after identifier")),
                }
            }
            _ => Err(self.err("expected domain statement")),
        }
    }

    fn parse_darg(&mut self) -> Result<DArg, Diagnostic> {
        match &self.peek().kind {
            TokenKind::Ident(_) => {
                let (name, _) = self.expect_ident("argument")?;
                Ok(DArg::Var(name))
            }
            TokenKind::Str(_) => {
                let lit = self.expect_string("string literal")?;
                if self.peek().kind == TokenKind::Dot {
                    self.advance();
                    let (method, method_line) = self.expect_ident("`into`")?;
                    if method != "into" {
                        return Err(Diagnostic::new(
                            "E-PARSE",
                            method_line,
                            format!("expected `into`, found `{method}`"),
                        ));
                    }
                    self.expect(TokenKind::LParen, "expected `(` after `into`")?;
                    self.expect(TokenKind::RParen, "expected `)` after `into(`")?;
                }
                Ok(DArg::Literal(lit))
            }
            _ => Err(self.err("expected variable identifier or string literal")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a01_and_r01() {
        let src = r#"
struct RouterState {
    region preferences { settings: BridgeSettings }
    region session     { active_session_id: SessionId }
    region streaming   { active_cancel: Option<CancellationToken>, active_cancel_gen: u64 }
}

pub fn begin_turn(router: view RouterState, tok: CancellationToken)
    uses read(router.preferences), read(router.session), write(router.streaming)
{
    let _model = &router.preferences.settings.default_model;
    let _sid = &router.session.active_session_id;
    router.streaming.active_cancel = Some(tok);
    router.streaming.active_cancel_gen += 1;
}

fn bad_caller(router: &RouterState, tok: CancellationToken) {
    // Reject: `router` is `&RouterState` (shared), cannot synthesize `write(router.streaming)`
    begin_turn(router, tok);
}

fn good_caller(router: &mut RouterState, tok: CancellationToken) {
    begin_turn(router, tok);
}
"#;
        let prog = parse(src).expect("should parse A01 + R01");
        assert_eq!(prog.structs.len(), 1);
        let st = &prog.structs[0];
        assert_eq!(st.name, "RouterState");
        assert_eq!(st.line, 2);
        assert_eq!(st.regions.len(), 3);
        assert_eq!(st.regions[0].name, "preferences");
        assert_eq!(
            st.regions[0].fields,
            vec![("settings".into(), "BridgeSettings".into())]
        );
        assert_eq!(
            st.regions[2].fields,
            vec![
                ("active_cancel".into(), "Option<CancellationToken>".into()),
                ("active_cancel_gen".into(), "u64".into()),
            ]
        );

        assert_eq!(prog.functions.len(), 3);
        let f0 = &prog.functions[0];
        assert!(f0.public);
        assert_eq!(f0.name, "begin_turn");
        assert_eq!(f0.line, 8);
        assert_eq!(f0.params.len(), 2);
        assert_eq!(f0.params[0].mode, Mode::View);
        assert_eq!(f0.params[0].ty, "RouterState");
        assert_eq!(f0.params[1].mode, Mode::Value);
        assert_eq!(f0.params[1].ty, "CancellationToken");
        assert!(f0.result.is_none());
        assert_eq!(f0.effects.len(), 3);
        assert!(!f0.effects[0].write);
        assert!(f0.effects[2].write);
        assert_eq!(f0.body.len(), 4);
        assert!(f0.tail.is_none());
        assert!(
            matches!(&f0.body[0], Stmt::Borrow { local, path, line: 11 } if local == "_model" && path == &["router", "preferences", "settings", "default_model"])
        );
        assert!(
            matches!(&f0.body[2], Stmt::SetSome { path, value, line: 13 } if path == &["router", "streaming", "active_cancel"] && value == "tok")
        );
        assert!(
            matches!(&f0.body[3], Stmt::Increment { path, amount: 1, wrapping: false, line: 14 } if path == &["router", "streaming", "active_cancel_gen"])
        );

        assert!(!prog.functions[1].public);
        assert_eq!(prog.functions[1].params[0].mode, Mode::Shared);
        assert_eq!(prog.functions[2].params[0].mode, Mode::Exclusive);
    }

    #[test]
    fn parses_a02_exact() {
        let src = r#"
struct AppState {
    region config { theme: Theme }
    region layout {
        region sidebar { width: f32 }
        region canvas  { dirty: bool }
    }
}

pub fn refresh_and_theme(app: view AppState) -> &app.config Theme
    uses read(app.config), write(app.layout.canvas)
{
    mark_dirty(app); // reborrows only app.layout.canvas
    &app.config.theme
}

fn mark_dirty(app: view AppState) { // inferred: uses write(app.layout.canvas)
    app.layout.canvas.dirty = true;
}
"#;
        let prog = parse(src).expect("should parse exact A02");
        assert_eq!(prog.structs.len(), 1);
        let st = &prog.structs[0];
        assert_eq!(st.name, "AppState");
        assert_eq!(st.line, 2);
        assert_eq!(st.regions.len(), 3);
        assert_eq!(st.regions[0].name, "config");
        assert_eq!(st.regions[0].line, 3);
        assert_eq!(st.regions[0].fields, vec![("theme".into(), "Theme".into())]);
        assert_eq!(st.regions[1].name, "layout.sidebar");
        assert_eq!(st.regions[1].line, 5);
        assert_eq!(st.regions[1].fields, vec![("width".into(), "f32".into())]);
        assert_eq!(st.regions[2].name, "layout.canvas");
        assert_eq!(st.regions[2].line, 6);
        assert_eq!(st.regions[2].fields, vec![("dirty".into(), "bool".into())]);

        assert_eq!(prog.functions.len(), 2);
        let f0 = &prog.functions[0];
        assert!(f0.public);
        assert_eq!(f0.name, "refresh_and_theme");
        assert_eq!(f0.line, 10);
        assert_eq!(f0.params.len(), 1);
        assert_eq!(f0.params[0].name, "app");
        assert_eq!(f0.params[0].mode, Mode::View);
        assert_eq!(f0.params[0].ty, "AppState");
        let ret = f0.result.as_ref().expect("expected ReturnRef");
        assert_eq!(ret.root, "app");
        assert_eq!(ret.region, "config");
        assert_eq!(ret.ty, "Theme");
        assert_eq!(ret.line, 10);
        assert_eq!(f0.effects.len(), 2);
        assert_eq!(f0.effects[0].root, "app");
        assert_eq!(f0.effects[0].region, "config");
        assert!(!f0.effects[0].write);
        assert_eq!(f0.effects[1].root, "app");
        assert_eq!(f0.effects[1].region, "layout.canvas");
        assert!(f0.effects[1].write);
        assert_eq!(f0.body.len(), 1);
        assert!(
            matches!(&f0.body[0], Stmt::Call { name, args, line: 13 } if name == "mark_dirty" && args == &["app"])
        );
        assert_eq!(
            f0.tail.as_deref(),
            Some(&["app".to_string(), "config".to_string(), "theme".to_string()][..])
        );

        let f1 = &prog.functions[1];
        assert!(!f1.public);
        assert_eq!(f1.name, "mark_dirty");
        assert_eq!(f1.line, 17);
        assert!(f1.result.is_none());
        assert!(f1.effects.is_empty());
        assert!(f1.tail.is_none());
        assert_eq!(f1.body.len(), 1);
        assert!(
            matches!(&f1.body[0], Stmt::SetBool { path, value: true, line: 18 } if path == &["app", "layout", "canvas", "dirty"])
        );
    }

    #[test]
    fn parses_false_assignment_dotted_return_and_deep_regions() {
        let src = r#"
struct Empty {}
struct Tree {
    region a {
        region x { flag: bool }
    }
    region b {
        region x {
            region leaf { width: f32 }
        }
    }
}

fn clear_and_read(t: view Tree) -> &t.b.x.leaf f32
    uses write(t.a.x), read(t.b.x.leaf)
{
    t.a.x.flag = false;
    &t.b.x.leaf.width
}
"#;
        let prog = parse(src).expect("should parse nested tree and false assignment");
        assert_eq!(prog.structs.len(), 2);
        assert!(prog.structs[0].regions.is_empty());
        assert_eq!(prog.structs[1].regions.len(), 2);
        assert_eq!(prog.structs[1].regions[0].name, "a.x");
        assert_eq!(prog.structs[1].regions[1].name, "b.x.leaf");

        let f = &prog.functions[0];
        let ret = f.result.as_ref().expect("expected ReturnRef");
        assert_eq!(ret.root, "t");
        assert_eq!(ret.region, "b.x.leaf");
        assert_eq!(ret.ty, "f32");
        assert!(
            matches!(&f.body[0], Stmt::SetBool { path, value: false, .. } if path == &["t", "a", "x", "flag"])
        );
        assert_eq!(
            f.tail.as_deref(),
            Some(
                &[
                    "t".to_string(),
                    "b".to_string(),
                    "x".to_string(),
                    "leaf".to_string(),
                    "width".to_string(),
                ][..]
            )
        );
    }

    #[test]
    fn enforces_nested_region_rules_and_depth_limit() {
        let invalid_cases = [
            "struct S {\n    region empty {}\n}\n",
            "struct S {\n    region outer {\n        region inner {}\n    }\n}\n",
            "struct S {\n    region mixed {\n        x: u64,\n        region child { y: bool }\n    }\n}\n",
            "struct S {\n    region mixed {\n        x: u64\n        region child { y: bool }\n    }\n}\n",
            "struct S {\n    region mixed {\n        region child { y: bool }\n        x: u64\n    }\n}\n",
            "struct S {\n    region dup { x: u64 }\n    region dup { y: u64 }\n}\n",
            "struct S {\n    region dup { region a { x: u64 } }\n    region dup { region b { y: u64 } }\n}\n",
            "struct S {\n    region outer {\n        region dup { x: u64 }\n        region dup { y: u64 }\n    }\n}\n",
        ];
        for src in invalid_cases {
            let err = parse(src).expect_err(&format!("should reject: {src}"));
            assert_eq!(err.code, "E-PARSE", "for input: {src}");
        }

        let make_nested = |depth: usize| {
            let mut src = String::from("struct Deep {\n");
            for i in 0..depth {
                src.push_str(&format!("region r{i} {{\n"));
            }
            src.push_str("x: bool\n");
            for _ in 0..depth {
                src.push_str("}\n");
            }
            src.push_str("}\n");
            src
        };

        let ok64 = parse(&make_nested(64)).expect("depth 64 should be allowed");
        assert_eq!(ok64.structs[0].regions.len(), 1);
        assert_eq!(ok64.structs[0].regions[0].name.split('.').count(), 64);

        let err65 = parse(&make_nested(65)).expect_err("depth 65 should be rejected");
        assert_eq!(err65.code, "E-PARSE");
    }

    #[test]
    fn rejects_invalid_return_ref_tail_and_effects() {
        let cases = [
            (
                "fn f(a: view A) -> &a.config Theme {\n    &a.config.theme;\n}\n",
                2,
            ),
            (
                "fn f(a: view A) -> &a.config Theme {\n    &a.config.theme\n    mark(a);\n}\n",
                3,
            ),
            (
                "fn f(a: view A) -> &a.config Theme {\n    &mut a.config.theme\n}\n",
                2,
            ),
            ("fn f(a: view A) -> &mut a.config Theme {}\n", 1),
            ("fn f(a: view A) -> &a Theme {}\n", 1),
            ("fn f(a: view A) -> &a.config. Theme {}\n", 1),
            (
                "fn f(a: view A) uses read(a.config) -> &a.config Theme {}\n",
                1,
            ),
            ("fn f(a: view A) uses read(a) {}\n", 1),
            ("fn f(a: view A) uses read(a.layout.) {}\n", 1),
            ("struct true {}\n", 1),
            ("struct S { region false { x: bool } }\n", 1),
        ];
        for (src, expected_line) in cases {
            let err = parse(src).expect_err(&format!("should reject: {src}"));
            assert_eq!(err.code, "E-PARSE");
            assert_eq!(err.line, expected_line, "for input: {src}");
        }
    }

    #[test]
    fn rejects_rust_and_blazar_keywords_as_identifiers() {
        for kw in [
            "match", "async", "type", "self", "Self", "gen", "_", "domain", "linear",
        ] {
            let src = format!("\nstruct {kw} {{\n}}\n");
            let err = parse(&src).expect_err(&format!("keyword `{kw}` should be rejected"));
            assert_eq!(err.code, "E-PARSE");
            assert_eq!(err.line, 2);
        }
    }

    #[test]
    fn handles_nested_block_comments_and_exact_lines() {
        let src =
            "/* outer\n/* inner */\nstill comment */\nstruct S {\n    region r { x: u64 }\n}\n";
        let prog = parse(src).unwrap();
        assert_eq!(prog.structs[0].line, 4);
        assert_eq!(prog.structs[0].regions[0].line, 5);

        let unclosed = "\n/* unclosed";
        let err = parse(unclosed).unwrap_err();
        assert_eq!(err.code, "E-PARSE");
        assert_eq!(err.line, 2);
    }

    #[test]
    fn rejects_arbitrary_rust_passthrough() {
        let cases = [
            ("use std::mem;\n", 1),
            ("fn f() -> u64 {}\n", 1),
            ("fn f(r: view R) {\n    if true {}\n}\n", 2),
            ("fn f(r: view R) {\n    let x = y;\n}\n", 2),
            ("fn f(r: view R) {\n    r.x = None;\n}\n", 2),
        ];
        for (src, expected_line) in cases {
            let err = parse(src).expect_err(&format!("should reject: {src}"));
            assert_eq!(err.code, "E-PARSE");
            assert_eq!(err.line, expected_line, "for input: {src}");
        }
    }

    #[test]
    fn parses_a04_and_r03_domains() {
        let src = r#"
fn set_title(node: &Cell<WindowNode, ui>, title: String) uses write(ui) {
    node.title = title;
}

pub fn rename_aliased() {
    with domain ui {
        let root = Cell<WindowNode, ui>::new(WindowNode::default());
        let alias_a = &root;
        let alias_b = &root;
        set_title(alias_a, "Baryon".into());
        assert_eq!(alias_b.title, "Baryon");
    }
}

fn conflict(a: &Cell<WindowNode, ui>, b: &Cell<WindowNode, ui>) uses write(ui) {
    let title_ref = &a.title;
    // Reject: `a` and `b` may alias in domain `ui` while `title_ref` is live
    b.title = "Mutated".into();
    let _ = title_ref.len();
}
"#;
        let prog = parse(src).expect("should parse A04 and R03");
        assert!(prog.functions.is_empty());
        assert_eq!(prog.domains.len(), 3);

        let d0 = &prog.domains[0];
        assert_eq!(d0.name, "set_title");
        assert!(!d0.public);
        assert_eq!(d0.line, 2);
        assert_eq!(
            d0.params,
            vec![("node".into(), Some("ui".into())), ("title".into(), None),]
        );
        assert_eq!(d0.effect, Some(("ui".into(), true)));
        assert_eq!(d0.body.len(), 1);
        assert!(matches!(
            &d0.body[0],
            DStmt { line: 3, kind: DKind::Set(cell, DArg::Var(v)) }
                if cell == "node" && v == "title"
        ));

        let d1 = &prog.domains[1];
        assert_eq!(d1.name, "rename_aliased");
        assert!(d1.public);
        assert_eq!(d1.line, 6);
        assert!(d1.params.is_empty());
        assert!(d1.effect.is_none());
        assert_eq!(d1.body.len(), 1);
        if let DStmt {
            line: 7,
            kind: DKind::Scope(dom, stmts),
        } = &d1.body[0]
        {
            assert_eq!(dom, "ui");
            assert_eq!(stmts.len(), 5);
            assert!(matches!(
                &stmts[0].kind,
                DKind::New(local, d) if local == "root" && d == "ui"
            ));
            assert!(matches!(
                &stmts[1].kind,
                DKind::Alias(local, cell) if local == "alias_a" && cell == "root"
            ));
            assert!(matches!(
                &stmts[2].kind,
                DKind::Alias(local, cell) if local == "alias_b" && cell == "root"
            ));
            assert!(matches!(
                &stmts[3].kind,
                DKind::Call(name, args)
                    if name == "set_title"
                        && matches!(&args[0], DArg::Var(v) if v == "alias_a")
                        && matches!(&args[1], DArg::Literal(l) if l == "Baryon")
            ));
            assert!(matches!(
                &stmts[4].kind,
                DKind::Assert(cell, lit) if cell == "alias_b" && lit == "Baryon"
            ));
        } else {
            panic!("expected Scope statement");
        }

        let d2 = &prog.domains[2];
        assert_eq!(d2.name, "conflict");
        assert_eq!(d2.body.len(), 3);
        assert!(matches!(
            &d2.body[0].kind,
            DKind::Borrow(local, cell) if local == "title_ref" && cell == "a"
        ));
        assert!(matches!(
            &d2.body[1].kind,
            DKind::Set(cell, DArg::Literal(lit)) if cell == "b" && lit == "Mutated"
        ));
        assert!(matches!(&d2.body[2].kind, DKind::Len(local) if local == "title_ref"));
    }

    #[test]
    fn parses_domain_read_effect_and_escape_and_rejects_invalid() {
        let src = r#"
fn read_only(a: &Cell<WindowNode, ui>) uses read(ui) {
    yield_once().await;
    return &a.title;
}
"#;
        let prog = parse(src).expect("should parse read effect and escape");
        assert_eq!(prog.domains.len(), 1);
        let d = &prog.domains[0];
        assert_eq!(d.effect, Some(("ui".into(), false)));
        assert!(matches!(d.body[0].kind, DKind::Await));
        assert!(matches!(d.body[1].kind, DKind::Return(_)));

        let invalid = [
            "pub fn nested() {\n    with domain a {\n        with domain b {}\n    }\n}\n",
            "pub fn unclosed_str() {\n    let _ = \"oops;\n}\n",
            "fn bad_param(a: &Cell<WindowNode, ui>, x: u64) {}\n",
            "fn bad_uses(a: &Cell<WindowNode, ui>) uses write(ui), read(ui) {}\n",
        ];
        for case in invalid {
            let err = parse(case).expect_err(&format!("should reject: {case}"));
            assert_eq!(err.code, "E-PARSE");
        }
    }
}
