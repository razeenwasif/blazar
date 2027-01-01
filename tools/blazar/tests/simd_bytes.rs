use std::fs;
use std::process::Command;

#[test]
fn simd_bytes_emits_safe_code_and_matches_interpreter_and_compiled() {
    let src = r#"
fn next_u64(state: u64) -> u64 {
    let mut z: u64 = state.wrapping_add(11400714819323198485);
    z = (z ^ (z >> 30)).wrapping_mul(13787848793156543929);
    z = (z ^ (z >> 27)).wrapping_mul(10723151780598845931);
    return z ^ (z >> 31);
}

fn scalar_find(b: Bytes, needle: u64, from: u64) -> Option<u64> {
    if needle > 255 {
        return None;
    }
    let mut i: u64 = from;
    while i < b.len() {
        if b.get_byte(i).unwrap_or(999) == needle {
            return Some(i);
        }
        i += 1;
    }
    return None;
}

fn scalar_find2(b: Bytes, a: u64, c: u64, from: u64) -> Option<u64> {
    let mut i: u64 = from;
    while i < b.len() {
        let x: u64 = b.get_byte(i).unwrap_or(999);
        if x == a || x == c {
            return Some(i);
        }
        i += 1;
    }
    return None;
}

fn scalar_rfind(b: Bytes, needle: u64, start: u64, end: u64) -> Option<u64> {
    if needle > 255 {
        return None;
    }
    let mut hi: u64 = end;
    if hi > b.len() {
        hi = b.len();
    }
    while hi > start {
        hi -= 1;
        if b.get_byte(hi).unwrap_or(999) == needle {
            return Some(hi);
        }
    }
    return None;
}

fn scalar_count(b: Bytes, needle: u64, start: u64, end: u64) -> u64 {
    if needle > 255 {
        return 0;
    }
    let mut hi: u64 = end;
    if hi > b.len() {
        hi = b.len();
    }
    let mut i: u64 = start;
    let mut total: u64 = 0;
    while i < hi {
        if b.get_byte(i).unwrap_or(999) == needle {
            total += 1;
        }
        i += 1;
    }
    return total;
}

pub fn check_all() -> u64 {
    // Edge cases: empty, out-of-range byte > 255, out-of-range offsets, start > end.
    let empty: Bytes = Bytes::new();
    assert(empty.find_byte(10, 0).is_none());
    assert(empty.find_byte2(65, 97, 0).is_none());
    assert(empty.rfind_byte(10, 0, 0).is_none());
    assert_eq(empty.count_byte(10, 0, 0), 0);

    let sample: Bytes = "Alpha\nBeta\nGamma\n".as_bytes();
    assert_eq(sample.find_byte(10, 0).unwrap_or(999), 5);
    assert_eq(sample.find_byte(10, 6).unwrap_or(999), 10);
    assert(sample.find_byte(256, 0).is_none());
    assert(sample.find_byte(10, 999).is_none());
    assert_eq(sample.find_byte2(97, 65, 0).unwrap_or(999), 0);
    assert_eq(sample.find_byte2(97, 65, 1).unwrap_or(999), 4);
    assert_eq(sample.find_byte2(300, 71, 0).unwrap_or(999), 11);
    assert(sample.find_byte2(300, 400, 0).is_none());
    assert_eq(sample.rfind_byte(10, 0, sample.len()).unwrap_or(999), 16);
    assert_eq(sample.rfind_byte(10, 0, 16).unwrap_or(999), 10);
    assert_eq(sample.rfind_byte(10, 6, 10).is_none(), true);
    assert_eq(sample.count_byte(10, 0, sample.len()), 3);
    assert_eq(sample.count_byte(10, 0, 1000), 3);
    assert_eq(sample.count_byte(10, 12, 5), 0);
    assert_eq(sample.count_byte(256, 0, sample.len()), 0);

    // Randomized differential across lengths crossing 16B and 64B NEON/SSE2 boundaries.
    let mut seed: u64 = 42;
    let mut checksum: u64 = 0;
    let mut trial: u64 = 0;
    while trial < 80 {
        seed = next_u64(seed);
        let len: u64 = seed % 220;
        let mut buf: Bytes = Bytes::with_capacity(len);
        let mut k: u64 = 0;
        while k < len {
            seed = next_u64(seed);
            buf.push_byte(seed % 12);
            k += 1;
        }
        seed = next_u64(seed);
        let a: u64 = seed % 14;
        seed = next_u64(seed);
        let c: u64 = seed % 14;
        seed = next_u64(seed);
        let from: u64 = seed % (len + 4);
        seed = next_u64(seed);
        let s: u64 = seed % (len + 4);
        seed = next_u64(seed);
        let e: u64 = seed % (len + 4);

        let f1: u64 = buf.find_byte(a, from).unwrap_or(999999);
        let mut sf1: u64 = 999999;
        if a <= 255 {
            let mut j: u64 = from;
            while j < buf.len() {
                if buf.get_byte(j).unwrap_or(999) == a {
                    sf1 = j;
                    break;
                }
                j += 1;
            }
        }
        assert_eq(f1, sf1);

        let f2: u64 = buf.find_byte2(a, c, from).unwrap_or(999999);
        let mut sf2: u64 = 999999;
        let mut j2: u64 = from;
        while j2 < buf.len() {
            let x: u64 = buf.get_byte(j2).unwrap_or(999);
            if x == a || x == c {
                sf2 = j2;
                break;
            }
            j2 += 1;
        }
        assert_eq(f2, sf2);

        let rf: u64 = buf.rfind_byte(a, s, e).unwrap_or(999999);
        let mut srf: u64 = 999999;
        if a <= 255 {
            let mut hi: u64 = e;
            if hi > buf.len() {
                hi = buf.len();
            }
            while hi > s {
                hi -= 1;
                if buf.get_byte(hi).unwrap_or(999) == a {
                    srf = hi;
                    break;
                }
            }
        }
        assert_eq(rf, srf);

        let cnt: u64 = buf.count_byte(a, s, e);
        let scnt: u64 = scalar_count(buf, a, s, e);
        assert_eq(cnt, scnt);

        checksum = checksum.wrapping_add(f1).wrapping_add(f2).wrapping_add(rf).wrapping_add(cnt);
        trial += 1;
    }
    return checksum;
}

pub fn main() {
    let cs: u64 = check_all();
    assert(cs > 0);
}

test "simd bytes parity" {
    let cs: u64 = check_all();
    assert(cs > 0);
}
"#;

    let emitted = blazar::compile(src).expect("compile");
    assert!(
        emitted.starts_with("#![forbid(unsafe_code)]"),
        "emitted code must preserve #![forbid(unsafe_code)]"
    );
    assert!(
        !emitted.contains("unsafe {"),
        "emitted code must not contain unsafe blocks"
    );
    assert!(emitted.contains("::blazar_simd::find_byte_u64"));
    assert!(emitted.contains("::blazar_simd::find_byte2_u64"));
    assert!(emitted.contains("::blazar_simd::rfind_byte_u64"));
    assert!(emitted.contains("::blazar_simd::count_byte_u64"));

    let dir = std::env::temp_dir().join(format!("blazar_simd_test_{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("simd.blz");
    fs::write(&path, src).expect("write test blz");

    let fast = blazar::toolchain::run_tests(&path, true, None).expect("interp tests");
    assert_eq!(fast.len(), 1);
    assert!(fast[0].passed, "interp failed: {:?}", fast[0].error);

    let compiled = blazar::toolchain::run_tests(&path, false, None).expect("compiled tests");
    assert_eq!(compiled.len(), 1);
    assert!(compiled[0].passed, "compiled failed: {:?}", compiled[0].error);

    // Also verify release + thin LTO binary compiles and executes cleanly with blazar_simd.
    let bin = dir.join("simd_release_bin");
    let report = blazar::toolchain::build_binary(&blazar::toolchain::BuildOptions {
        input: path.clone(),
        output: Some(bin.clone()),
        target: None,
        release: true,
        fast_codegen: false,
        cache_dir: Some(dir.join("cache")),
    })
    .expect("release build with blazar_simd");
    let status = Command::new(&report.output_path)
        .status()
        .expect("run release binary");
    assert!(status.success(), "release binary exited with {status}");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn simd_bytes_rejects_bad_arity_or_types() {
    let bad = r#"
pub fn bad(b: Bytes) -> u64 {
    return b.count_byte(10, 0);
}
"#;
    assert!(blazar::compile(bad).is_err());

    let bad_ty = r#"
pub fn bad(b: Bytes) -> Option<u64> {
    return b.find_byte("a", 0);
}
"#;
    assert!(blazar::compile(bad_ty).is_err());
}
