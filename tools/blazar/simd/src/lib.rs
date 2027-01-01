//! Audited, zero-dependency SIMD byte-scanning kernels for Blazar (`Bytes`) and
//! Singularity `asm fn` contracts (Wave E5A).
//!
//! Review-surface split (RFC §8.3):
//! - [`specs`]: human-reviewed safe-Rust oracle specifications and Singularity kernel descriptors.
//! - `kernels`: audited platform SIMD/assembly implementations (`#![deny(unsafe_op_in_unsafe_fn)]`)
//!   and the [`singularity`] runtime dispatch boundary (`BARYON_BLAZAR_ASM=0` kill switch).

#![deny(unsafe_op_in_unsafe_fn)]

pub mod specs;
pub use specs as scalar;
mod kernels;
mod singularity_asm;
pub use kernels::{singularity, AsmBackendMode};

/// Explicit backend entrypoints for paired AB/BA benchmarking and differential verification.
pub mod backends {
    pub use crate::kernels::AsmBackendMode;
    pub use crate::kernels::singularity::{default_uses_singularity, set_runtime_kernel_mask, set_runtime_override};

    pub mod rust_simd {
        #[inline] pub fn find_byte(h: &[u8], n: u8, f: usize) -> Option<usize> { crate::kernels::rust_simd::find_byte(h, n, f) }
        #[inline] pub fn count_byte(h: &[u8], n: u8, s: usize, e: usize) -> usize { crate::kernels::rust_simd::count_byte(h, n, s, e) }
        #[inline] pub fn find_json_escape(h: &[u8], f: usize) -> Option<usize> { crate::kernels::rust_simd::find_json_escape(h, f) }
    }

    pub mod singularity_asm {
        #[inline] pub fn is_available(kernel: &str) -> bool { crate::singularity_asm::is_available(kernel) }
        #[inline] pub fn active_isa() -> &'static str { crate::singularity_asm::active_isa() }
        #[inline] pub fn find_byte(h: &[u8], n: u8, f: usize) -> Option<usize> { crate::singularity_asm::find_byte(h, n, f) }
        #[inline] pub fn count_byte(h: &[u8], n: u8, s: usize, e: usize) -> usize { crate::singularity_asm::count_byte(h, n, s, e) }
        #[inline] pub fn find_json_escape(h: &[u8], f: usize) -> Option<usize> { crate::singularity_asm::find_json_escape(h, f) }
    }
}

/// Find the smallest index `idx >= from` with `haystack[idx] == needle`.
#[inline]
pub fn find_byte(haystack: &[u8], needle: u8, from: usize) -> Option<usize> {
    kernels::find_byte(haystack, needle, from)
}

/// Find the smallest index `idx >= from` with `haystack[idx] == a || haystack[idx] == b`.
#[inline]
pub fn find_byte2(haystack: &[u8], a: u8, b: u8, from: usize) -> Option<usize> {
    kernels::find_byte2(haystack, a, b, from)
}

/// Find the largest index `idx` in `[start, end.min(haystack.len()))` with `haystack[idx] == needle`.
#[inline]
pub fn rfind_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> Option<usize> {
    kernels::rfind_byte(haystack, needle, start, end)
}

/// Count occurrences of `needle` in `[start, end.min(haystack.len()))`.
#[inline]
pub fn count_byte(haystack: &[u8], needle: u8, start: usize, end: usize) -> usize {
    kernels::count_byte(haystack, needle, start, end)
}

/// Find the smallest index `idx >= from` where `haystack[idx]` needs JSON escaping (`< 0x20`, `"`, `\\`).
#[inline]
pub fn find_json_escape(haystack: &[u8], from: usize) -> Option<usize> {
    kernels::find_json_escape(haystack, from)
}

/// Blazar `Bytes::find_byte(byte: u64, from: u64) -> Option<u64>` entrypoint.
#[inline]
pub fn find_byte_u64(haystack: &[u8], byte: u64, from: u64) -> Option<u64> {
    if byte > 255 {
        return None;
    }
    let from = usize::try_from(from).ok()?;
    find_byte(haystack, byte as u8, from).map(|i| i as u64)
}

/// Blazar `Bytes::find_byte2(a: u64, b: u64, from: u64) -> Option<u64>` entrypoint.
#[inline]
pub fn find_byte2_u64(haystack: &[u8], a: u64, b: u64, from: u64) -> Option<u64> {
    let from = usize::try_from(from).ok()?;
    match (a <= 255, b <= 255) {
        (true, true) => find_byte2(haystack, a as u8, b as u8, from).map(|i| i as u64),
        (true, false) => find_byte(haystack, a as u8, from).map(|i| i as u64),
        (false, true) => find_byte(haystack, b as u8, from).map(|i| i as u64),
        (false, false) => None,
    }
}

/// Blazar `Bytes::rfind_byte(byte: u64, start: u64, end: u64) -> Option<u64>` entrypoint.
#[inline]
pub fn rfind_byte_u64(haystack: &[u8], byte: u64, start: u64, end: u64) -> Option<u64> {
    if byte > 255 {
        return None;
    }
    let start = usize::try_from(start).ok()?;
    let end = usize::try_from(end).unwrap_or(usize::MAX);
    rfind_byte(haystack, byte as u8, start, end).map(|i| i as u64)
}

/// Blazar `Bytes::count_byte(byte: u64, start: u64, end: u64) -> u64` entrypoint.
#[inline]
pub fn count_byte_u64(haystack: &[u8], byte: u64, start: u64, end: u64) -> u64 {
    if byte > 255 {
        return 0;
    }
    let Ok(start) = usize::try_from(start) else {
        return 0;
    };
    let end = usize::try_from(end).unwrap_or(usize::MAX);
    count_byte(haystack, byte as u8, start, end) as u64
}

/// Blazar `Bytes::find_json_escape(from: u64) -> Option<u64>` entrypoint.
#[inline]
pub fn find_json_escape_u64(haystack: &[u8], from: u64) -> Option<u64> {
    let from = usize::try_from(from).ok()?;
    find_json_escape(haystack, from).map(|i| i as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SplitMix64(u64);
    impl SplitMix64 {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
    }

    #[test]
    fn exhaustive_lengths_and_positions() {
        for len in 0..=192 {
            let mut buf = vec![0x55u8; len];
            assert_eq!(find_byte(&buf, b'\n', 0), None);
            assert_eq!(find_byte2(&buf, b'a', b'A', 0), None);
            assert_eq!(rfind_byte(&buf, b'\n', 0, len), None);
            assert_eq!(count_byte(&buf, b'\n', 0, len), 0);
            for pos in 0..len {
                buf[pos] = b'\n';
                for from in [0, pos.saturating_sub(1), pos, pos + 1, len, len + 7] {
                    assert_eq!(
                        find_byte(&buf, b'\n', from),
                        scalar::find_byte(&buf, b'\n', from),
                        "find_byte len={len} pos={pos} from={from}"
                    );
                    assert_eq!(
                        find_byte2(&buf, b'\n', b'Z', from),
                        scalar::find_byte2(&buf, b'\n', b'Z', from),
                        "find_byte2(a) len={len} pos={pos} from={from}"
                    );
                    assert_eq!(
                        find_byte2(&buf, b'Z', b'\n', from),
                        scalar::find_byte2(&buf, b'Z', b'\n', from),
                        "find_byte2(b) len={len} pos={pos} from={from}"
                    );
                }
                for (s, e) in [
                    (0, len),
                    (0, pos),
                    (0, pos + 1),
                    (pos, len),
                    (pos + 1, len),
                    (pos, pos),
                    (len, 0),
                ] {
                    assert_eq!(
                        rfind_byte(&buf, b'\n', s, e),
                        scalar::rfind_byte(&buf, b'\n', s, e),
                        "rfind_byte len={len} pos={pos} s={s} e={e}"
                    );
                    assert_eq!(
                        count_byte(&buf, b'\n', s, e),
                        scalar::count_byte(&buf, b'\n', s, e),
                        "count_byte len={len} pos={pos} s={s} e={e}"
                    );
                }
                buf[pos] = 0x55;
            }
        }
    }

    #[test]
    fn alignment_offsets_and_batch_boundaries() {
        // Exceed 255 * 64 = 16,320 bytes so multi-batch flushing in count_byte is thoroughly tested.
        let mut backing = vec![0xAAu8; 40_000];
        for (idx, b) in backing.iter_mut().enumerate() {
            if idx % 3 == 0 || idx % 17 == 0 {
                *b = 0xFF;
            } else if idx % 11 == 0 {
                *b = 0x00;
            }
        }
        for offset in 0..64 {
            let slice = &backing[offset..offset + 35_000];
            for needle in [0x00u8, 0xAA, 0xFF, 0x42] {
                assert_eq!(
                    count_byte(slice, needle, 0, slice.len()),
                    scalar::count_byte(slice, needle, 0, slice.len())
                );
                assert_eq!(
                    count_byte(slice, needle, 13, 34_987),
                    scalar::count_byte(slice, needle, 13, 34_987)
                );
                assert_eq!(
                    find_byte(slice, needle, 13),
                    scalar::find_byte(slice, needle, 13)
                );
                assert_eq!(
                    rfind_byte(slice, needle, 13, 34_987),
                    scalar::rfind_byte(slice, needle, 13, 34_987)
                );
            }
        }
        // All-matching buffer > 255*64 bytes tests exact maximum lane saturation (255).
        let ones = vec![b'\n'; 20_000];
        assert_eq!(count_byte(&ones, b'\n', 0, ones.len()), 20_000);
        assert_eq!(count_byte(&ones, b'\n', 7, 19_993), 19_986);
    }

    #[test]
    fn randomized_differential_vs_scalar() {
        let mut rng = SplitMix64(0xB1A2_A51D_C0DE_51D0);
        for _ in 0..10_000 {
            let len = (rng.next() as usize) % 600;
            let alphabet = 1 + ((rng.next() as usize) % 16);
            let mut buf = Vec::with_capacity(len);
            for _ in 0..len {
                buf.push((rng.next() as usize % alphabet) as u8);
            }
            let a = (rng.next() as usize % (alphabet + 2)) as u8;
            let b = (rng.next() as usize % (alphabet + 2)) as u8;
            let from = (rng.next() as usize) % (len + 5);
            let s = (rng.next() as usize) % (len + 5);
            let e = (rng.next() as usize) % (len + 5);

            assert_eq!(find_byte(&buf, a, from), scalar::find_byte(&buf, a, from));
            assert_eq!(
                find_byte2(&buf, a, b, from),
                scalar::find_byte2(&buf, a, b, from)
            );
            assert_eq!(rfind_byte(&buf, a, s, e), scalar::rfind_byte(&buf, a, s, e));
            assert_eq!(count_byte(&buf, a, s, e), scalar::count_byte(&buf, a, s, e));
        }
    }

    #[test]
    fn u64_boundary_semantics() {
        let data = b"Hello\nWorld\n";
        assert_eq!(find_byte_u64(data, 256, 0), None);
        assert_eq!(find_byte_u64(data, u64::MAX, 0), None);
        assert_eq!(find_byte_u64(data, b'o' as u64, u64::MAX), None);
        assert_eq!(find_byte2_u64(data, 300, b'W' as u64, 0), Some(6));
        assert_eq!(find_byte2_u64(data, b'H' as u64, 300, 0), Some(0));
        assert_eq!(find_byte2_u64(data, 300, 400, 0), None);
        assert_eq!(rfind_byte_u64(data, 256, 0, 12), None);
        assert_eq!(rfind_byte_u64(data, b'\n' as u64, 0, u64::MAX), Some(11));
        assert_eq!(rfind_byte_u64(data, b'\n' as u64, 0, 11), Some(5));
        assert_eq!(count_byte_u64(data, 256, 0, 12), 0);
        assert_eq!(count_byte_u64(data, b'\n' as u64, 0, u64::MAX), 2);
        assert_eq!(count_byte_u64(data, b'\n' as u64, 10, 5), 0);
    }

    #[test]
    fn find_json_escape_exhaustive_and_singularity_parity() {
        for len in 0..=192 {
            let mut buf = vec![b'a'; len];
            assert_eq!(find_json_escape(&buf, 0), None);
            assert_eq!(singularity::find_json_escape_u64(&buf), len as u64);
            for pos in 0..len {
                for &esc in &[0x00u8, 0x0a, 0x1f, b'"', b'\\'] {
                    buf[pos] = esc;
                    for from in [0, pos.saturating_sub(1), pos, pos + 1, len] {
                        assert_eq!(
                            find_json_escape(&buf, from),
                            specs::find_json_escape(&buf, from),
                            "find_json_escape len={len} pos={pos} esc={esc:#x} from={from}"
                        );
                    }
                    assert_eq!(singularity::find_json_escape_u64(&buf), pos as u64);
                }
                // Boundary bytes that must NOT trigger JSON escape
                for &safe in &[0x20u8, 0x21, 0x23, 0x5b, 0x5d, 0x7f, 0x80, 0xff] {
                    buf[pos] = safe;
                    assert_eq!(find_json_escape(&buf, 0), None);
                    assert_eq!(singularity::find_json_escape_u64(&buf), len as u64);
                }
                buf[pos] = b'a';
            }
        }
    }

    #[test]
    fn singularity_kill_switch_and_contract_specs() {
        assert_eq!(specs::BYTES_SASM_SPECS.len(), 3);
        assert!(singularity::asm_enabled_for_value(None));
        assert!(singularity::asm_enabled_for_value(Some("1")));
        assert!(singularity::asm_enabled_for_value(Some("true")));
        assert!(!singularity::asm_enabled_for_value(Some("0")));
        assert!(!singularity::asm_enabled_for_value(Some("false")));
        assert!(!singularity::asm_enabled_for_value(Some("OFF")));
        assert_eq!(singularity::find_byte_u64(b"hello", b'l' as u64), 2);
        assert_eq!(singularity::find_byte_u64(b"hello", 999), 5);
        assert_eq!(singularity::count_byte_u64(b"banana", b'a' as u64), 3);
        assert_eq!(singularity::count_byte_u64(b"banana", 999), 0);
        assert_eq!(singularity::find_json_escape_u64(b"ok\"x"), 2);
    }

    #[test]
    fn singularity_all_256_bytes_match_specs() {
        for b in 0u8..=255u8 {
            let one = [b];
            assert_eq!(
                singularity::find_byte_u64(&one, b as u64),
                specs::find_byte(&one, b, 0).unwrap_or(1) as u64
            );
            assert_eq!(
                singularity::find_byte_u64(&one, b.wrapping_add(1) as u64),
                specs::find_byte(&one, b.wrapping_add(1), 0).unwrap_or(1) as u64
            );
            assert_eq!(
                singularity::count_byte_u64(&one, b as u64),
                specs::count_byte(&one, b, 0, 1) as u64
            );
            assert_eq!(
                singularity::find_json_escape_u64(&one),
                specs::find_json_escape(&one, 0).unwrap_or(1) as u64
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn guard_page_boundary_safety_for_all_kernels() {
        use core::ffi::{c_int, c_void};
        unsafe extern "C" {
            fn sysconf(name: c_int) -> isize;
            fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: isize) -> *mut c_void;
            fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
            fn munmap(addr: *mut c_void, len: usize) -> c_int;
        }
        #[cfg(target_os = "macos")]
        const SC_PAGESIZE: c_int = 29;
        #[cfg(target_os = "linux")]
        const SC_PAGESIZE: c_int = 30;
        const PROT_NONE: c_int = 0x0;
        const PROT_READ: c_int = 0x1;
        const PROT_WRITE: c_int = 0x2;
        const MAP_PRIVATE: c_int = 0x02;
        #[cfg(target_os = "macos")]
        const MAP_ANON: c_int = 0x1000;
        #[cfg(target_os = "linux")]
        const MAP_ANON: c_int = 0x20;

        // SAFETY: Allocates [PROT_NONE guard][RW page][PROT_NONE guard] and unmaps before return.
        let page = unsafe { sysconf(SC_PAGESIZE) } as usize;
        assert!(page >= 4096);
        let total = page * 3;
        let base = unsafe {
            mmap(core::ptr::null_mut(), total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0)
        };
        assert_ne!(base as isize, -1, "mmap failed");
        assert_eq!(unsafe { mprotect(base, page, PROT_NONE) }, 0);
        assert_eq!(unsafe { mprotect(base.add(page * 2), page, PROT_NONE) }, 0);

        let rw = unsafe { core::slice::from_raw_parts_mut(base.add(page) as *mut u8, page) };
        rw.fill(b'x');

        for len in 0..=192usize {
            for &start in &[0usize, page - len] {
                let slice = &mut rw[start..start + len];
                slice.fill(b'x');
                assert_eq!(find_byte(slice, b'"', 0), None);
                assert_eq!(find_byte2(slice, b'"', b'\\', 0), None);
                assert_eq!(rfind_byte(slice, b'"', 0, len), None);
                assert_eq!(count_byte(slice, b'"', 0, len), 0);
                assert_eq!(find_json_escape(slice, 0), None);
                assert_eq!(singularity::find_byte_u64(slice, b'"' as u64), len as u64);
                assert_eq!(singularity::count_byte_u64(slice, b'"' as u64), 0);
                assert_eq!(singularity::find_json_escape_u64(slice), len as u64);
                if len > 0 {
                    slice[len - 1] = b'"';
                    assert_eq!(find_byte(slice, b'"', 0), Some(len - 1));
                    assert_eq!(rfind_byte(slice, b'"', 0, len), Some(len - 1));
                    assert_eq!(count_byte(slice, b'"', 0, len), 1);
                    assert_eq!(find_json_escape(slice, 0), Some(len - 1));
                    assert_eq!(singularity::find_byte_u64(slice, b'"' as u64), (len - 1) as u64);
                    assert_eq!(singularity::count_byte_u64(slice, b'"' as u64), 1);
                    assert_eq!(singularity::find_json_escape_u64(slice), (len - 1) as u64);
                    slice[len - 1] = b'x';
                }
            }
        }
        assert_eq!(unsafe { munmap(base, total) }, 0);
    }

    #[test]
    fn singularity_asm_matches_scalar_oracle_exhaustively() {
        assert!(backends::singularity_asm::is_available("find_byte") || !cfg!(target_arch = "aarch64"));
        for len in 0..=192usize {
            let mut buf = vec![b'a'; len];
            assert_eq!(backends::singularity_asm::find_byte(&buf, b'z', 0), None);
            assert_eq!(backends::singularity_asm::count_byte(&buf, b'a', 0, len), len);
            assert_eq!(backends::singularity_asm::count_byte(&buf, b'z', 0, len), 0);
            assert_eq!(backends::singularity_asm::find_json_escape(&buf, 0), None);
            if len > 0 {
                for &pos in &[0, 1, len / 2, len - 1] {
                    if pos >= len { continue; }
                    buf[pos] = b'z';
                    assert_eq!(backends::singularity_asm::find_byte(&buf, b'z', 0), Some(pos));
                    assert_eq!(backends::singularity_asm::find_byte(&buf, b'z', pos), Some(pos));
                    assert_eq!(backends::singularity_asm::find_byte(&buf, b'z', pos + 1), None);
                    assert_eq!(backends::singularity_asm::count_byte(&buf, b'z', 0, len), 1);
                    buf[pos] = b'a';
                }
            }
        }
        for len in 1..=65usize {
            let mut buf = vec![b'A'; len];
            for pos in [0, len / 2, len - 1] {
                for b in 0u8..=255 {
                    buf[pos] = b;
                    assert_eq!(backends::singularity_asm::find_json_escape(&buf, 0), scalar::find_json_escape(&buf, 0));
                }
                buf[pos] = b'A';
            }
        }
        let mut s: u64 = 0x51A6_E5B4_D1FF_9001;
        let mut next = || { s ^= s << 13; s ^= s >> 7; s ^= s << 17; s };
        for _ in 0..10_000 {
            let len = (next() % 300) as usize;
            let mut buf = vec![0u8; len];
            for x in &mut buf { *x = (next() & 0xff) as u8; }
            let a = (next() & 0xff) as u8;
            let from = if len == 0 { 0 } else { (next() as usize) % (len + 4) };
            let end = if len == 0 { 0 } else { (next() as usize) % (len + 4) };
            assert_eq!(backends::singularity_asm::find_byte(&buf, a, from), scalar::find_byte(&buf, a, from));
            assert_eq!(backends::singularity_asm::count_byte(&buf, a, from, end), scalar::count_byte(&buf, a, from, end));
            assert_eq!(backends::singularity_asm::find_json_escape(&buf, from), scalar::find_json_escape(&buf, from));
        }
        assert_eq!(singularity::parse_mode(None), AsmBackendMode::Auto);
        assert_eq!(singularity::parse_mode(Some("0")), AsmBackendMode::Disabled);
        assert_eq!(singularity::parse_mode(Some("rust-simd")), AsmBackendMode::RustSimd);
        assert_eq!(singularity::parse_mode(Some("singularity")), AsmBackendMode::Singularity);
        assert!(!singularity::default_uses_singularity("find_byte"));
        assert_eq!(singularity::default_uses_singularity("count_byte"), cfg!(all(not(miri), target_arch = "aarch64", unix)));
        assert_eq!(singularity::parse_mode(Some("no")), AsmBackendMode::Disabled);
        assert_eq!(singularity::parse_mode(Some("disabled")), AsmBackendMode::Disabled);
        assert!(!singularity::default_uses_singularity("find_json_escape"));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    /// Verifies Singularity `reads page` stays strictly within mapped 4 KiB pages and never faults on `PROT_NONE` guard pages.
    fn singularity_asm_guard_pages_stay_within_mapped_pages() {
        use core::ffi::{c_int, c_void};
        unsafe extern "C" {
            fn sysconf(name: c_int) -> isize;
            fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: isize) -> *mut c_void;
            fn mprotect(addr: *mut c_void, len: usize, prot: c_int) -> c_int;
            fn munmap(addr: *mut c_void, len: usize) -> c_int;
        }
        #[cfg(target_os = "macos")] const SC_PAGESIZE: c_int = 29;
        #[cfg(target_os = "linux")] const SC_PAGESIZE: c_int = 30;
        const PROT_NONE: c_int = 0x0;
        const PROT_READ: c_int = 0x1;
        const PROT_WRITE: c_int = 0x2;
        const MAP_PRIVATE: c_int = 0x02;
        #[cfg(target_os = "macos")] const MAP_ANON: c_int = 0x1000;
        #[cfg(target_os = "linux")] const MAP_ANON: c_int = 0x20;
        let page = unsafe { sysconf(SC_PAGESIZE) } as usize;
        let total = page * 3;
        let base = unsafe { mmap(core::ptr::null_mut(), total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0) };
        assert_ne!(base as isize, -1);
        assert_eq!(unsafe { mprotect(base, page, PROT_NONE) }, 0);
        assert_eq!(unsafe { mprotect(base.add(page * 2), page, PROT_NONE) }, 0);
        let rw = unsafe { core::slice::from_raw_parts_mut(base.add(page) as *mut u8, page) };
        rw.fill(b'x');
        for len in 0..=192usize {
            let mut starts = vec![0usize, page - len];
            if len <= 4096 {
                starts.push(4096 - len);
                if len < 4096 { starts.push(4095 - len); }
            }
            for start in starts {
                let slice = &mut rw[start..start + len];
                slice.fill(b'x');
                assert_eq!(backends::singularity_asm::find_byte(slice, b'"', 0), None);
                assert_eq!(backends::singularity_asm::count_byte(slice, b'"', 0, len), 0);
                assert_eq!(backends::singularity_asm::find_json_escape(slice, 0), None);
                if len > 0 {
                    slice[len - 1] = b'"';
                    assert_eq!(backends::singularity_asm::find_byte(slice, b'"', 0), Some(len - 1));
                    assert_eq!(backends::singularity_asm::count_byte(slice, b'"', 0, len), 1);
                    assert_eq!(backends::singularity_asm::find_json_escape(slice, 0), Some(len - 1));
                    slice[len - 1] = b'x';
                }
            }
        }
        assert_eq!(unsafe { munmap(base, total) }, 0);
    }

    #[test]
    fn singularity_asm_large_buffers_4k_to_40k_match_oracle() {
        for &len in &[4096usize, 16384, 20000, 40000] {
            let mut buf = vec![b'a'; len];
            for idx in (0..len).step_by(7) { buf[idx] = b','; }
            for &from in &[0usize, 1, 15, 16, 31, 63, 64, 385, len / 2, len - 65, len - 1] {
                let end = (from + (len - from) / 2).min(len);
                assert_eq!(backends::singularity_asm::count_byte(&buf, b',', from, len), scalar::count_byte(&buf, b',', from, len));
                assert_eq!(backends::singularity_asm::count_byte(&buf, b',', from, end), scalar::count_byte(&buf, b',', from, end));
                assert_eq!(backends::singularity_asm::find_byte(&buf, b'Z', from), None);
                assert_eq!(backends::singularity_asm::find_json_escape(&buf, from), None);
            }
            let hit = len - 37;
            buf[hit] = b'Z';
            assert_eq!(backends::singularity_asm::find_byte(&buf, b'Z', 5), Some(hit));
            assert_eq!(backends::singularity_asm::find_byte(&buf, b'Z', hit + 1), None);
            buf[hit] = b'"';
            assert_eq!(backends::singularity_asm::find_json_escape(&buf, 7), Some(hit));
            assert_eq!(backends::singularity_asm::find_json_escape(&buf, hit + 1), None);
        }
    }
}
