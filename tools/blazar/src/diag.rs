//! Diagnostics v2: multi-error collection, column spans, actionable help,
//! machine-applicable suggested fixes, additive JSON envelopes, and rich terminal rendering.

use crate::json::JsonValue;

/// Maximum diagnostics collected per compiler pass before stopping.
pub const MAX_ERRORS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Note,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }

    pub const fn lsp_code(self) -> u64 {
        match self {
            Severity::Error => 1,
            Severity::Warning => 2,
            Severity::Note => 3,
        }
    }
}

/// Machine-applicable source edit anchored by 1-based line and character columns.
/// `end_col` is exclusive (1-based), so an insertion has `line == end_line && col == end_col`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextEdit {
    pub line: usize,
    pub col: usize,
    pub end_line: usize,
    pub end_col: usize,
    pub replacement: String,
    pub description: String,
}

impl TextEdit {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::from_obj([
            ("line", JsonValue::from(self.line)),
            ("col", JsonValue::from(self.col)),
            ("end_line", JsonValue::from(self.end_line)),
            ("end_col", JsonValue::from(self.end_col)),
            ("replacement", JsonValue::from(self.replacement.as_str())),
            ("description", JsonValue::from(self.description.as_str())),
        ])
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub file: Option<String>,
    pub line: usize,
    pub col: Option<usize>,
    pub end_line: Option<usize>,
    pub end_col: Option<usize>,
    pub message: String,
    pub help: Option<String>,
    pub suggested_fix: Option<TextEdit>,
}

impl std::fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(col) = self.col {
            write!(
                f,
                "line {}:{}: {}: {}",
                self.line, col, self.code, self.message
            )
        } else {
            write!(f, "line {}: {}: {}", self.line, self.code, self.message)
        }
    }
}

impl Diagnostic {
    pub fn new(code: &'static str, line: usize, message: impl Into<String>) -> Self {
        Self {
            code,
            severity: Severity::Error,
            file: None,
            line,
            col: None,
            end_line: None,
            end_col: None,
            message: message.into(),
            help: None,
            suggested_fix: None,
        }
    }

    pub fn with_severity(mut self, severity: Severity) -> Self {
        self.severity = severity;
        self
    }

    pub fn with_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    pub fn with_span(mut self, col: usize, end_line: usize, end_col: usize) -> Self {
        if col > 0 {
            self.col = Some(col);
            self.end_line = Some(end_line.max(self.line));
            self.end_col = Some(end_col.max(col));
        }
        self
    }

    pub fn with_col_span(mut self, col: usize, end_col: usize) -> Self {
        if col > 0 {
            self.col = Some(col);
            self.end_line = Some(self.line);
            self.end_col = Some(end_col.max(col));
        }
        self
    }

    pub fn with_help(mut self, help: impl Into<String>) -> Self {
        self.help = Some(help.into());
        self
    }

    pub fn with_fix(mut self, fix: TextEdit) -> Self {
        self.suggested_fix = Some(fix);
        self
    }

    /// Additive Diagnostics v2 JSON envelope preserving `file`, `line`, `code`, `severity`, `message`.
    pub fn to_json(&self, fallback_file: Option<&str>) -> JsonValue {
        let mut fields: Vec<(&str, JsonValue)> = Vec::with_capacity(10);
        if let Some(file) = self.file.as_deref().or(fallback_file) {
            fields.push(("file", JsonValue::from(file)));
        }
        fields.push(("line", JsonValue::from(self.line)));
        if let Some(col) = self.col {
            fields.push(("col", JsonValue::from(col)));
        }
        if let Some(end_line) = self.end_line {
            fields.push(("end_line", JsonValue::from(end_line)));
        }
        if let Some(end_col) = self.end_col {
            fields.push(("end_col", JsonValue::from(end_col)));
        }
        fields.push(("code", JsonValue::from(self.code)));
        fields.push(("severity", JsonValue::from(self.severity.as_str())));
        fields.push(("message", JsonValue::from(self.message.as_str())));
        if let Some(help) = &self.help {
            fields.push(("help", JsonValue::from(help.as_str())));
        }
        if let Some(fix) = &self.suggested_fix {
            fields.push(("suggested_fix", fix.to_json()));
        }
        JsonValue::from_obj(fields)
    }

    /// Render a concise, editor-compatible diagnostic with optional source-line caret and help.
    pub fn format_rich(&self, file_display: Option<&str>, source: Option<&str>) -> String {
        let file = self.file.as_deref().or(file_display);
        let mut out = String::new();
        match (file, self.col) {
            (Some(f), Some(c)) => out.push_str(&format!(
                "{f}:{}:{}: {}: {}",
                self.line, c, self.code, self.message
            )),
            (Some(f), None) => out.push_str(&format!(
                "{f}:{}: {}: {}",
                self.line, self.code, self.message
            )),
            (None, Some(c)) => out.push_str(&format!(
                "line {}:{}: {}: {}",
                self.line, c, self.code, self.message
            )),
            (None, None) => out.push_str(&format!(
                "line {}: {}: {}",
                self.line, self.code, self.message
            )),
        }

        if let Some(src) = source
            && self.line > 0
            && let Some(src_line) = src.lines().nth(self.line - 1)
        {
            let line_num = self.line.to_string();
            let pad = " ".repeat(line_num.len());
            out.push_str(&format!("\n{pad} |\n{line_num} | {src_line}"));
            let line_chars = src_line.chars().count();
            let (caret_start, caret_len) = match (self.col, self.end_line, self.end_col) {
                (Some(c), Some(el), Some(ec)) if el == self.line && ec > c => {
                    let start = c.saturating_sub(1).min(line_chars);
                    let len = (ec - c).min(line_chars.saturating_sub(start).max(1)).max(1);
                    (start, len)
                }
                (Some(c), _, _) => (c.saturating_sub(1).min(line_chars), 1),
                (None, _, _) => {
                    let leading = src_line.chars().take_while(|ch| ch.is_whitespace()).count();
                    let trimmed = src_line.trim().chars().count().max(1);
                    (leading, trimmed)
                }
            };
            out.push_str(&format!(
                "\n{pad} | {}{}",
                " ".repeat(caret_start),
                "^".repeat(caret_len)
            ));
        }

        if let Some(help) = &self.help {
            out.push_str(&format!("\n  help: {help}"));
        }
        out
    }
}

/// Deduplicate identical diagnostics while preserving source order, capped at `MAX_ERRORS`.
pub(crate) fn dedup_and_cap(diags: Vec<Diagnostic>) -> Vec<Diagnostic> {
    let mut out: Vec<Diagnostic> = Vec::with_capacity(diags.len().min(MAX_ERRORS));
    for d in diags {
        if out.len() >= MAX_ERRORS {
            break;
        }
        let dup = out.iter().any(|existing| {
            existing.code == d.code
                && existing.line == d.line
                && existing.col == d.col
                && existing.message == d.message
                && existing.file == d.file
        });
        if !dup {
            out.push(d);
        }
    }
    out
}

/// Format a list of module diagnostics for terminal stderr output.
pub fn format_diagnostics_terminal(
    diags: &[crate::ModuleDiagnostic],
    source_lookup: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut blocks: Vec<String> = Vec::with_capacity(diags.len());
    let mut cache: std::collections::HashMap<&str, Option<String>> =
        std::collections::HashMap::new();
    for d in diags {
        let src = cache
            .entry(d.file.as_str())
            .or_insert_with(|| source_lookup(&d.file));
        let diag = d.to_diagnostic();
        blocks.push(diag.format_rich(Some(&d.file), src.as_deref()));
    }
    let mut rendered = blocks.join("\n\n");
    if diags.len() > 1 {
        rendered.push_str(&format!(
            "\n\naborting due to {} previous errors",
            diags.len()
        ));
        if diags.len() >= MAX_ERRORS {
            rendered.push_str(&format!(" (limit reached: showing first {MAX_ERRORS})"));
        }
    }
    rendered
}

/// Bounded Damerau-Levenshtein edit distance for typo suggestions.
fn edit_distance(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    let (m, n) = (av.len(), bv.len());
    if m == 0 {
        return n;
    }
    if n == 0 {
        return m;
    }
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for (i, row) in dp.iter_mut().enumerate().take(m + 1) {
        row[0] = i;
    }
    for j in 0..=n {
        dp[0][j] = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = usize::from(av[i - 1] != bv[j - 1]);
            let mut val = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && av[i - 1] == bv[j - 2] && av[i - 2] == bv[j - 1] {
                val = val.min(dp[i - 2][j - 2] + 1);
            }
            dp[i][j] = val;
        }
    }
    dp[m][n]
}

/// Return a single unambiguous closest candidate within edit distance <= 2.
pub(crate) fn suggest_similar_name<'a>(
    target: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    if target.len() > 128
        || target.len() < 2
        || target.starts_with("__blz_")
        || target.starts_with("blzm")
    {
        return None;
    }
    let max_dist = if target.len() <= 3 { 1 } else { 2 };
    let mut best_dist = usize::MAX;
    let mut best_name: Option<&str> = None;
    let mut tied = false;

    for cand in candidates {
        if cand == target || cand.starts_with("__blz_") || cand.starts_with("blzm") {
            continue;
        }
        if cand.len().abs_diff(target.len()) > max_dist {
            continue;
        }
        let d = edit_distance(target, cand);
        if d <= max_dist {
            if d < best_dist {
                best_dist = d;
                best_name = Some(cand);
                tied = false;
            } else if d == best_dist && best_name != Some(cand) {
                tied = true;
            }
        }
    }
    if tied {
        None
    } else {
        best_name.map(str::to_string)
    }
}

fn line_tokens(source: &str, line: usize) -> Vec<(usize, usize, String)> {
    let Some(raw) = line.checked_sub(1).and_then(|n| source.lines().nth(n)) else {
        return vec![];
    };
    let chars: Vec<_> = raw.chars().collect();
    crate::parser::diagnostic_tokens(source, line)
        .into_iter()
        .filter_map(|(a, b)| {
            Some((
                a,
                b,
                chars
                    .get(a.checked_sub(1)?..b.checked_sub(1)?)?
                    .iter()
                    .collect(),
            ))
        })
        .collect()
}

pub(crate) fn find_ident_on_line(
    source: &str,
    line: usize,
    ident: &str,
) -> Option<((usize, usize), bool)> {
    let mut matches = line_tokens(source, line)
        .into_iter()
        .filter(|(_, _, name)| name == ident);
    let (a, b, _) = matches.next()?;
    Some(((a, b), matches.next().is_none()))
}

pub(crate) fn find_token_on_line(
    source: &str,
    line: usize,
    needle: &str,
) -> Option<(usize, usize)> {
    let tokens = line_tokens(source, line);
    let last = needle.rsplit("::").next()?;
    let i = tokens.iter().position(|(_, _, t)| t == last)?;
    let mut start = i;
    for prefix in needle.rsplit("::").skip(1) {
        if start < 2 || tokens[start - 1].2 != "::" || tokens[start - 2].2 != prefix {
            break;
        }
        start -= 2;
    }
    Some((tokens[start].0, tokens[i].1))
}

pub(crate) fn find_let_decl_fix(
    source: &str,
    decl_line: usize,
    var_name: &str,
) -> Option<TextEdit> {
    let tokens = line_tokens(source, decl_line);
    let mut matches = tokens
        .windows(2)
        .filter(|w| w[0].2 == "let" && w[1].2 == var_name);
    let col = matches.next()?[1].0;
    if matches.next().is_some() {
        return None;
    }
    Some(TextEdit {
        line: decl_line,
        col,
        end_line: decl_line,
        end_col: col,
        replacement: "mut ".into(),
        description: format!("make `{var_name}` mutable (`let mut {var_name}`)"),
    })
}
