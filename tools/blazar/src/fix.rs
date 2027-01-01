//! Phase 3: Automated, compile-verified migrator (`blazar fix`, modeled on `go fix`).
//!
//! Rules:
//! - `FIX-001`: Replace `String::from("")` with `String::new()`
//! - `FIX-002`: Replace `Vec::with_capacity(0)` / `Bytes::with_capacity(0)` with `::new()`
//! - `FIX-003`: Simplify redundant `if <ident> == true` / `if <ident> == false`
//! - `FIX-004`: Add missing `blazar = "0.1"` and `edition = "2026"` pins to `blazar.toml`

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixAction {
    pub file: String,
    pub line: usize,
    pub code: &'static str,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct FixReport {
    pub actions: Vec<FixAction>,
    pub files_modified: Vec<PathBuf>,
}

pub fn fix_blz_source(file: &str, source: &str) -> (String, Vec<FixAction>) {
    let mut actions = Vec::new();
    let mut out = String::with_capacity(source.len());

    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let (code_part, comment_part) = split_line_comment(raw_line);
        let mut line = code_part.to_string();

        if line.contains("String::from(\"\")") {
            line = line.replace("String::from(\"\")", "String::new()");
            actions.push(FixAction {
                file: file.to_string(),
                line: line_no,
                code: "FIX-001",
                message: "modernized `String::from(\"\")` to `String::new()`".into(),
            });
        }
        if line.contains("Vec::with_capacity(0)") {
            line = line.replace("Vec::with_capacity(0)", "Vec::new()");
            actions.push(FixAction {
                file: file.to_string(),
                line: line_no,
                code: "FIX-002",
                message: "modernized `Vec::with_capacity(0)` to `Vec::new()`".into(),
            });
        }
        if line.contains("Bytes::with_capacity(0)") {
            line = line.replace("Bytes::with_capacity(0)", "Bytes::new()");
            actions.push(FixAction {
                file: file.to_string(),
                line: line_no,
                code: "FIX-002",
                message: "modernized `Bytes::with_capacity(0)` to `Bytes::new()`".into(),
            });
        }
        if let Some(rewritten) = simplify_bool_if(&line) {
            line = rewritten;
            actions.push(FixAction {
                file: file.to_string(),
                line: line_no,
                code: "FIX-003",
                message: "simplified redundant boolean comparison in `if` condition".into(),
            });
        }

        out.push_str(&line);
        out.push_str(comment_part);
        out.push('\n');
    }
    if !source.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    (out, actions)
}

pub fn fix_manifest_source(file: &str, source: &str) -> (String, Vec<FixAction>) {
    let mut has_blazar = false;
    let mut has_edition = false;
    let mut in_pkg = false;
    let mut in_multiline_array = false;
    let mut insert_after: Option<usize> = None;
    let lines: Vec<&str> = source.lines().collect();

    for (idx, raw) in lines.iter().enumerate() {
        let trimmed = raw.split('#').next().unwrap_or("").trim();
        if in_multiline_array {
            insert_after = Some(idx);
            if trimmed.contains(']') {
                in_multiline_array = false;
            }
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_pkg = trimmed == "[package]";
            if in_pkg {
                insert_after = Some(idx);
            }
            continue;
        }
        if in_pkg && let Some((k, v)) = trimmed.split_once('=') {
            match k.trim() {
                "blazar" => has_blazar = true,
                "edition" => has_edition = true,
                _ => {}
            }
            insert_after = Some(idx);
            let vt = v.trim();
            if vt.starts_with('[') && !vt.contains(']') {
                in_multiline_array = true;
            }
        }
    }

    let mut actions = Vec::new();
    if (has_blazar && has_edition) || insert_after.is_none() {
        return (source.to_string(), actions);
    }

    let target_idx = insert_after.unwrap();
    let mut out_lines: Vec<String> = Vec::with_capacity(lines.len() + 2);
    for (idx, raw) in lines.iter().enumerate() {
        out_lines.push((*raw).to_string());
        if idx == target_idx {
            if !has_blazar {
                out_lines.push(format!("blazar = \"{}\"", crate::compat::COMPAT_MIN));
                actions.push(FixAction {
                    file: file.to_string(),
                    line: idx + 2,
                    code: "FIX-004",
                    message: format!(
                        "added `blazar = \"{}\"` compatibility pin",
                        crate::compat::COMPAT_MIN
                    ),
                });
            }
            if !has_edition {
                out_lines.push(format!(
                    "edition = \"{}\"",
                    crate::compat::SUPPORTED_EDITION
                ));
                actions.push(FixAction {
                    file: file.to_string(),
                    line: idx + 2,
                    code: "FIX-004",
                    message: format!(
                        "added `edition = \"{}\"` pin",
                        crate::compat::SUPPORTED_EDITION
                    ),
                });
            }
        }
    }
    let mut out = out_lines.join("\n");
    if source.ends_with('\n') {
        out.push('\n');
    }
    (out, actions)
}

pub fn fix_path(path: &Path, check_only: bool) -> Result<FixReport, String> {
    let mut targets = Vec::new();
    collect_fix_targets(path, &mut targets)?;
    targets.sort();

    let mut all_actions = Vec::new();
    let mut files_modified = Vec::new();

    for file in targets {
        let meta = fs::symlink_metadata(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        if meta.file_type().is_symlink() {
            continue;
        }
        let src = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let display = file.display().to_string();
        let is_manifest = file.file_name().and_then(|s| s.to_str()) == Some("blazar.toml");
        let (rewritten, actions) = if is_manifest {
            fix_manifest_source(&display, &src)
        } else {
            fix_blz_source(&display, &src)
        };
        if actions.is_empty() || rewritten == src {
            continue;
        }
        if !check_only {
            if !is_manifest && crate::compile(&src).is_ok() && crate::compile(&rewritten).is_err() {
                return Err(format!(
                    "{display}: internal fix safety check failed (rewritten output did not compile)"
                ));
            }
            fs::write(&file, rewritten).map_err(|e| format!("{display}: {e}"))?;
            files_modified.push(file);
        }
        all_actions.extend(actions);
    }

    Ok(FixReport {
        actions: all_actions,
        files_modified,
    })
}

fn collect_fix_targets(path: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    if path.is_file() {
        out.push(path.to_path_buf());
        return Ok(());
    }
    if !path.is_dir() {
        return Err(format!("path `{}` does not exist", path.display()));
    }
    for entry in fs::read_dir(path).map_err(|e| format!("{}: {e}", path.display()))? {
        let p = entry.map_err(|e| e.to_string())?.path();
        if p.is_dir() {
            if let Some(name) = p.file_name().and_then(|s| s.to_str())
                && (name.starts_with('.') || name == "target" || name == "node_modules")
            {
                continue;
            }
            collect_fix_targets(&p, out)?;
        } else if p.extension().and_then(|s| s.to_str()) == Some("blz")
            || p.file_name().and_then(|s| s.to_str()) == Some("blazar.toml")
        {
            out.push(p);
        }
    }
    Ok(())
}

fn split_line_comment(line: &str) -> (&str, &str) {
    let bytes = line.as_bytes();
    let mut in_str = false;
    let mut i = 0;
    while i < bytes.len() {
        if in_str {
            if bytes[i] == b'\\' {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            i += 1;
            continue;
        }
        if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
            return (&line[..i], &line[i..]);
        }
        i += 1;
    }
    (line, "")
}

fn simplify_bool_if(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    let rest = trimmed.strip_prefix("if ")?;
    if let Some((lhs, tail)) = rest.split_once(" == true ") {
        let ident = lhs.trim();
        if is_simple_ident(ident) {
            return Some(format!("{indent}if {ident} {tail}"));
        }
    }
    if let Some((lhs, tail)) = rest.split_once(" == false ") {
        let ident = lhs.trim();
        if is_simple_ident(ident) {
            return Some(format!("{indent}if !{ident} {tail}"));
        }
    }
    None
}

fn is_simple_ident(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}
