//! Human-reviewed safe-Rust oracle specifications for `blazar_simd` and Singularity contracts.
//!
//! Review-surface split (RFC §8.3): this module contains ONLY pure, readable,
//! `#![forbid(unsafe_code)]`-compatible scalar reference specifications and static
//! Singularity kernel contract descriptors. Platform SIMD/assembly implementations
//! live strictly in `kernels.rs`.

/// Static contract descriptor mirroring `tools/singularity/kernels/bytes.sasm`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SingularityKernelSpec {
    pub id: &'static str,
    pub reads: &'static str,
    pub term: &'static str,
    pub has_param: bool,
    pub blazar_signature: &'static str,
}

/// Audited `bytes.sasm` kernels bound by Blazar `asm fn` (Wave E5A).
pub const BYTES_SASM_SPECS: &[SingularityKernelSpec] = &[
    SingularityKernelSpec {
        id: "bytes.sasm::find_byte",
        reads: "page",
        term: "first",
        has_param: true,
        blazar_signature: "fn(Bytes, u64) -> u64",
    },
    SingularityKernelSpec {
        id: "bytes.sasm::count_byte",
        reads: "page",
        term: "tally",
        has_param: true,
        blazar_signature: "fn(Bytes, u64) -> u64",
    },
    SingularityKernelSpec {
        id: "bytes.sasm::find_json_escape",
        reads: "page",
        term: "first",
        has_param: false,
        blazar_signature: "fn(Bytes) -> u64",
    },
];

#[inline]
pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    if from >= haystack.len() {
        return None;
    }
    let mut i = from;
    while i < haystack.len() {
        if haystack[i] == needle {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
pub fn find_byte2(haystack: &[u8], a: u8, b: u8, from: usize) -> Option<usize> {
    if from >= haystack.len() {
        return None;
    }
    let mut i = from;
    while i < haystack.len() {
        let c = haystack[i];
        if c == a || c == b {
            return Some(i);
        }
        i += 1;
    }
    None
}

#[inline]
pub fn rfind_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> Option<usize> {
    let end = end.min(haystack.len());
    if start >= end {
        return None;
    }
    let mut i = end;
    while i > start {
        i -= 1;
        if haystack[i] == needle {
            return Some(i);
        }
    }
    None
}

#[inline]
pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
    let end = end.min(haystack.len());
    if start >= end {
        return 0;
    }
    let mut count = 0usize;
    let mut i = start;
    while i < end {
        if haystack[i] == needle {
            count += 1;
        }
        i += 1;
    }
    count
}

/// Find the smallest index `idx >= from` where `haystack[idx]` requires JSON string escaping:
/// `b < 0x20 || b == b'"' || b == b'\\'`. Matches `tools/singularity/kernels/bytes.sasm::find_json_escape`.
#[inline]
pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
    if from >= haystack.len() {
        return None;
    }
    let mut i = from;
    while i < haystack.len() {
        let c = haystack[i];
        if c < 0x20 || c == b'"' || c == b'\\' {
            return Some(i);
        }
        i += 1;
    }
    None
}
