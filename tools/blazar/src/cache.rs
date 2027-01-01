//! Unified canonical content-addressed cache keys, SHA-256 digests, and atomic artifact publishing.
//!
//! All build, test, benchmark, `blazar_simd` rlib, and incremental query fingerprints share one
//! typed [`CacheKeyBuilder`] with explicit domain separation tags and length-prefixed fields so
//! distinct fields or boundaries can never collide.

use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::toolchain::TargetSpec;

/// Explicit domain-separation tags for canonical Blazar cache & query fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CacheDomain {
    /// Compiled executable binary (`blazar build` / `blazar run`).
    BinV2,
    /// Compiled test harness binary (`blazar test --compiled`).
    TestV2,
    /// Compiled benchmark harness binary (`blazar bench`).
    BenchV2,
    /// Prebuilt `blazar_simd` rlib artifact.
    SimdRlibV2,
    /// Stable module-path symbol prefix (`blzm_<hash8>_`).
    ModulePrefixV1,
    /// Structural fingerprint of a parsed module AST/tokens.
    QueryModuleV1,
    /// Early-cutoff fingerprint of a module's exported public interface.
    QueryInterfaceV1,
    /// Early-cutoff fingerprint of a module's trait `impl` blocks only.
    QueryImplsV1,
    /// Fingerprint of a monomorphized plan.
    QueryMonoPlanV1,
    /// Fingerprint of emitted Rust 2024 source.
    QueryEmitV1,
}

impl CacheDomain {
    pub const fn as_tag(self) -> &'static str {
        match self {
            CacheDomain::BinV2 => "blazar-bin-v2",
            CacheDomain::TestV2 => "blazar-test-v2",
            CacheDomain::BenchV2 => "blazar-bench-v2",
            CacheDomain::SimdRlibV2 => "blazar-simd-rlib-v2",
            CacheDomain::ModulePrefixV1 => "blazar-mod-prefix-v1",
            CacheDomain::QueryModuleV1 => "blazar-query-mod-v1",
            CacheDomain::QueryInterfaceV1 => "blazar-query-iface-v1",
            CacheDomain::QueryImplsV1 => "blazar-query-impls-v1",
            CacheDomain::QueryMonoPlanV1 => "blazar-query-mono-v1",
            CacheDomain::QueryEmitV1 => "blazar-query-emit-v1",
        }
    }
}

/// 256-bit SHA-256 digest used across build caching and incremental query fingerprints.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Hash256(pub [u8; 32]);

impl Hash256 {
    pub fn to_hex(self) -> String {
        let mut out = String::with_capacity(64);
        for b in self.0 {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    pub fn short_hex(self, nibbles: usize) -> String {
        let full = self.to_hex();
        let n = nibbles.min(full.len());
        full[..n].to_string()
    }
}

impl fmt::Debug for Hash256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Hash256({})", self.short_hex(16))
    }
}

impl fmt::Display for Hash256 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

/// Length-prefixed, domain-separated SHA-256 key builder.
///
/// Every field writes `(label_len: u64 LE) || label || (value_len: u64 LE) || value` after the
/// domain tag, guaranteeing injectivity across arbitrary field values (including embedded newlines
/// or delimiter characters).
#[derive(Debug, Clone)]
pub struct CacheKeyBuilder {
    buf: Vec<u8>,
}

impl CacheKeyBuilder {
    pub fn new(domain: CacheDomain) -> Self {
        let mut buf = Vec::with_capacity(256);
        let tag = domain.as_tag().as_bytes();
        buf.extend_from_slice(&(tag.len() as u64).to_le_bytes());
        buf.extend_from_slice(tag);
        Self { buf }
    }

    pub fn field(&mut self, label: &str, value: &str) -> &mut Self {
        self.field_bytes(label, value.as_bytes())
    }

    pub fn field_bytes(&mut self, label: &str, value: &[u8]) -> &mut Self {
        let lb = label.as_bytes();
        self.buf.extend_from_slice(&(lb.len() as u64).to_le_bytes());
        self.buf.extend_from_slice(lb);
        self.buf
            .extend_from_slice(&(value.len() as u64).to_le_bytes());
        self.buf.extend_from_slice(value);
        self
    }

    pub fn field_bool(&mut self, label: &str, value: bool) -> &mut Self {
        self.field_bytes(label, if value { b"1" } else { b"0" })
    }

    pub fn field_u64(&mut self, label: &str, value: u64) -> &mut Self {
        self.field_bytes(label, &value.to_le_bytes())
    }

    pub fn field_hash(&mut self, label: &str, value: Hash256) -> &mut Self {
        self.field_bytes(label, &value.0)
    }

    pub fn finish(&self) -> Hash256 {
        sha256_bytes(&self.buf)
    }

    pub fn finish_hex(&self) -> String {
        self.finish().to_hex()
    }
}

/// Default on-disk build artifact cache directory (`BLAZAR_CACHE_DIR` or `$TMPDIR/blazar-build-cache-v1`).
pub fn default_cache_dir() -> PathBuf {
    if let Ok(custom) = env::var("BLAZAR_CACHE_DIR") {
        return PathBuf::from(custom);
    }
    env::temp_dir().join("blazar-build-cache-v1")
}

/// Cached `rustc -vV` version fingerprint so repeated builds/tests/benches do not respawn `rustc`.
pub fn rustc_version_fingerprint() -> &'static str {
    static FINGERPRINT: OnceLock<String> = OnceLock::new();
    FINGERPRINT.get_or_init(|| {
        Command::new("rustc")
            .arg("-vV")
            .output()
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "rustc-unknown".into())
    })
}

/// Monotonic per-process temp suffix `<pid>-<seq>` for race-free temp paths and nonces.
pub fn next_temp_suffix() -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{pid}-{seq}")
}

/// Atomically publish a fully built temp artifact to its final content-addressed cache path.
/// Never writes directly to `final_path`; tolerates concurrent publishers of the same key.
pub fn atomic_publish_file(tmp_path: &Path, final_path: &Path) -> Result<(), String> {
    match fs::rename(tmp_path, final_path) {
        Ok(()) => Ok(()),
        Err(rename_err) => {
            let _ = fs::remove_file(tmp_path);
            if final_path.is_file() {
                return Ok(());
            }
            Err(format!(
                "atomically publish `{}`: {rename_err}",
                final_path.display()
            ))
        }
    }
}

/// Atomically materialize a cached binary to a user output path (staging in destination directory).
pub fn atomic_copy_file(src: &Path, dst: &Path) -> Result<(), String> {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = dst
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("blazar_out");
    let tmp_dst = parent.join(format!(".{file_name}.tmp-{}", next_temp_suffix()));
    fs::copy(src, &tmp_dst).map_err(|e| {
        let _ = fs::remove_file(&tmp_dst);
        format!("copy binary to `{}`: {e}", dst.display())
    })?;
    if let Err(rename_err) = fs::rename(&tmp_dst, dst) {
        #[cfg(windows)]
        {
            let _ = fs::remove_file(dst);
            if fs::rename(&tmp_dst, dst).is_ok() {
                return Ok(());
            }
        }
        let _ = fs::remove_file(&tmp_dst);
        return Err(format!(
            "atomically install binary to `{}`: {rename_err}",
            dst.display()
        ));
    }
    Ok(())
}

/// Canonical SHA-256 build cache key covering every artifact-affecting codegen flag.
pub fn build_cache_key(
    release: bool,
    fast_codegen: bool,
    target: Option<&TargetSpec>,
    cranelift_active: bool,
    wrapped_source: &str,
    simd_source: Option<&str>,
) -> String {
    let triple_label = target.map(|t| t.triple.as_str()).unwrap_or("host");
    let static_crt = target.is_some_and(|t| t.static_crt);
    let strip_symbols = release && target.is_none_or(|t| t.strip_symbols);
    let mut kb = CacheKeyBuilder::new(CacheDomain::BinV2);
    kb.field_bool("release", release)
        .field_bool("fast_codegen", fast_codegen)
        .field_bool("cranelift", cranelift_active)
        .field("target", triple_label)
        .field_bool("static_crt", static_crt)
        .field_bool("strip_symbols", strip_symbols)
        .field("overflow_checks", "on")
        .field("rustc", rustc_version_fingerprint());
    if let Some(simd_src) = simd_source {
        kb.field_hash("simd_src", sha256_bytes(simd_src.as_bytes()));
    }
    kb.field("source", wrapped_source);
    kb.finish_hex()
}

/// Canonical SHA-256 cache key for compiled `blazar test` binaries.
pub fn test_cache_key(harness_source: &str, simd_source: Option<&str>) -> String {
    let mut kb = CacheKeyBuilder::new(CacheDomain::TestV2);
    kb.field("overflow_checks", "on")
        .field("rustc", rustc_version_fingerprint());
    if let Some(simd_src) = simd_source {
        kb.field_hash("simd_src", sha256_bytes(simd_src.as_bytes()));
    }
    kb.field("source", harness_source);
    kb.finish_hex()
}

/// Canonical SHA-256 cache key for compiled `blazar bench` binaries.
pub fn bench_cache_key(harness_source: &str, simd_source: Option<&str>) -> String {
    let mut kb = CacheKeyBuilder::new(CacheDomain::BenchV2);
    kb.field("overflow_checks", "on")
        .field("opt_level", "3")
        .field("rustc", rustc_version_fingerprint());
    if let Some(simd_src) = simd_source {
        kb.field_hash("simd_src", sha256_bytes(simd_src.as_bytes()));
    }
    kb.field("source", harness_source);
    kb.finish_hex()
}

/// Canonical SHA-256 cache key for the prebuilt `blazar_simd` rlib artifact.
pub fn simd_rlib_cache_key(target: Option<&TargetSpec>, release: bool, simd_source: &str) -> String {
    let triple_label = target.map(|t| t.triple.as_str()).unwrap_or("host");
    let static_crt = target.is_some_and(|t| t.static_crt);
    let mut kb = CacheKeyBuilder::new(CacheDomain::SimdRlibV2);
    kb.field_bool("release", release)
        .field("target", triple_label)
        .field_bool("static_crt", static_crt)
        .field("overflow_checks", "on")
        .field("rustc", rustc_version_fingerprint())
        .field("source", simd_source);
    kb.finish_hex()
}

/// Zero-dependency FIPS 180-4 SHA-256 digest returning raw 32-byte [`Hash256`].
pub fn sha256_bytes(input: &[u8]) -> Hash256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (input.len() as u64).wrapping_mul(8);
    let mut msg = input.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (idx, word) in h.into_iter().enumerate() {
        out[idx * 4..idx * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    Hash256(out)
}

/// Zero-dependency FIPS 180-4 SHA-256 hex digest for content-addressed build caching.
pub fn sha256_hex(input: &[u8]) -> String {
    sha256_bytes(input).to_hex()
}
