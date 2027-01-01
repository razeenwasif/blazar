//! Canonical, comment-preserving Blazar source formatter.
//! Zero external dependencies, `#![forbid(unsafe_code)]`.

/// Maximum indentation nesting level to prevent quadratic memory amplification
/// on pathological inputs with thousands of unmatched `{`.
const MAX_INDENT_LEVEL: usize = 64;

/// Format a Blazar source file canonically while preserving `//` line comments,
/// nested `/* ... */` block comments, and string/char literals verbatim.
///
/// Invariants:
/// - Idempotent: `format_source(&format_source(s)) == format_source(s)`
/// - Never alters tokens inside string/char literals or comments (`//`, `/* */`)
/// - Safe on arbitrary valid UTF-8 (never panics on multibyte Unicode chars)
/// - Bounded indentation depth (`MAX_INDENT_LEVEL = 64`)
pub fn format_source(source: &str) -> String {
    let normalized = source.replace("\r\n", "\n").replace('\r', "\n");
    let mut out_lines: Vec<String> = Vec::new();
    let mut indent: usize = 0;
    let mut block_comment_depth: usize = 0;
    let mut pending_blank = false;

    for raw_line in normalized.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !out_lines.is_empty() {
                pending_blank = true;
            }
            continue;
        }

        if pending_blank {
            out_lines.push(String::new());
            pending_blank = false;
        }

        // If we enter this line already inside a multi-line `/* ... */` block comment,
        // preserve the line's text verbatim with bounded indentation and only update
        // `block_comment_depth` (never counting braces inside block comments).
        if block_comment_depth > 0 {
            let line_indent = indent.min(MAX_INDENT_LEVEL);
            let mut formatted = String::with_capacity(line_indent * 4 + trimmed.len());
            for _ in 0..line_indent {
                formatted.push_str("    ");
            }
            formatted.push_str(trimmed);
            out_lines.push(formatted);
            block_comment_depth = advance_block_comment_depth(trimmed, block_comment_depth);
            continue;
        }

        let (code_part, line_comment, opens_unclosed_block) = split_code_and_comments(trimmed);
        let code_trimmed = code_part.trim();

        // If the line opens a multi-line block comment that doesn't close on this line,
        // preserve the raw trimmed line with current indentation and advance depth.
        if opens_unclosed_block > 0 {
            let line_indent = indent.min(MAX_INDENT_LEVEL);
            let mut formatted = String::with_capacity(line_indent * 4 + trimmed.len());
            for _ in 0..line_indent {
                formatted.push_str("    ");
            }
            formatted.push_str(trimmed);
            out_lines.push(formatted);
            // Only count braces before the unclosed `/*`
            let (opens, closes) = count_braces_outside_comments(code_trimmed);
            let leading_closes = count_leading_closes(code_trimmed);
            indent = indent.saturating_sub(leading_closes);
            let rem_closes = closes.saturating_sub(leading_closes);
            indent = indent.saturating_add(opens).saturating_sub(rem_closes);
            block_comment_depth = opens_unclosed_block;
            continue;
        }

        // Dedent before emitting if the line starts with one or more closing braces.
        let leading_closes = count_leading_closes(code_trimmed);
        let line_indent = indent.saturating_sub(leading_closes).min(MAX_INDENT_LEVEL);

        let mut formatted = String::new();
        for _ in 0..line_indent {
            formatted.push_str("    ");
        }

        if !code_trimmed.is_empty() {
            formatted.push_str(&format_code_line(code_trimmed));
            if let Some(comment) = line_comment {
                formatted.push(' ');
                formatted.push_str(comment.trim_end());
            }
        } else if let Some(comment) = line_comment {
            formatted.push_str(comment.trim_end());
        }

        out_lines.push(formatted);

        // Update brace depth for subsequent lines using net brace delta outside comments/strings.
        let (opens, closes) = count_braces_outside_comments(code_trimmed);
        indent = indent.saturating_sub(leading_closes);
        let remaining_closes = closes.saturating_sub(leading_closes);
        indent = indent
            .saturating_add(opens)
            .saturating_sub(remaining_closes);
    }

    if out_lines.is_empty() {
        return String::new();
    }

    let mut result = out_lines.join("\n");
    result.push('\n');
    result
}

/// Update nested `/* ... */` depth across a line starting with `depth > 0`.
fn advance_block_comment_depth(line: &str, mut depth: usize) -> usize {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'/' && bytes[i + 1] == b'*' {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes[i + 1] == b'/' {
            depth = depth.saturating_sub(1);
            i += 2;
            if depth == 0 {
                // Rest of line after closing `*/` could open another block comment
                let (_, _, extra) = split_code_and_comments(&line[i..]);
                return extra;
            }
        } else {
            i += 1;
        }
    }
    depth
}

/// Split a trimmed line into `(code_before_trailing_line_comment, Option<line_comment>, unclosed_block_depth)`.
/// Respects string/char literals and nested `/* ... */` block comments.
fn split_code_and_comments(line: &str) -> (&str, Option<&str>, usize) {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_str = false;
    let mut in_char = false;
    let mut escaped = false;
    let mut block_depth = 0usize;
    let mut first_unclosed_start = None;

    while i < bytes.len() {
        let b = bytes[i];
        if block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                if block_depth == 0 {
                    first_unclosed_start = None;
                }
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                escaped = true;
            } else if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if b == b'\'' && is_char_literal_start(bytes, i) {
            in_char = true;
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            first_unclosed_start = Some(i);
            block_depth = 1;
            i += 2;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return (&line[..i], Some(&line[i..]), 0);
        }
        i += 1;
    }

    if block_depth > 0 {
        let cut = first_unclosed_start.unwrap_or(0);
        return (&line[..cut], None, block_depth);
    }
    (line, None, 0)
}

/// Distinguish char literals `'a'` / `'\n'` from lifetimes `'a`.
fn is_char_literal_start(bytes: &[u8], idx: usize) -> bool {
    if idx + 2 >= bytes.len() {
        return false;
    }
    if bytes[idx + 1] == b'\\' {
        return bytes[idx + 2..].contains(&b'\'');
    }
    bytes[idx + 2] == b'\''
}

fn count_leading_closes(code: &str) -> usize {
    let mut count = 0;
    for ch in code.chars() {
        if ch == '}' {
            count += 1;
        } else if ch.is_whitespace() {
            continue;
        } else {
            break;
        }
    }
    count
}

fn count_braces_outside_comments(code: &str) -> (usize, usize) {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut opens = 0usize;
    let mut closes = 0usize;
    let mut in_str = false;
    let mut in_char = false;
    let mut escaped = false;
    let mut block_depth = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if block_depth > 0 {
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if b == b'*' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if in_str {
            if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if in_char {
            if b == b'\\' {
                escaped = true;
            } else if b == b'\'' {
                in_char = false;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'\'' if is_char_literal_start(bytes, i) => in_char = true,
            b'{' => opens += 1,
            b'}' => closes += 1,
            _ => {}
        }
        i += 1;
    }
    (opens, closes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TokKind {
    Word,
    Literal,
    BlockComment,
    Punct,
    GenericOpen,
    GenericClose,
}

#[derive(Debug, Clone)]
struct Tok {
    kind: TokKind,
    text: String,
}

fn format_code_line(code: &str) -> String {
    let mut toks = tokenize_line(code);
    if toks.is_empty() {
        return String::new();
    }
    classify_generics(&mut toks);

    let mut out = String::new();
    for i in 0..toks.len() {
        if i > 0 && needs_space(&toks, i - 1, i) {
            out.push(' ');
        }
        out.push_str(&toks[i].text);
    }
    out
}

fn tokenize_line(code: &str) -> Vec<Tok> {
    let bytes = code.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        // Inline nested block comment `/* ... */`
        if bytes[i..].starts_with(b"/*") {
            let start = i;
            i += 2;
            let mut depth = 1usize;
            while i < bytes.len() && depth > 0 {
                if bytes[i..].starts_with(b"/*") {
                    depth += 1;
                    i += 2;
                } else if bytes[i..].starts_with(b"*/") {
                    depth -= 1;
                    i += 2;
                } else {
                    let ch = code[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            out.push(Tok {
                kind: TokKind::BlockComment,
                text: code[start..i].to_string(),
            });
            continue;
        }
        // String literal
        if b == b'"' {
            let start = i;
            i += 1;
            let mut esc = false;
            while i < bytes.len() {
                if esc {
                    esc = false;
                    let ch = code[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                } else if bytes[i] == b'\\' {
                    esc = true;
                    i += 1;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = code[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            out.push(Tok {
                kind: TokKind::Literal,
                text: code[start..i].to_string(),
            });
            continue;
        }
        // Char literal
        if b == b'\'' && is_char_literal_start(bytes, i) {
            let start = i;
            i += 1;
            let mut esc = false;
            while i < bytes.len() {
                if esc {
                    esc = false;
                    let ch = code[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                } else if bytes[i] == b'\\' {
                    esc = true;
                    i += 1;
                } else if bytes[i] == b'\'' {
                    i += 1;
                    break;
                } else {
                    let ch = code[i..].chars().next().unwrap();
                    i += ch.len_utf8();
                }
            }
            out.push(Tok {
                kind: TokKind::Literal,
                text: code[start..i].to_string(),
            });
            continue;
        }
        // Lifetime `'a`
        if b == b'\''
            && i + 1 < bytes.len()
            && (bytes[i + 1].is_ascii_alphabetic() || bytes[i + 1] == b'_')
        {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok {
                kind: TokKind::Word,
                text: code[start..i].to_string(),
            });
            continue;
        }
        // Identifier / keyword / number
        if b.is_ascii_alphanumeric() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            out.push(Tok {
                kind: TokKind::Word,
                text: code[start..i].to_string(),
            });
            continue;
        }
        // Multi-char ASCII operators matched safely on byte slices (never panics on UTF-8)
        let rest_bytes = &bytes[i..];
        if let Some(op3) = [b"..=", b"+%=", b"-%=", b"*%="]
            .iter()
            .find(|op| rest_bytes.starts_with(op.as_slice()))
        {
            out.push(Tok {
                kind: TokKind::Punct,
                text: std::str::from_utf8(op3.as_slice()).unwrap().to_string(),
            });
            i += 3;
            continue;
        }
        if let Some(op2) = [
            b"::", b"->", b"=>", b"..", b"==", b"!=", b"<=", b">=", b"&&", b"||", b"+=", b"-=",
            b"<<", b">>", b"*=", b"/=", b"+%", b"-%", b"*%",
        ]
        .iter()
        .find(|op| rest_bytes.starts_with(op.as_slice()))
        {
            out.push(Tok {
                kind: TokKind::Punct,
                text: std::str::from_utf8(op2.as_slice()).unwrap().to_string(),
            });
            i += 2;
            continue;
        }
        // Single-char punct or non-ASCII char (UTF-8 safe)
        let ch = code[i..].chars().next().unwrap();
        out.push(Tok {
            kind: TokKind::Punct,
            text: ch.to_string(),
        });
        i += ch.len_utf8();
    }
    out
}

/// Identify `<` and `>` that form generic type parameter/argument lists on a line.
fn classify_generics(toks: &mut [Tok]) {
    let mut stack: Vec<usize> = Vec::new();
    for i in 0..toks.len() {
        if toks[i].text == "<" {
            let prev_allows =
                i > 0 && (toks[i - 1].kind == TokKind::Word || toks[i - 1].text == "::");
            let prev_is_kw = i > 0
                && matches!(
                    toks[i - 1].text.as_str(),
                    "if" | "while" | "return" | "let" | "in" | "else" | "match"
                );
            if prev_allows && !prev_is_kw && find_matching_angle(toks, i, stack.len()).is_some() {
                stack.push(i);
            }
        } else if toks[i].text == ">" {
            if let Some(open_idx) = stack.pop() {
                toks[open_idx].kind = TokKind::GenericOpen;
                toks[i].kind = TokKind::GenericClose;
            }
        } else if toks[i].text == ">>" && stack.len() >= 2 {
            // Closes two nested lists, as in `Vec<Vec<u64>>`; otherwise it is a shift.
            for open_idx in stack.split_off(stack.len() - 2) {
                toks[open_idx].kind = TokKind::GenericOpen;
            }
            toks[i].kind = TokKind::GenericClose;
        } else if matches!(toks[i].text.as_str(), ";" | "{" | "}") {
            stack.clear();
        }
    }
}

/// `enclosing` counts the generic lists already open around `open_idx`, which tells the `>>` in
/// `Vec<Vec<u64>>` from the shift in `a < b >> 1`.
fn find_matching_angle(toks: &[Tok], open_idx: usize, enclosing: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (j, tok) in toks.iter().enumerate().skip(open_idx) {
        match tok.text.as_str() {
            "<" => depth += 1,
            ">" => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(j);
                }
            }
            ">>" if enclosing + depth >= 2 => {
                depth = depth.saturating_sub(2);
                if depth == 0 {
                    return Some(j);
                }
            }
            ";" | "{" | "}" | "==" | "!=" | "&&" | "||" | "<<" | ">>" | "^" => return None,
            _ => {}
        }
    }
    None
}

fn is_binary_op(s: &str) -> bool {
    matches!(
        s,
        "=" | "=="
            | "!="
            | "<="
            | ">="
            | "<"
            | ">"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "^"
            | "<<"
            | ">>"
            | "&&"
            | "||"
            | "+="
            | "-="
            | "*="
            | "/="
            | "+%="
            | "-%="
            | "*%="
            | "+%"
            | "-%"
            | "*%"
            | "->"
            | "=>"
    )
}

fn is_unary_context(toks: &[Tok], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = &toks[idx - 1];
    matches!(
        prev.text.as_str(),
        "(" | "["
            | "{"
            | ","
            | ";"
            | ":"
            | "="
            | "=="
            | "!="
            | "<="
            | ">="
            | "<"
            | ">"
            | "+"
            | "-"
            | "*"
            | "/"
            | "%"
            | "^"
            | "<<"
            | ">>"
            | "&&"
            | "||"
            | "->"
            | "=>"
            | ".."
            | "..="
            | "return"
            | "if"
            | "while"
            | "in"
            | "mut"
            | "match"
    ) || prev.kind == TokKind::GenericOpen
}

fn needs_space(toks: &[Tok], prev_idx: usize, curr_idx: usize) -> bool {
    let prev = &toks[prev_idx];
    let curr = &toks[curr_idx];
    let p = prev.text.as_str();
    let c = curr.text.as_str();

    // Always separate inline block comments from adjacent tokens
    if prev.kind == TokKind::BlockComment || curr.kind == TokKind::BlockComment {
        return true;
    }

    // Never spaces around `::`, `.`, `..`, `..=`
    if matches!(p, "::" | "." | ".." | "..=") || matches!(c, "::" | "." | ".." | "..=") {
        return false;
    }

    // Never spaces before `,`, `;`, `)`, `]`, `?`, `:`
    if matches!(c, "," | ";" | ")" | "]" | "?" | ":") {
        return false;
    }

    // Never spaces right after `(`, `[`, `!`, `@`
    if matches!(p, "(" | "[" | "!" | "@") {
        return false;
    }

    // Never spaces inside generic `<...>` immediately after `<` or before `>`
    if prev.kind == TokKind::GenericOpen || curr.kind == TokKind::GenericClose {
        return false;
    }

    // No space before `<` when it starts a generic list (`Vec<T>`, `fn foo<T>`)
    if curr.kind == TokKind::GenericOpen {
        return false;
    }

    // No space before `(` for function calls/definitions unless preceded by keyword or binary operator
    if c == "(" {
        return matches!(
            p,
            "if" | "while" | "for" | "return" | "in" | "match" | "where" | "," | ":"
        ) || (is_binary_op(p) && prev.kind == TokKind::Punct)
            || p == "{";
    }

    // No space before `[` for indexing unless preceded by keyword/operator/comma
    if c == "[" {
        return matches!(p, "if" | "while" | "for" | "return" | "in" | "," | ":")
            || (is_binary_op(p) && prev.kind == TokKind::Punct)
            || p == "{";
    }

    // Space before `{` unless preceded by `(`, `[`, `{`
    if c == "{" {
        return !matches!(p, "(" | "[" | "{");
    }

    // Space after `{` unless followed by `}`
    if p == "{" {
        return c != "}";
    }

    // Space before `}` unless preceded by `{`
    if c == "}" {
        return p != "{";
    }

    // Prevent gluing `&` + `&` into `&&`
    if p == "&" && c == "&" {
        return true;
    }

    // Unary `&`, `*`, `-` attach tightly to their operand (e.g., `&str`, `&mut x`, `-1`, `*p`)
    if matches!(p, "&" | "*" | "-") && is_unary_context(toks, prev_idx) {
        return false;
    }

    // Always space after `,`, `:`, `;`
    if matches!(p, "," | ":" | ";") {
        return true;
    }

    // Space around binary operators (when not generic `<`/`>`)
    if (is_binary_op(p) && prev.kind == TokKind::Punct)
        || (is_binary_op(c) && curr.kind == TokKind::Punct)
    {
        return true;
    }

    // Space after `)` or `]` or `>` (GenericClose)
    if matches!(p, ")" | "]") || prev.kind == TokKind::GenericClose {
        return true;
    }

    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_indentation_comments_and_generics() {
        let messy = "pub fn   sum<T:Clone>(xs:Vec<u64>,n:u64)->u64{  // header\n\n\nlet mut acc=0;\nfor i in 0..n{\nacc=acc+i;// add\n}\nreturn acc;\n}\n";
        let expected = "\
pub fn sum<T: Clone>(xs: Vec<u64>, n: u64) -> u64 { // header

    let mut acc = 0;
    for i in 0..n {
        acc = acc + i; // add
    }
    return acc;
}
";
        let once = format_source(messy);
        assert_eq!(once, expected);
        assert_eq!(format_source(&once), once, "formatter must be idempotent");
    }

    #[test]
    fn spaces_shifts_without_breaking_nested_generics() {
        for (code, want) in [
            ("a>>3^a<<2", "a >> 3 ^ a << 2"),
            ("a<<2>>1", "a << 2 >> 1"),
            (
                "if a<b>>1 { c } else { d }",
                "if a < b >> 1 { c } else { d }",
            ),
            ("let x: u64 = a>>1<b;", "let x: u64 = a >> 1 < b;"),
            ("a>> -b", "a >> -b"),
            (
                "let v:Vec<Vec<u64>>=x>>1;",
                "let v: Vec<Vec<u64>> = x >> 1;",
            ),
            (
                "fn f(m:Map<u64,Vec<Vec<u64>>>)->Option<Vec<u64>> {",
                "fn f(m: Map<u64, Vec<Vec<u64>>>) -> Option<Vec<u64>> {",
            ),
        ] {
            assert_eq!(format_code_line(code), want);
            assert_eq!(format_code_line(want), want, "not stable");
        }
    }

    #[test]
    fn preserves_nested_block_comments_and_unicode() {
        let src = "\
/* outer /* inner { } */ still comment — € */
pub fn answer() -> u64 {
    /* inline note */ return 42;
}
";
        let formatted = format_source(src);
        assert_eq!(formatted, src);
        // Must not panic on multibyte UTF-8 characters anywhere in code
        let _ = format_source("=😀\n/* — fix */\n");
    }

    #[test]
    fn bounds_indentation_amplification() {
        let pathological = "{\n".repeat(1000);
        let formatted = format_source(&pathological);
        // Every line has at most MAX_INDENT_LEVEL * 4 spaces + "{"
        assert!(
            formatted
                .lines()
                .all(|l| l.len() <= MAX_INDENT_LEVEL * 4 + 1)
        );
    }
}
