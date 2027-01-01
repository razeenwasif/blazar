#!/usr/bin/env python3
"""Generate or verify tools/blazar/simd/src/singularity_asm.rs from Singularity .S kernels."""
from __future__ import annotations
import argparse, hashlib, re, subprocess, sys
from pathlib import Path

KERNELS = ("find_byte", "count_byte", "find_json_escape")
LOCAL_RE = re.compile(r"LOCAL\(([A-Za-z0-9_]+)\)")

def repo_root() -> Path:
    return Path(__file__).resolve().parents[3]

def emit_avx2(root: Path, kernel: str) -> str:
    cmd = ["cargo", "run", "--release", "--locked", "--offline", "--quiet", "--",
           "emit", "kernels/bytes.sasm", kernel, "avx2"]
    res = subprocess.run(cmd, cwd=root / "tools/singularity", capture_output=True, text=True)
    if res.returncode != 0:
        raise RuntimeError(f"singularity emit {kernel} avx2 failed (exit {res.returncode}):\n{res.stderr}")
    return res.stdout

def extract_body_lines(raw_asm: str, orig_symbol: str) -> tuple[list[str], list[str]]:
    comments, body = [], []
    skip_else, in_ifdef, seen_symbol = False, 0, False
    for raw_line in raw_asm.splitlines():
        s = raw_line.strip()
        if not s:
            continue
        if s.startswith("//"):
            if not seen_symbol:
                comments.append(s)
            continue
        if s.startswith("#ifdef"):
            in_ifdef += 1; skip_else = False; continue
        if s.startswith("#else"):
            skip_else = True; continue
        if s.startswith("#endif"):
            in_ifdef = max(0, in_ifdef - 1); skip_else = False; continue
        if s.startswith("#define"):
            continue
        if in_ifdef > 0:
            if s.startswith(".globl") or s in (f"_{orig_symbol}:", f"{orig_symbol}:") or ".note.GNU-stack" in s:
                if s in (f"_{orig_symbol}:", f"{orig_symbol}:"):
                    seen_symbol = True
                continue
            if skip_else:
                continue
        if s in (".text", ".intel_syntax noprefix") or (not seen_symbol and s.startswith(".p2align")):
            continue
        body.append(s)
    if not body:
        raise ValueError(f"No assembly instructions extracted for {orig_symbol}")
    return comments, body

def format_asm_line(line: str, label_prefix: str) -> str:
    escaped = line.replace("{", "{{").replace("}", "}}")
    parts, pos = [], 0
    for m in LOCAL_RE.finditer(escaped):
        if m.start() > pos:
            parts.append(f'"{escaped[pos:m.start()]}"')
        parts.append(f'asm_lbl!("{label_prefix}_{m.group(1)}")')
        pos = m.end()
    if pos < len(escaped):
        parts.append(f'"{escaped[pos:]}"')
    if len(parts) == 1 and parts[0].startswith('"'):
        return f"    {parts[0]},"
    return f'    concat!({", ".join(parts)}),'

def emit_block(sym: str, lbl: str, comments: list[str], body: list[str]) -> str:
    lines = [f"    {c}" for c in comments] + [
        "    global_asm!(", '        ".p2align 6",', f'        asm_fn_header!("{sym}"),',
        *("    " + format_asm_line(insn, lbl) for insn in body),
        f'        asm_fn_footer!("{sym}"),', "    );"
    ]
    return "\n".join(lines)

HEADER_TMPL = '''//! Machine-generated Singularity byte-kernel bindings (`core::arch::global_asm!`, Wave E5B S4).
//!
//! GENERATED FILE — DO NOT HAND-EDIT.
//! Regenerate or verify: `python3 tools/blazar/simd/sync_singularity_asm.py --write|--check`
//!
//! Source kernel digests:
__DIGESTS__

#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(target_vendor = "apple")]
macro_rules! asm_fn_header { ($n:literal) => { concat!(".globl _", $n, "\\n.private_extern _", $n, "\\n_", $n, ":") }; }
#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(not(target_vendor = "apple"))]
macro_rules! asm_fn_header { ($n:literal) => { concat!(".globl ", $n, "\\n.hidden ", $n, "\\n.type ", $n, ", @function\\n", $n, ":") }; }

#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(target_vendor = "apple")]
macro_rules! asm_fn_footer { ($n:literal) => { "" }; }
#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(not(target_vendor = "apple"))]
macro_rules! asm_fn_footer { ($n:literal) => { concat!(".size ", $n, ", . - ", $n) }; }

#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(target_vendor = "apple")]
macro_rules! asm_lbl { ($n:literal) => { concat!("L", $n) }; }
#[cfg(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64")))]
#[cfg(not(target_vendor = "apple"))]
macro_rules! asm_lbl { ($n:literal) => { concat!(".L", $n) }; }

#[cfg(all(not(miri), target_arch = "aarch64", unix))]
mod imp {
    use core::arch::global_asm;

__NEON__

    unsafe extern "C" {
        fn blazar_singularity_neon_find_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_neon_count_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_neon_find_json_escape(p: *const u8, n: usize) -> usize;
    }

    #[inline] pub fn is_available(kernel: &str) -> bool { matches!(kernel, "find_byte" | "count_byte" | "find_json_escape") }
    #[inline] pub fn active_isa() -> &'static str { "neon" }

    #[inline]
    pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
        if from >= haystack.len() { return None; }
        let sub = &haystack[from..];
        // SAFETY: `sub` is non-empty mapped memory; NEON is mandatory on Unix aarch64; `reads page` stays within mapped 4 KiB pages.
        let idx = unsafe { blazar_singularity_neon_find_byte(sub.as_ptr(), sub.len(), needle) };
        if idx < sub.len() { Some(from + idx) } else { None }
    }

    #[inline]
    pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
        let end = end.min(haystack.len());
        if start >= end { return 0; }
        let sub = &haystack[start..end];
        // SAFETY: `sub` is non-empty mapped memory; NEON is mandatory on Unix aarch64; `reads page` stays within mapped 4 KiB pages.
        unsafe { blazar_singularity_neon_count_byte(sub.as_ptr(), sub.len(), needle) }
    }

    #[inline]
    pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
        if from >= haystack.len() { return None; }
        let sub = &haystack[from..];
        // SAFETY: `sub` is non-empty mapped memory; NEON is mandatory on Unix aarch64; `reads page` stays within mapped 4 KiB pages.
        let idx = unsafe { blazar_singularity_neon_find_json_escape(sub.as_ptr(), sub.len()) };
        if idx < sub.len() { Some(from + idx) } else { None }
    }
}
'''

X86_AND_FALLBACK_TMPL = '''
#[cfg(all(not(miri), target_arch = "x86_64", unix))]
mod imp {
    use core::arch::global_asm;

__X86__

    unsafe extern "sysv64" {
        fn blazar_singularity_avx2_find_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_avx2_count_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_avx2_find_json_escape(p: *const u8, n: usize) -> usize;
        fn blazar_singularity_avx512_find_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_avx512_count_byte(p: *const u8, n: usize, needle: u8) -> usize;
        fn blazar_singularity_avx512_find_json_escape(p: *const u8, n: usize) -> usize;
    }

    #[inline] fn has_avx2() -> bool {
        std::is_x86_feature_detected!("avx2")
            && std::is_x86_feature_detected!("bmi1")
            && std::is_x86_feature_detected!("bmi2")
            && std::is_x86_feature_detected!("popcnt")
    }
    #[inline] fn has_avx512_basic() -> bool {
        std::is_x86_feature_detected!("avx512f")
            && std::is_x86_feature_detected!("avx512bw")
            && std::is_x86_feature_detected!("avx512vl")
            && std::is_x86_feature_detected!("bmi1")
            && std::is_x86_feature_detected!("bmi2")
            && std::is_x86_feature_detected!("popcnt")
    }
    #[inline] fn has_avx512_vbmi() -> bool { has_avx512_basic() && std::is_x86_feature_detected!("avx512vbmi") }

    #[inline]
    pub fn is_available(kernel: &str) -> bool {
        match kernel {
            "find_byte" | "count_byte" => has_avx512_basic() || has_avx2(),
            "find_json_escape" => has_avx512_vbmi() || has_avx2(),
            _ => false,
        }
    }

    #[inline]
    pub fn active_isa() -> &'static str {
        if has_avx512_vbmi() { "avx512+vbmi" } else if has_avx512_basic() { "avx512" }
        else if has_avx2() { "avx2" } else { "none" }
    }

    #[inline]
    pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
        if from >= haystack.len() { return None; }
        let sub = &haystack[from..];
        let idx = if has_avx512_basic() {
            // SAFETY: CPUID verified AVX-512F/BW/VL/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx512_find_byte(sub.as_ptr(), sub.len(), needle) }
        } else if has_avx2() {
            // SAFETY: CPUID verified AVX2/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx2_find_byte(sub.as_ptr(), sub.len(), needle) }
        } else {
            return crate::kernels::rust_simd::find_byte(haystack, needle, from);
        };
        if idx < sub.len() { Some(from + idx) } else { None }
    }

    #[inline]
    pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
        let end = end.min(haystack.len());
        if start >= end { return 0; }
        let sub = &haystack[start..end];
        if has_avx512_basic() {
            // SAFETY: CPUID verified AVX-512F/BW/VL/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx512_count_byte(sub.as_ptr(), sub.len(), needle) }
        } else if has_avx2() {
            // SAFETY: CPUID verified AVX2/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx2_count_byte(sub.as_ptr(), sub.len(), needle) }
        } else {
            crate::kernels::rust_simd::count_byte(haystack, needle, start, end)
        }
    }

    #[inline]
    pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
        if from >= haystack.len() { return None; }
        let sub = &haystack[from..];
        let idx = if has_avx512_vbmi() {
            // SAFETY: CPUID verified AVX-512F/BW/VL/VBMI/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx512_find_json_escape(sub.as_ptr(), sub.len()) }
        } else if has_avx2() {
            // SAFETY: CPUID verified AVX2/BMI1/BMI2/POPCNT; `sub` is non-empty mapped memory; `reads page` stays within mapped 4 KiB pages.
            unsafe { blazar_singularity_avx2_find_json_escape(sub.as_ptr(), sub.len()) }
        } else {
            return crate::kernels::rust_simd::find_json_escape(haystack, from);
        };
        if idx < sub.len() { Some(from + idx) } else { None }
    }
}

#[cfg(not(all(not(miri), unix, any(target_arch = "aarch64", target_arch = "x86_64"))))]
mod imp {
    #[inline] pub fn is_available(_kernel: &str) -> bool { false }
    #[inline] pub fn active_isa() -> &'static str { "none" }
    #[inline] pub fn find_byte(h: &[u8], n: u8, f: usize) -> Option<usize> { crate::kernels::rust_simd::find_byte(h, n, f) }
    #[inline] pub fn count_byte(h: &[u8], n: u8, s: usize, e: usize) -> usize { crate::kernels::rust_simd::count_byte(h, n, s, e) }
    #[inline] pub fn find_json_escape(h: &[u8], f: usize) -> Option<usize> { crate::kernels::rust_simd::find_json_escape(h, f) }
}

pub(crate) use imp::{active_isa, count_byte, find_byte, find_json_escape, is_available};
'''

def generate_rust(root: Path) -> str:
    m6_dir = root / "tools/singularity/results/m6-run2"
    zen4_dir = root / "tools/singularity/results/zen4-run2"
    bytes_sasm_raw = (root / "tools/singularity/kernels/bytes.sasm").read_text("utf-8")
    neon_blocks, x86_blocks = [], []
    digests = [f"//!   kernels/bytes.sasm sha256={hashlib.sha256(bytes_sasm_raw.encode()).hexdigest()[:16]}"]
    for k in KERNELS:
        for tag, raw, blocks, src_lbl in [
            ("neon", (m6_dir / f"{k}.neon.S").read_text("utf-8"), neon_blocks, f"m6-run2/{k}.neon.S"),
            ("avx2", emit_avx2(root, k), x86_blocks, f"emit/{k}.avx2.S"),
            ("avx512", (zen4_dir / f"{k}.avx512.S").read_text("utf-8"), x86_blocks, f"zen4-run2/{k}.avx512.S"),
        ]:
            digests.append(f"//!   {src_lbl} sha256={hashlib.sha256(raw.encode()).hexdigest()[:16]}")
            c, b = extract_body_lines(raw, k)
            blocks.append(emit_block(f"blazar_singularity_{tag}_{k}", f"bs_{tag}_{k}", c, b))
    return (
        HEADER_TMPL.replace("__DIGESTS__", "\n".join(digests)).replace("__NEON__", "\n\n".join(neon_blocks))
        + X86_AND_FALLBACK_TMPL.replace("__X86__", "\n\n".join(x86_blocks))
    )

def main() -> int:
    ap = argparse.ArgumentParser()
    g = ap.add_mutually_exclusive_group(required=True)
    g.add_argument("--write", action="store_true")
    g.add_argument("--check", action="store_true")
    args = ap.parse_args()
    root = repo_root()
    out = root / "tools/blazar/simd/src/singularity_asm.rs"
    expected = generate_rust(root)
    if args.write:
        out.write_text(expected, "utf-8")
        print(f"wrote {out} ({len(expected.splitlines())} lines)")
        return 0
    if not out.is_file() or out.read_text("utf-8") != expected:
        print(f"FAIL: {out} out of sync; run python3 tools/blazar/simd/sync_singularity_asm.py --write", file=sys.stderr)
        return 1
    print(f"OK: {out} matches Singularity .S sources ({len(expected.splitlines())} lines)")
    return 0

if __name__ == "__main__":
    raise SystemExit(main())
