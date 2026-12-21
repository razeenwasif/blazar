#![forbid(unsafe_code)]
//! Frozen Blazar v0.1 Backward-Compatibility Golden Corpus.

use std::path::PathBuf;
use std::process::Command;

fn blazar_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_blazar"))
}

const FROZEN_V0_1: &[(&str, &str, &str)] = &[
    (
        "01_core_generics_adt.blz",
        "3c254b1fc70ffeb6333993babc48e9151a2a2b85cffab2a2a28fe1e42ee99c72",
        "42",
    ),
    (
        "02_sync_concurrency.blz",
        "e21b79804d40a8475d2b80fe6cfd8fd6d2376dece73cd3c8c8dd02ee77bacea9",
        "42",
    ),
    (
        "03_stdlib_core.blz",
        "590dafbb0b58a3e33948328614e6ad59379e1b1fdd1daf1fec38d76da9cd5abc",
        "1",
    ),
    (
        "04_contextual_compat.blz",
        "9fd093bc9dd8f8b889aaba601e67b3cf2bb156de4d89e6deb58e29000a593fb8",
        "42",
    ),
    (
        "05_native_tests_tuples.blz",
        "0af746969567f55065f423abc49c3528b8009064cea8c64698bdb77610bda508",
        "42",
    ),
];

#[test]
fn frozen_v0_1_golden_corpus_hashes_and_differential_behavior_hold() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/compat_v0_1");
    for &(file, expected_sha, expected_stdout) in FROZEN_V0_1 {
        let path = dir.join(file);
        let raw = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("missing {file}: {e}"));
        let normalized = raw.replace("\r\n", "\n");
        let actual_sha = blazar::toolchain::sha256_hex(normalized.as_bytes());
        assert_eq!(
            actual_sha, expected_sha,
            "FROZEN COMPAT VIOLATION: `{file}` was modified"
        );

        for mode in ["--fast", "--compiled"] {
            let out = Command::new(blazar_bin())
                .args(["run", mode])
                .arg(&path)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "`{file}` failed in {mode}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&out.stdout).trim(),
                expected_stdout,
                "`{file}` {mode} drifted"
            );
        }
    }

    let tpath = dir.join("05_native_tests_tuples.blz");
    for mode in ["--fast", "--compiled"] {
        let out = Command::new(blazar_bin())
            .args(["test", mode])
            .arg(&tpath)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "mode {mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains("PASS (1/1 passed"));
    }
}
