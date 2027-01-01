//! Phase 3: Blazar Compatibility Promise, toolchain version/edition checking,
//! and opt-in minimalist `profile = "core"` enforcement.
//!
//! Diagnostics:
//! - `E-COMPAT-001`: manifest requires a newer Blazar toolchain version
//! - `E-COMPAT-002`: unsupported language `edition` or `profile`
//! - `E-COMPAT-003`: legacy/experimental dialect marker used under `profile = "core"`

use std::collections::BTreeSet;

pub const BLAZAR_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const BLAZAR_MAJOR: u64 = 0;
pub const BLAZAR_MINOR: u64 = 1;
pub const BLAZAR_PATCH: u64 = 0;
pub const SUPPORTED_EDITION: &str = "2026";
pub const COMPAT_MIN: &str = "0.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Full,
    Core,
}

impl Profile {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw {
            "full" => Ok(Profile::Full),
            "core" => Ok(Profile::Core),
            other => Err(format!(
                "unknown profile `{other}`; expected `core` or `full`"
            )),
        }
    }
}

pub fn check_blazar_version(required: &str) -> Result<(), String> {
    let parts: Vec<&str> = required.trim().split('.').collect();
    if !(2..=3).contains(&parts.len()) {
        return Err(format!(
            "invalid `blazar` version `{required}`; expected `MAJOR.MINOR[.PATCH]`"
        ));
    }
    let maj: u64 = parts[0]
        .parse()
        .map_err(|_| format!("invalid major version in `blazar = \"{required}\"`"))?;
    let min: u64 = parts[1]
        .parse()
        .map_err(|_| format!("invalid minor version in `blazar = \"{required}\"`"))?;
    let pat: u64 = if parts.len() == 3 {
        parts[2]
            .parse()
            .map_err(|_| format!("invalid patch version in `blazar = \"{required}\"`"))?
    } else {
        0
    };
    if (maj, min, pat) > (BLAZAR_MAJOR, BLAZAR_MINOR, BLAZAR_PATCH) {
        return Err(format!(
            "project requires Blazar >= {required}, but this toolchain is {BLAZAR_VERSION}"
        ));
    }
    Ok(())
}

pub fn check_edition(edition: &str) -> Result<(), String> {
    if edition == SUPPORTED_EDITION {
        Ok(())
    } else {
        Err(format!(
            "unsupported Blazar edition `{edition}`; supported editions: `{SUPPORTED_EDITION}`"
        ))
    }
}

const LEGACY_DIALECT_MARKERS: &[(&str, &str)] = &[
    ("region", "regions"),
    ("domain", "domains"),
    ("arena", "arenas"),
    ("SoA", "soa"),
    ("comptime", "comptime"),
    ("snapshot", "snapshots"),
    ("lines", "lines"),
    ("tether", "arenas"),
    ("linear", "linear"),
];

pub fn check_core_profile_source(
    source: &str,
    enabled_features: &BTreeSet<String>,
) -> Result<(), (usize, String)> {
    let diags = check_core_profile_diagnostics(source, enabled_features);
    if let Some(d) = diags.into_iter().next() {
        Err((d.line, d.message))
    } else {
        Ok(())
    }
}

/// Collect up to `MAX_ERRORS` `E-COMPAT-003` diagnostics with exact column spans and help.
pub fn check_core_profile_diagnostics(
    source: &str,
    enabled_features: &BTreeSet<String>,
) -> Vec<crate::Diagnostic> {
    let mut out = Vec::new();
    let bytes = source.as_bytes();
    let mut line: usize = 1;
    let mut line_start: usize = 0;
    let mut i: usize = 0;
    let mut in_block_comment = 0usize;

    while i < bytes.len() && out.len() < crate::MAX_ERRORS {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            line_start = i;
            continue;
        }
        if in_block_comment > 0 {
            if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
                in_block_comment += 1;
                i += 2;
            } else if b == b'*' && bytes.get(i + 1) == Some(&b'/') {
                in_block_comment -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            in_block_comment += 1;
            i += 2;
            continue;
        }
        if b == b'"' {
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    if bytes[i] == b'\n' {
                        line += 1;
                        line_start = i + 1;
                    }
                    i += 1;
                }
            }
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let word = &source[start..i];
            let rest = skip_ws_and_comments(&source[i..]);
            let is_decl_pos = match word {
                "SoA" => rest.starts_with('<'),
                "lines" | "snapshot" | "region" | "domain" | "arena" | "comptime" | "tether"
                | "linear" => rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '{'),
                _ => false,
            };
            if is_decl_pos {
                for &(marker, feature) in LEGACY_DIALECT_MARKERS {
                    if word == marker && !enabled_features.contains(feature) {
                        let col = source[line_start..start].chars().count() + 1;
                        let end_col = col + word.chars().count();
                        out.push(
                            crate::Diagnostic::new(
                                "E-COMPAT-003",
                                line,
                                format!(
                                    "legacy/experimental construct `{marker}` is disabled under `profile = \"core\"`; enable `{feature} = true` under `[features]` or use `profile = \"full\"`"
                                ),
                            )
                            .with_col_span(col, end_col)
                            .with_help(format!(
                                "add `{feature} = true` under `[features]` in blazar.toml, switch to `profile = \"full\"`, or rewrite using Blazar Core"
                            )),
                        );
                        break;
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    out
}

fn skip_ws_and_comments(mut s: &str) -> &str {
    loop {
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        s = &s[i..];
        if let Some(after_line) = s.strip_prefix("//") {
            match after_line.find('\n') {
                Some(nl) => s = &after_line[nl + 1..],
                None => return "",
            }
            continue;
        }
        if s.starts_with("/*") {
            let b = s.as_bytes();
            let mut depth = 1usize;
            let mut j = 2usize;
            while j < b.len() && depth > 0 {
                if b[j] == b'/' && b.get(j + 1) == Some(&b'*') {
                    depth += 1;
                    j += 2;
                } else if b[j] == b'*' && b.get(j + 1) == Some(&b'/') {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            s = &s[j..];
            continue;
        }
        return s;
    }
}
