//! Audited native/SIMD kernel implementations and Singularity `asm fn` dispatch (RFC §8.3).

#[cfg(target_arch = "aarch64")]
pub(crate) mod rust_simd {
    use core::arch::aarch64::*;

    /// Collapse a 16-byte NEON comparison mask (each lane `0x00` or `0xFF`)
    /// into a 64-bit nibble mask (4 bits per lane, lane `k` in bits `4*k..4*k+4`).
    #[inline(always)]
    unsafe fn nibble_mask(mask: uint8x16_t) -> u64 {
        // SAFETY: NEON is mandatory on aarch64; pure register ops.
        unsafe {
            let narrowed = vshrn_n_u16(vreinterpretq_u16_u8(mask), 4);
            vget_lane_u64(vreinterpret_u64_u8(narrowed), 0)
        }
    }

    #[inline]
    pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
        let len = haystack.len();
        if from >= len {
            return None;
        }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: Every `vld1q_u8(ptr.add(offset))` is guarded by `offset + 16 <= len`
        // (and 64-byte unrolled loads by `i + 64 <= len`). NEON is guaranteed on aarch64.
        unsafe {
            let vn = vdupq_n_u8(needle);
            while i + 64 <= len {
                let c0 = vceqq_u8(vld1q_u8(ptr.add(i)), vn);
                let c1 = vceqq_u8(vld1q_u8(ptr.add(i + 16)), vn);
                let c2 = vceqq_u8(vld1q_u8(ptr.add(i + 32)), vn);
                let c3 = vceqq_u8(vld1q_u8(ptr.add(i + 48)), vn);
                let any = vorrq_u8(vorrq_u8(c0, c1), vorrq_u8(c2, c3));
                if vmaxvq_u8(any) != 0 {
                    let m0 = nibble_mask(c0);
                    if m0 != 0 {
                        return Some(i + (m0.trailing_zeros() as usize >> 2));
                    }
                    let m1 = nibble_mask(c1);
                    if m1 != 0 {
                        return Some(i + 16 + (m1.trailing_zeros() as usize >> 2));
                    }
                    let m2 = nibble_mask(c2);
                    if m2 != 0 {
                        return Some(i + 32 + (m2.trailing_zeros() as usize >> 2));
                    }
                    let m3 = nibble_mask(c3);
                    return Some(i + 48 + (m3.trailing_zeros() as usize >> 2));
                }
                i += 64;
            }
            while i + 16 <= len {
                let c = vceqq_u8(vld1q_u8(ptr.add(i)), vn);
                let m = nibble_mask(c);
                if m != 0 {
                    return Some(i + (m.trailing_zeros() as usize >> 2));
                }
                i += 16;
            }
        }
        crate::specs::find_byte(haystack, needle, i)
    }

    #[inline]
    pub fn find_byte2(haystack: &[u8], a: u8, b: u8, from: usize) -> Option<usize> {
        if a == b {
            return find_byte(haystack, a, from);
        }
        let len = haystack.len();
        if from >= len {
            return None;
        }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: Every `vld1q_u8(ptr.add(offset))` is guarded by `offset + 16 <= len`
        // (and 64-byte unrolled loads by `i + 64 <= len`). NEON is guaranteed on aarch64.
        unsafe {
            let va = vdupq_n_u8(a);
            let vb = vdupq_n_u8(b);
            while i + 64 <= len {
                let v0 = vld1q_u8(ptr.add(i));
                let v1 = vld1q_u8(ptr.add(i + 16));
                let v2 = vld1q_u8(ptr.add(i + 32));
                let v3 = vld1q_u8(ptr.add(i + 48));
                let c0 = vorrq_u8(vceqq_u8(v0, va), vceqq_u8(v0, vb));
                let c1 = vorrq_u8(vceqq_u8(v1, va), vceqq_u8(v1, vb));
                let c2 = vorrq_u8(vceqq_u8(v2, va), vceqq_u8(v2, vb));
                let c3 = vorrq_u8(vceqq_u8(v3, va), vceqq_u8(v3, vb));
                let any = vorrq_u8(vorrq_u8(c0, c1), vorrq_u8(c2, c3));
                if vmaxvq_u8(any) != 0 {
                    let m0 = nibble_mask(c0);
                    if m0 != 0 {
                        return Some(i + (m0.trailing_zeros() as usize >> 2));
                    }
                    let m1 = nibble_mask(c1);
                    if m1 != 0 {
                        return Some(i + 16 + (m1.trailing_zeros() as usize >> 2));
                    }
                    let m2 = nibble_mask(c2);
                    if m2 != 0 {
                        return Some(i + 32 + (m2.trailing_zeros() as usize >> 2));
                    }
                    let m3 = nibble_mask(c3);
                    return Some(i + 48 + (m3.trailing_zeros() as usize >> 2));
                }
                i += 64;
            }
            while i + 16 <= len {
                let v = vld1q_u8(ptr.add(i));
                let c = vorrq_u8(vceqq_u8(v, va), vceqq_u8(v, vb));
                let m = nibble_mask(c);
                if m != 0 {
                    return Some(i + (m.trailing_zeros() as usize >> 2));
                }
                i += 16;
            }
        }
        crate::specs::find_byte2(haystack, a, b, i)
    }

    #[inline]
    pub fn rfind_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> Option<usize> {
        let mut hi = end.min(haystack.len());
        if start >= hi {
            return None;
        }
        let ptr = haystack.as_ptr();
        // SAFETY: Every load reads `[hi - 16 .. hi)` where `start <= hi - 16` and `hi <= haystack.len()`.
        unsafe {
            let vn = vdupq_n_u8(needle);
            while hi - start >= 16 {
                let lo = hi - 16;
                let c = vceqq_u8(vld1q_u8(ptr.add(lo)), vn);
                let m = nibble_mask(c);
                if m != 0 {
                    let lane = 15 - (m.leading_zeros() as usize >> 2);
                    return Some(lo + lane);
                }
                hi = lo;
            }
        }
        crate::specs::rfind_byte(haystack, needle, start, hi)
    }

    #[inline]
    pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
        let end = end.min(haystack.len());
        if start >= end {
            return 0;
        }
        let mut i = start;
        let mut total = 0usize;
        let ptr = haystack.as_ptr();
        // SAFETY: Every 64-byte block checks `i + 64 <= end <= haystack.len()`,
        // and every 16-byte block checks `i + 16 <= end <= haystack.len()`.
        // Each `u8` lane accumulator runs at most 255 iterations before flushing,
        // preventing u8 overflow (each match subtracts 0xFF == adds +1).
        unsafe {
            let vn = vdupq_n_u8(needle);
            while i + 64 <= end {
                let mut a0 = vdupq_n_u8(0);
                let mut a1 = vdupq_n_u8(0);
                let mut a2 = vdupq_n_u8(0);
                let mut a3 = vdupq_n_u8(0);
                let chunks = ((end - i) / 64).min(255);
                for _ in 0..chunks {
                    a0 = vsubq_u8(a0, vceqq_u8(vld1q_u8(ptr.add(i)), vn));
                    a1 = vsubq_u8(a1, vceqq_u8(vld1q_u8(ptr.add(i + 16)), vn));
                    a2 = vsubq_u8(a2, vceqq_u8(vld1q_u8(ptr.add(i + 32)), vn));
                    a3 = vsubq_u8(a3, vceqq_u8(vld1q_u8(ptr.add(i + 48)), vn));
                    i += 64;
                }
                total += vaddlvq_u8(a0) as usize
                    + vaddlvq_u8(a1) as usize
                    + vaddlvq_u8(a2) as usize
                    + vaddlvq_u8(a3) as usize;
            }
            if i + 16 <= end {
                let mut acc = vdupq_n_u8(0);
                while i + 16 <= end {
                    acc = vsubq_u8(acc, vceqq_u8(vld1q_u8(ptr.add(i)), vn));
                    i += 16;
                }
                total += vaddlvq_u8(acc) as usize;
            }
        }
        total + crate::specs::count_byte(haystack, needle, i, end)
    }

    #[inline]
    pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
        let len = haystack.len();
        if from >= len { return None; }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: Every `vld1q_u8(ptr.add(offset))` is guarded by `offset + 16 <= len`. NEON is mandatory on aarch64.
        unsafe {
            let vq = vdupq_n_u8(b'"');
            let vb = vdupq_n_u8(b'\\');
            let vc = vdupq_n_u8(0x20);
            while i + 64 <= len {
                let v0 = vld1q_u8(ptr.add(i));
                let v1 = vld1q_u8(ptr.add(i + 16));
                let v2 = vld1q_u8(ptr.add(i + 32));
                let v3 = vld1q_u8(ptr.add(i + 48));
                let c0 = vorrq_u8(vorrq_u8(vceqq_u8(v0, vq), vceqq_u8(v0, vb)), vcltq_u8(v0, vc));
                let c1 = vorrq_u8(vorrq_u8(vceqq_u8(v1, vq), vceqq_u8(v1, vb)), vcltq_u8(v1, vc));
                let c2 = vorrq_u8(vorrq_u8(vceqq_u8(v2, vq), vceqq_u8(v2, vb)), vcltq_u8(v2, vc));
                let c3 = vorrq_u8(vorrq_u8(vceqq_u8(v3, vq), vceqq_u8(v3, vb)), vcltq_u8(v3, vc));
                if vmaxvq_u8(vorrq_u8(vorrq_u8(c0, c1), vorrq_u8(c2, c3))) != 0 {
                    let m0 = nibble_mask(c0);
                    if m0 != 0 { return Some(i + (m0.trailing_zeros() as usize >> 2)); }
                    let m1 = nibble_mask(c1);
                    if m1 != 0 { return Some(i + 16 + (m1.trailing_zeros() as usize >> 2)); }
                    let m2 = nibble_mask(c2);
                    if m2 != 0 { return Some(i + 32 + (m2.trailing_zeros() as usize >> 2)); }
                    return Some(i + 48 + (nibble_mask(c3).trailing_zeros() as usize >> 2));
                }
                i += 64;
            }
            while i + 16 <= len {
                let v = vld1q_u8(ptr.add(i));
                let m = nibble_mask(vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vb)), vcltq_u8(v, vc)));
                if m != 0 { return Some(i + (m.trailing_zeros() as usize >> 2)); }
                i += 16;
            }
        }
        crate::specs::find_json_escape(haystack, i)
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) mod rust_simd {
    use core::arch::x86_64::*;

    #[inline]
    pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
        let len = haystack.len();
        if from >= len {
            return None;
        }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: SSE2 is mandatory on x86_64; unaligned loads are guarded by `i + 64 <= len` / `i + 16 <= len`.
        unsafe {
            let vn = _mm_set1_epi8(needle as i8);
            while i + 64 <= len {
                let m0 = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(i) as *const __m128i),
                    vn,
                )) as u32;
                let m1 = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(i + 16) as *const __m128i),
                    vn,
                )) as u32;
                let m2 = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(i + 32) as *const __m128i),
                    vn,
                )) as u32;
                let m3 = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(i + 48) as *const __m128i),
                    vn,
                )) as u32;
                if (m0 | m1 | m2 | m3) != 0 {
                    if m0 != 0 {
                        return Some(i + m0.trailing_zeros() as usize);
                    }
                    if m1 != 0 {
                        return Some(i + 16 + m1.trailing_zeros() as usize);
                    }
                    if m2 != 0 {
                        return Some(i + 32 + m2.trailing_zeros() as usize);
                    }
                    return Some(i + 48 + m3.trailing_zeros() as usize);
                }
                i += 64;
            }
            while i + 16 <= len {
                let m = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(i) as *const __m128i),
                    vn,
                )) as u32;
                if m != 0 {
                    return Some(i + m.trailing_zeros() as usize);
                }
                i += 16;
            }
        }
        crate::specs::find_byte(haystack, needle, i)
    }

    #[inline]
    pub fn find_byte2(haystack: &[u8], a: u8, b: u8, from: usize) -> Option<usize> {
        if a == b {
            return find_byte(haystack, a, from);
        }
        let len = haystack.len();
        if from >= len {
            return None;
        }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: SSE2 is mandatory on x86_64; unaligned loads are guarded by `i + 16 <= len`.
        unsafe {
            let va = _mm_set1_epi8(a as i8);
            let vb = _mm_set1_epi8(b as i8);
            while i + 16 <= len {
                let v = _mm_loadu_si128(ptr.add(i) as *const __m128i);
                let eq = _mm_or_si128(_mm_cmpeq_epi8(v, va), _mm_cmpeq_epi8(v, vb));
                let m = _mm_movemask_epi8(eq) as u32;
                if m != 0 {
                    return Some(i + m.trailing_zeros() as usize);
                }
                i += 16;
            }
        }
        crate::specs::find_byte2(haystack, a, b, i)
    }

    #[inline]
    pub fn rfind_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> Option<usize> {
        let mut hi = end.min(haystack.len());
        if start >= hi {
            return None;
        }
        let ptr = haystack.as_ptr();
        // SAFETY: SSE2 is mandatory on x86_64; every load reads `[hi - 16 .. hi)`.
        unsafe {
            let vn = _mm_set1_epi8(needle as i8);
            while hi - start >= 16 {
                let lo = hi - 16;
                let m = _mm_movemask_epi8(_mm_cmpeq_epi8(
                    _mm_loadu_si128(ptr.add(lo) as *const __m128i),
                    vn,
                )) as u32;
                if m != 0 {
                    return Some(lo + (31 - m.leading_zeros() as usize));
                }
                hi = lo;
            }
        }
        crate::specs::rfind_byte(haystack, needle, start, hi)
    }

    #[inline]
    pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
        let end = end.min(haystack.len());
        if start >= end {
            return 0;
        }
        let mut i = start;
        let mut total = 0usize;
        let ptr = haystack.as_ptr();
        // SAFETY: SSE2 is mandatory on x86_64; loads are bounds-checked and
        // each byte lane accumulates at most 255 iterations before flushing via `_mm_sad_epu8`.
        unsafe {
            let vn = _mm_set1_epi8(needle as i8);
            let zero = _mm_setzero_si128();
            while i + 16 <= end {
                let mut acc = zero;
                let chunks = ((end - i) / 16).min(255);
                for _ in 0..chunks {
                    let eq = _mm_cmpeq_epi8(_mm_loadu_si128(ptr.add(i) as *const __m128i), vn);
                    acc = _mm_sub_epi8(acc, eq);
                    i += 16;
                }
                let sad = _mm_sad_epu8(acc, zero);
                let lo = _mm_cvtsi128_si64(sad) as u64;
                let hi = _mm_cvtsi128_si64(_mm_srli_si128(sad, 8)) as u64;
                total += (lo + hi) as usize;
            }
        }
        total + crate::specs::count_byte(haystack, needle, i, end)
    }

    #[inline]
    pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
        let len = haystack.len();
        if from >= len { return None; }
        let mut i = from;
        let ptr = haystack.as_ptr();
        // SAFETY: SSE2 is mandatory on x86_64; loads are guarded by `i + 16 <= len`.
        // For unsigned bytes, `b < 0x20` iff `(b & 0xE0) == 0`.
        unsafe {
            let vq = _mm_set1_epi8(b'"' as i8);
            let vb = _mm_set1_epi8(b'\\' as i8);
            let hi = _mm_set1_epi8(0xE0u8 as i8);
            let z = _mm_setzero_si128();
            while i + 16 <= len {
                let v = _mm_loadu_si128(ptr.add(i) as *const __m128i);
                let any = _mm_or_si128(
                    _mm_or_si128(_mm_cmpeq_epi8(v, vq), _mm_cmpeq_epi8(v, vb)),
                    _mm_cmpeq_epi8(_mm_and_si128(v, hi), z),
                );
                let m = _mm_movemask_epi8(any) as u32;
                if m != 0 { return Some(i + m.trailing_zeros() as usize); }
                i += 16;
            }
        }
        crate::specs::find_json_escape(haystack, i)
    }
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub(crate) mod rust_simd {
    pub use crate::specs::{count_byte, find_byte, find_byte2, find_json_escape, rfind_byte};
}


/// Per-kernel Wave E5B (S4) evidence-gated default dispatch flags (see `docs/lang/BLAZAR_E5B_VERDICT.md`).
/// - `count_byte`: PROMOTED (`true`) — 1.44x–2.00x on 0–256B across Apple M6 & M2 Pro, zero E2E regressions.
/// - `find_byte`: HELD (`false`) — -3.4% on dense `baryon_search` (M2 Pro) due to FFI call boundary vs inline NEON.
/// - `find_json_escape`: HELD (`false`) — -5.4% on dense JSON escapes (M2 Pro) due to hit-reload + FFI boundary.
pub const DEFAULT_SINGULARITY_FIND_BYTE: bool = false;
pub const DEFAULT_SINGULARITY_COUNT_BYTE: bool = cfg!(all(not(miri), target_arch = "aarch64", unix));
pub const DEFAULT_SINGULARITY_FIND_JSON_ESCAPE: bool = false;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AsmBackendMode { Auto, Disabled, RustSimd, Singularity }

pub(crate) use rust_simd::{find_byte2, rfind_byte};

#[inline]
pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    if singularity::use_singularity_for_bit(DEFAULT_SINGULARITY_FIND_BYTE, 1) {
        crate::singularity_asm::find_byte(haystack, needle, from)
    } else {
        rust_simd::find_byte(haystack, needle, from)
    }
}

#[inline]
pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
    if singularity::use_singularity_for_bit(DEFAULT_SINGULARITY_COUNT_BYTE, 2) {
        crate::singularity_asm::count_byte(haystack, needle, start, end)
    } else {
        rust_simd::count_byte(haystack, needle, start, end)
    }
}

#[inline]
pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
    if singularity::use_singularity_for_bit(DEFAULT_SINGULARITY_FIND_JSON_ESCAPE, 4) {
        crate::singularity_asm::find_json_escape(haystack, from)
    } else {
        rust_simd::find_json_escape(haystack, from)
    }
}

pub mod singularity {
    use core::sync::atomic::{AtomicU8, Ordering};
    use super::AsmBackendMode;

    const STATE_UNINIT: u8 = 0;
    const STATE_AUTO: u8 = 1;
    const STATE_DISABLED: u8 = 2;
    const STATE_RUST_SIMD: u8 = 3;
    const STATE_SINGULARITY: u8 = 4;
    const STATE_MASKED: u8 = 5;

    static ENV_STATE: AtomicU8 = AtomicU8::new(STATE_UNINIT);
    static OVERRIDE_STATE: AtomicU8 = AtomicU8::new(STATE_UNINIT);
    static KERNEL_MASK: AtomicU8 = AtomicU8::new(0xFF);

    #[inline]
    pub fn parse_mode(val: Option<&str>) -> AsmBackendMode {
        match val.map(str::trim) {
            Some(v) if v.eq_ignore_ascii_case("0") || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off") || v.eq_ignore_ascii_case("no") || v.eq_ignore_ascii_case("disabled") => AsmBackendMode::Disabled,
            Some(v) if v.eq_ignore_ascii_case("rust-simd") || v.eq_ignore_ascii_case("rust_simd") || v.eq_ignore_ascii_case("simd") => AsmBackendMode::RustSimd,
            Some(v) if v.eq_ignore_ascii_case("singularity") || v.eq_ignore_ascii_case("asm") => AsmBackendMode::Singularity,
            _ => AsmBackendMode::Auto,
        }
    }

    #[inline]
    fn mode_to_u8(m: AsmBackendMode) -> u8 {
        match m {
            AsmBackendMode::Auto => STATE_AUTO,
            AsmBackendMode::Disabled => STATE_DISABLED,
            AsmBackendMode::RustSimd => STATE_RUST_SIMD,
            AsmBackendMode::Singularity => STATE_SINGULARITY,
        }
    }

    #[inline]
    fn u8_to_mode(v: u8) -> AsmBackendMode {
        match v {
            STATE_DISABLED => AsmBackendMode::Disabled,
            STATE_RUST_SIMD => AsmBackendMode::RustSimd,
            STATE_SINGULARITY => AsmBackendMode::Singularity,
            _ => AsmBackendMode::Auto,
        }
    }

    #[inline] pub fn asm_enabled_for_value(val: Option<&str>) -> bool { !matches!(parse_mode(val), AsmBackendMode::Disabled) }

    #[cold]
    fn init_env_state() -> u8 {
        let val = std::env::var_os("BARYON_BLAZAR_ASM");
        let code = mode_to_u8(parse_mode(val.as_deref().and_then(|s| s.to_str())));
        ENV_STATE.store(code, Ordering::Relaxed);
        code
    }

    #[inline(always)]
    fn active_state() -> u8 {
        let mut st = ENV_STATE.load(Ordering::Relaxed);
        if st == STATE_UNINIT { st = init_env_state(); }
        // Explicit `BARYON_BLAZAR_ASM=0` kill switch always takes precedence over in-process overrides.
        if st == STATE_DISABLED { return STATE_DISABLED; }
        let ov = OVERRIDE_STATE.load(Ordering::Relaxed);
        if ov != STATE_UNINIT { ov } else { st }
    }

    #[inline] pub fn active_mode() -> AsmBackendMode { u8_to_mode(active_state()) }
    #[inline] pub fn set_runtime_override(mode: Option<AsmBackendMode>) {
        KERNEL_MASK.store(0xFF, Ordering::Relaxed);
        OVERRIDE_STATE.store(mode.map(mode_to_u8).unwrap_or(STATE_UNINIT), Ordering::Relaxed);
    }
    #[inline] pub fn set_runtime_kernel_mask(mask: u8) {
        KERNEL_MASK.store(mask, Ordering::Relaxed);
        OVERRIDE_STATE.store(STATE_MASKED, Ordering::Relaxed);
    }

    #[inline(always)]
    pub(crate) fn use_singularity_for_bit(default_promoted: bool, bit: u8) -> bool {
        match active_state() {
            STATE_SINGULARITY => true,
            STATE_MASKED => (KERNEL_MASK.load(Ordering::Relaxed) & bit) != 0,
            STATE_RUST_SIMD | STATE_DISABLED => false,
            _ => default_promoted,
        }
    }

    #[inline] pub fn asm_enabled() -> bool { active_state() != STATE_DISABLED }

    #[inline]
    pub fn default_uses_singularity(kernel_id: &str) -> bool {
        match kernel_id {
            "bytes.sasm::find_byte" | "find_byte" => super::DEFAULT_SINGULARITY_FIND_BYTE,
            "bytes.sasm::count_byte" | "count_byte" => super::DEFAULT_SINGULARITY_COUNT_BYTE,
            "bytes.sasm::find_json_escape" | "find_json_escape" => super::DEFAULT_SINGULARITY_FIND_JSON_ESCAPE,
            _ => false,
        }
    }

    #[inline]
    pub fn kernel_supported(kernel_id: &str) -> bool {
        if !asm_enabled() { return false; }
        cfg!(any(target_arch = "aarch64", target_arch = "x86_64"))
            && matches!(kernel_id, "bytes.sasm::find_byte" | "bytes.sasm::count_byte" | "bytes.sasm::find_json_escape")
    }

    #[inline]
    pub fn find_byte_u64(haystack: &[u8], needle: u64) -> u64 {
        if needle > 255 { return haystack.len() as u64; }
        super::find_byte(haystack, needle as u8, 0).map(|i| i as u64).unwrap_or(haystack.len() as u64)
    }

    #[inline]
    pub fn count_byte_u64(haystack: &[u8], needle: u64) -> u64 {
        if needle > 255 { return 0; }
        super::count_byte(haystack, needle as u8, 0, haystack.len()) as u64
    }

    #[inline]
    pub fn find_json_escape_u64(haystack: &[u8]) -> u64 {
        super::find_json_escape(haystack, 0).map(|i| i as u64).unwrap_or(haystack.len() as u64)
    }
}
