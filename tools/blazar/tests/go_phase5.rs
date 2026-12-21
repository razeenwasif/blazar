//! Phase 5 tests: cross-machine distribution (`blazar upgrade`, SemVer,
//! SHA256SUMS verification, HTTPS enforcement, atomic swap, and rollback).

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blazar::toolchain::sha256_hex;
use blazar::upgrade::{
    DEFAULT_RELEASE_REPO, SemVer, TargetPlatform, UpgradeOptions, UpgradeOutcome, execute_upgrade,
    extract_tag_from_release_json, is_homebrew_managed, is_loopback_http, parse_sha256sums,
    validate_base_url, validate_repo_slug, verify_archive_sha256,
};

fn unique_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "blazar-p5-test-{name}-{}-{nanos}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn semver_parsing_and_ordering() {
    assert_eq!(
        SemVer::parse("0.1.0").unwrap(),
        SemVer {
            major: 0,
            minor: 1,
            patch: 0
        }
    );
    assert_eq!(
        SemVer::parse("v0.2.3").unwrap(),
        SemVer {
            major: 0,
            minor: 2,
            patch: 3
        }
    );
    assert_eq!(
        SemVer::parse("blazar-v1.10.2").unwrap(),
        SemVer {
            major: 1,
            minor: 10,
            patch: 2
        }
    );
    assert!(SemVer::parse("0.2.0").unwrap() > SemVer::parse("0.1.9").unwrap());
    assert!(SemVer::parse("1.0.0").unwrap() > SemVer::parse("0.99.99").unwrap());

    for bad in [
        "",
        "0.1",
        "v0.1.0-beta",
        "../0.1.0",
        "0.1.x",
        "a.b.c",
        "0.1.0/foo",
    ] {
        assert!(
            SemVer::parse(bad).is_err(),
            "expected `{bad}` to be rejected"
        );
    }
}

#[test]
fn platform_mapping_covers_all_five_targets() {
    let ver = SemVer::parse("0.1.0").unwrap();
    let cases = [
        (
            "macos",
            "aarch64",
            "blazar-0.1.0-darwin-arm64.tar.gz",
            "blazar",
        ),
        (
            "macos",
            "x86_64",
            "blazar-0.1.0-darwin-x64.tar.gz",
            "blazar",
        ),
        ("linux", "x86_64", "blazar-0.1.0-linux-x64.tar.gz", "blazar"),
        (
            "linux",
            "aarch64",
            "blazar-0.1.0-linux-arm64.tar.gz",
            "blazar",
        ),
        (
            "windows",
            "x86_64",
            "blazar-0.1.0-windows-x64.zip",
            "blazar.exe",
        ),
    ];
    for (os, arch, archive, bin) in cases {
        let p = TargetPlatform::from_os_arch(os, arch).unwrap();
        assert_eq!(p.archive_name(&ver), archive);
        assert_eq!(p.binary_name(), bin);
    }
    assert!(TargetPlatform::from_os_arch("plan9", "mips").is_err());
}

#[test]
fn repo_and_url_security_validation() {
    assert_eq!(DEFAULT_RELEASE_REPO, "razeenwasif/blazar");
    assert!(validate_repo_slug("razeenwasif/blazar").is_ok());
    assert!(validate_repo_slug("org_1/my-repo.rs").is_ok());
    for bad in [
        "",
        "onlyone",
        "a/b/c",
        "../evil",
        "owner/repo;rm",
        "owner/repo name",
    ] {
        assert!(validate_repo_slug(bad).is_err(), "repo `{bad}` should fail");
    }

    assert!(validate_base_url("https://github.com/razeenwasif/blazar").is_ok());
    assert!(validate_base_url("http://127.0.0.1:8080/releases").is_ok());
    assert!(validate_base_url("http://localhost:9000").is_ok());
    assert!(is_loopback_http("http://[::1]:1234/test"));

    for bad in [
        "http://github.com/razeenwasif/blazar",
        "http://localhost.evil.com/x",
        "http://127.0.0.1.evil.com/x",
        "file:///etc/passwd",
        "ftp://example.com/a",
        "https://example.com/has space",
    ] {
        assert!(validate_base_url(bad).is_err(), "url `{bad}` should fail");
    }
}

#[test]
fn sha256sums_and_verification() {
    let payload = b"hello blazar release archive";
    let digest = sha256_hex(payload);
    let sums = format!(
        "# Blazar v0.1.0 checksums\n{digest}  blazar-0.1.0-darwin-arm64.tar.gz\n{} *blazar-0.1.0-linux-x64.tar.gz\n",
        digest.to_ascii_uppercase()
    );
    let parsed = parse_sha256sums(&sums).unwrap();
    assert_eq!(
        parsed.get("blazar-0.1.0-darwin-arm64.tar.gz").unwrap(),
        &digest
    );
    assert_eq!(
        parsed.get("blazar-0.1.0-linux-x64.tar.gz").unwrap(),
        &digest
    );

    assert_eq!(verify_archive_sha256(payload, &digest).unwrap(), digest);
    assert!(verify_archive_sha256(b"tampered", &digest).is_err());

    assert!(parse_sha256sums("").is_err());
    assert!(parse_sha256sums("not-a-hash  file.tar.gz").is_err());
    assert!(parse_sha256sums(&format!("{digest}  ../escape.tar.gz")).is_err());
    assert!(
        parse_sha256sums(&format!(
            "{digest}  same.tar.gz\n0000000000000000000000000000000000000000000000000000000000000000  same.tar.gz\n"
        ))
        .is_err()
    );
}

#[test]
fn homebrew_detection_and_release_json() {
    assert!(is_homebrew_managed(Path::new(
        "/opt/homebrew/Cellar/blazar/0.1.0/bin/blazar"
    )));
    assert!(is_homebrew_managed(Path::new("/opt/homebrew/bin/blazar")));
    assert!(is_homebrew_managed(Path::new(
        "/home/linuxbrew/.linuxbrew/bin/blazar"
    )));
    assert!(!is_homebrew_managed(Path::new(
        "/Users/dev/.local/bin/blazar"
    )));

    assert_eq!(
        extract_tag_from_release_json(r#"{"tag_name":"v0.2.0","draft":false}"#).unwrap(),
        "v0.2.0"
    );
    assert_eq!(
        extract_tag_from_release_json(r#"{"version":"0.3.1"}"#).unwrap(),
        "0.3.1"
    );
    assert!(extract_tag_from_release_json(r#"{"other":1}"#).is_err());
}

#[cfg(unix)]
mod unix_e2e {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct LocalReleaseServer {
        base_url: String,
        stop: Arc<AtomicBool>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl LocalReleaseServer {
        fn start(routes: BTreeMap<String, Vec<u8>>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
            let addr = listener.local_addr().unwrap();
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop);

            let handle = thread::spawn(move || {
                while !stop_bg.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                            let mut buf = [0u8; 4096];
                            let n = stream.read(&mut buf).unwrap_or(0);
                            let req = String::from_utf8_lossy(&buf[..n]);
                            let path = req
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .unwrap_or("/");
                            if let Some(body) = routes.get(path) {
                                let header = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(body);
                            } else {
                                let msg = b"not found";
                                let header = format!(
                                    "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    msg.len()
                                );
                                let _ = stream.write_all(header.as_bytes());
                                let _ = stream.write_all(msg);
                            }
                            let _ = stream.flush();
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });

            Self {
                base_url: format!("http://{addr}"),
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for LocalReleaseServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn make_tar_gz(dir: &Path, stem: &str, script_body: &str) -> Vec<u8> {
        let pkg_dir = dir.join(stem);
        fs::create_dir_all(&pkg_dir).unwrap();
        let bin = pkg_dir.join("blazar");
        fs::write(&bin, script_body).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let archive_path = dir.join(format!("{stem}.tar.gz"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(dir)
            .arg(stem)
            .status()
            .expect("invoke tar");
        assert!(status.success(), "tar -czf failed");
        fs::read(&archive_path).unwrap()
    }

    #[test]
    fn end_to_end_upgrade_check_install_and_tamper_rejection() {
        let platform = TargetPlatform::detect().unwrap();
        let target_ver = SemVer::parse("0.2.0").unwrap();
        let stem = platform.archive_stem(&target_ver);
        let archive_name = platform.archive_name(&target_ver);

        let work = unique_dir("e2e");
        let good_archive = make_tar_gz(
            &work.join("good"),
            &stem,
            "#!/bin/sh\necho \"blazar 0.2.0 (edition 2026, compat >= 0.1, test/test)\"\n",
        );
        let good_sha = sha256_hex(&good_archive);

        let mut routes = BTreeMap::new();
        routes.insert(
            "/latest.json".to_string(),
            br#"{"tag_name":"v0.2.0"}"#.to_vec(),
        );
        routes.insert(
            "/v0.2.0/SHA256SUMS".to_string(),
            format!("{good_sha}  {archive_name}\n").into_bytes(),
        );
        routes.insert(format!("/v0.2.0/{archive_name}"), good_archive.clone());

        let v_tamper = SemVer::parse("0.2.1").unwrap();
        let tamper_name = platform.archive_name(&v_tamper);
        routes.insert(
            "/v0.2.1/SHA256SUMS".to_string(),
            format!(
                "0000000000000000000000000000000000000000000000000000000000000000  {tamper_name}\n"
            )
            .into_bytes(),
        );
        routes.insert(format!("/v0.2.1/{tamper_name}"), good_archive);

        let v_broken = SemVer::parse("0.2.2").unwrap();
        let broken_name = platform.archive_name(&v_broken);
        let broken_arc = make_tar_gz(
            &work.join("broken022"),
            &platform.archive_stem(&v_broken),
            "#!/bin/sh\nexit 42\n",
        );
        routes.insert(
            "/v0.2.2/SHA256SUMS".to_string(),
            format!("{}  {broken_name}\n", sha256_hex(&broken_arc)).into_bytes(),
        );
        routes.insert(format!("/v0.2.2/{broken_name}"), broken_arc);

        let server = LocalReleaseServer::start(routes);
        let install_dir = work.join("install-bin");

        let check_opts = UpgradeOptions {
            check_only: true,
            force: false,
            target_version: None,
            repo: DEFAULT_RELEASE_REPO.to_string(),
            base_url: Some(server.base_url.clone()),
            install_dir: Some(install_dir.clone()),
            current_version: SemVer::parse("0.1.0").unwrap(),
            platform,
            auth_token: None,
        };
        let outcome = execute_upgrade(&check_opts).unwrap();
        assert_eq!(
            outcome,
            UpgradeOutcome::UpdateAvailable {
                current: SemVer::parse("0.1.0").unwrap(),
                latest: target_ver,
                archive: archive_name.clone(),
            }
        );
        assert!(!install_dir.exists());

        let mut upgrade_opts = check_opts.clone();
        upgrade_opts.check_only = false;
        let upgraded = execute_upgrade(&upgrade_opts).unwrap();
        match upgraded {
            UpgradeOutcome::Upgraded {
                from,
                to,
                install_path,
                sha256,
                ..
            } => {
                assert_eq!(from, SemVer::parse("0.1.0").unwrap());
                assert_eq!(to, target_ver);
                assert_eq!(sha256, good_sha);
                let out = Command::new(&install_path).arg("version").output().unwrap();
                assert!(out.status.success());
                assert!(String::from_utf8_lossy(&out.stdout).contains("blazar 0.2.0"));
            }
            other => panic!("expected Upgraded, got {other:?}"),
        }

        let mut same_opts = upgrade_opts.clone();
        same_opts.current_version = target_ver;
        assert_eq!(
            execute_upgrade(&same_opts).unwrap(),
            UpgradeOutcome::UpToDate {
                current: target_ver,
                latest: target_ver,
            }
        );

        let mut tampered_opts = upgrade_opts.clone();
        tampered_opts.target_version = Some("0.2.1".to_string());
        let err = execute_upgrade(&tampered_opts).unwrap_err();
        assert!(err.contains("SHA-256 checksum mismatch"), "err: {err}");
        let installed_bin = install_dir.join("blazar");
        let after_tamper = Command::new(&installed_bin)
            .arg("version")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&after_tamper.stdout).contains("blazar 0.2.0"));

        let mut broken_opts = upgrade_opts.clone();
        broken_opts.target_version = Some("0.2.2".to_string());
        let err = execute_upgrade(&broken_opts).unwrap_err();
        assert!(err.contains("smoke check"), "err: {err}");
        let after_broken = Command::new(&installed_bin)
            .arg("version")
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&after_broken.stdout).contains("blazar 0.2.0"));

        let bin = env!("CARGO_BIN_EXE_blazar");
        let cli_out = Command::new(bin)
            .args([
                "upgrade",
                "--check",
                "--base-url",
                &server.base_url,
                "--json",
            ])
            .output()
            .expect("run blazar upgrade --check");
        assert!(
            cli_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&cli_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&cli_out.stdout);
        assert!(
            stdout.contains("\"status\":\"update_available\""),
            "stdout: {stdout}"
        );
        assert!(stdout.contains("\"latest\":\"0.2.0\""), "stdout: {stdout}");

        let _ = fs::remove_dir_all(&work);
    }
}
