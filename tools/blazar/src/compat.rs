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
];

pub fn check_core_profile_source(
    source: &str,
    enabled_features: &BTreeSet<String>,
) -> Result<(), (usize, String)> {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    let mut line = 1usize;
    let mut in_block_comment = 0usize;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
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
            let rest = source[i..].trim_start_matches([' ', '\t']);
            let is_decl_pos = match word {
                "SoA" => rest.starts_with('<'),
                "lines" | "snapshot" | "region" | "domain" | "arena" | "comptime" | "tether" => {
                    rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '{')
                }
                _ => false,
            };
            if is_decl_pos {
                for &(marker, feature) in LEGACY_DIALECT_MARKERS {
                    if word == marker && !enabled_features.contains(feature) {
                        return Err((
                            line,
                            format!(
                                "legacy/experimental construct `{marker}` is disabled under `profile = \"core\"`; enable `{feature} = true` under `[features]` or use `profile = \"full\"`"
                            ),
                        ));
                    }
                }
            }
            continue;
        }
        i += 1;
    }
    Ok(())
}
