//! Phase 5: Cross-machine self-updater (`blazar upgrade`).
//!
//! Zero external Cargo dependencies, `#![forbid(unsafe_code)]`, cross-platform
//! (macOS arm64/x64, Linux x64/arm64, Windows x64) with mandatory SHA-256
//! verification, archive containment checks, staged binary verification, and
//! atomic replacement.

use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::compat::BLAZAR_VERSION;
use crate::json::{self, JsonValue};
use crate::toolchain::sha256_hex;

pub const DEFAULT_RELEASE_REPO: &str = "razeenwasif/blazar";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl SemVer {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        let stripped = trimmed
            .strip_prefix("blazar-v")
            .or_else(|| trimmed.strip_prefix("blazar-"))
            .or_else(|| trimmed.strip_prefix('v'))
            .unwrap_or(trimmed);
        if stripped.is_empty()
            || stripped.contains('/')
            || stripped.contains('\\')
            || stripped.contains("..")
        {
            return Err(format!(
                "invalid version `{raw}`: expected MAJOR.MINOR.PATCH"
            ));
        }
        let parts: Vec<&str> = stripped.split('.').collect();
        if parts.len() != 3 {
            return Err(format!(
                "invalid version `{raw}`: expected MAJOR.MINOR.PATCH"
            ));
        }
        let parse_part = |s: &str| -> Result<u64, String> {
            if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                return Err(format!(
                    "invalid version `{raw}`: non-numeric component `{s}`"
                ));
            }
            s.parse::<u64>()
                .map_err(|_| format!("invalid version `{raw}`: overflow in `{s}`"))
        };
        Ok(Self {
            major: parse_part(parts[0])?,
            minor: parse_part(parts[1])?,
            patch: parse_part(parts[2])?,
        })
    }

    pub fn tag(&self) -> String {
        format!("v{self}")
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetPlatform {
    DarwinArm64,
    DarwinX64,
    LinuxX64,
    LinuxArm64,
    WindowsX64,
}

impl TargetPlatform {
    pub fn detect() -> Result<Self, String> {
        Self::from_os_arch(env::consts::OS, env::consts::ARCH)
    }

    pub fn from_os_arch(os: &str, arch: &str) -> Result<Self, String> {
        match (
            os.to_ascii_lowercase().as_str(),
            arch.to_ascii_lowercase().as_str(),
        ) {
            ("macos" | "darwin", "aarch64" | "arm64") => Ok(Self::DarwinArm64),
            ("macos" | "darwin", "x86_64" | "amd64" | "x64") => Ok(Self::DarwinX64),
            ("linux", "x86_64" | "amd64" | "x64") => Ok(Self::LinuxX64),
            ("linux", "aarch64" | "arm64") => Ok(Self::LinuxArm64),
            ("windows", "x86_64" | "amd64" | "x64") => Ok(Self::WindowsX64),
            _ => Err(format!(
                "unsupported platform `{os}/{arch}`; supported targets: darwin-arm64, darwin-x64, linux-x64, linux-arm64, windows-x64"
            )),
        }
    }

    pub fn slug(&self) -> &'static str {
        match self {
            Self::DarwinArm64 => "darwin-arm64",
            Self::DarwinX64 => "darwin-x64",
            Self::LinuxX64 => "linux-x64",
            Self::LinuxArm64 => "linux-arm64",
            Self::WindowsX64 => "windows-x64",
        }
    }

    pub fn archive_ext(&self) -> &'static str {
        match self {
            Self::WindowsX64 => "zip",
            _ => "tar.gz",
        }
    }

    pub fn binary_name(&self) -> &'static str {
        match self {
            Self::WindowsX64 => "blazar.exe",
            _ => "blazar",
        }
    }

    pub fn archive_stem(&self, ver: &SemVer) -> String {
        format!("blazar-{ver}-{}", self.slug())
    }

    pub fn archive_name(&self, ver: &SemVer) -> String {
        format!("{}.{}", self.archive_stem(ver), self.archive_ext())
    }
}

#[derive(Debug, Clone)]
pub struct UpgradeOptions {
    pub check_only: bool,
    pub force: bool,
    pub target_version: Option<String>,
    pub repo: String,
    pub base_url: Option<String>,
    pub install_dir: Option<PathBuf>,
    pub current_version: SemVer,
    pub platform: TargetPlatform,
    pub auth_token: Option<String>,
}

impl UpgradeOptions {
    pub fn from_env() -> Result<Self, String> {
        let repo = env::var("BLAZAR_RELEASE_REPO")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_RELEASE_REPO.to_string());
        let base_url = env::var("BLAZAR_RELEASE_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let install_dir = env::var("BLAZAR_INSTALL_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);
        let auth_token = env::var("GITHUB_TOKEN")
            .ok()
            .or_else(|| env::var("GH_TOKEN").ok())
            .filter(|s| !s.trim().is_empty());
        Ok(Self {
            check_only: false,
            force: false,
            target_version: None,
            repo,
            base_url,
            install_dir,
            current_version: SemVer::parse(BLAZAR_VERSION)?,
            platform: TargetPlatform::detect()?,
            auth_token,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeOutcome {
    UpToDate {
        current: SemVer,
        latest: SemVer,
    },
    UpdateAvailable {
        current: SemVer,
        latest: SemVer,
        archive: String,
    },
    Upgraded {
        from: SemVer,
        to: SemVer,
        install_path: PathBuf,
        sha256: String,
        archive: String,
    },
}

impl UpgradeOutcome {
    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::UpToDate { current, latest } => JsonValue::from_obj([
                ("status", JsonValue::from("up_to_date")),
                ("current", JsonValue::from(current.to_string())),
                ("latest", JsonValue::from(latest.to_string())),
            ]),
            Self::UpdateAvailable {
                current,
                latest,
                archive,
            } => JsonValue::from_obj([
                ("status", JsonValue::from("update_available")),
                ("current", JsonValue::from(current.to_string())),
                ("latest", JsonValue::from(latest.to_string())),
                ("archive", JsonValue::from(archive.as_str())),
            ]),
            Self::Upgraded {
                from,
                to,
                install_path,
                sha256,
                archive,
            } => JsonValue::from_obj([
                ("status", JsonValue::from("upgraded")),
                ("from", JsonValue::from(from.to_string())),
                ("to", JsonValue::from(to.to_string())),
                (
                    "install_path",
                    JsonValue::from(install_path.to_string_lossy().into_owned()),
                ),
                ("sha256", JsonValue::from(sha256.as_str())),
                ("archive", JsonValue::from(archive.as_str())),
            ]),
        }
    }
}

pub fn validate_repo_slug(repo: &str) -> Result<(), String> {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!(
            "invalid release repo `{repo}`: expected `owner/name`"
        ));
    };
    let valid_part = |p: &str| {
        !p.is_empty()
            && !p.contains("..")
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if !valid_part(owner) || !valid_part(name) {
        return Err(format!(
            "invalid release repo `{repo}`: contains disallowed characters"
        ));
    }
    Ok(())
}

pub fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    for prefix in ["127.0.0.1", "localhost", "[::1]"] {
        if let Some(after) = rest.strip_prefix(prefix)
            && (after.is_empty() || after.starts_with(':') || after.starts_with('/'))
        {
            return true;
        }
    }
    false
}

pub fn validate_base_url(url: &str) -> Result<(), String> {
    if url.is_empty() || url.bytes().any(|b| b.is_ascii_control() || b == b' ') {
        return Err(format!("invalid release base URL `{url}`"));
    }
    if url.starts_with("https://") || is_loopback_http(url) {
        return Ok(());
    }
    Err(format!(
        "refusing insecure release URL `{url}`: must use https:// (plain http:// is only allowed for localhost/127.0.0.1 testing)"
    ))
}

pub fn parse_sha256sums(contents: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (idx, raw_line) in contents.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut split = line.splitn(2, |c: char| c.is_ascii_whitespace());
        let hash_raw = split.next().unwrap_or("");
        let rest = split.next().unwrap_or("").trim_start();
        let filename = rest.strip_prefix('*').unwrap_or(rest).trim();
        if hash_raw.len() != 64 || !hash_raw.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "SHA256SUMS line {}: invalid SHA-256 digest `{hash_raw}`",
                idx + 1
            ));
        }
        if filename.is_empty()
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains("..")
        {
            return Err(format!(
                "SHA256SUMS line {}: invalid filename `{filename}`",
                idx + 1
            ));
        }
        let hash = hash_raw.to_ascii_lowercase();
        if let Some(existing) = map.insert(filename.to_string(), hash.clone())
            && existing != hash
        {
            return Err(format!(
                "SHA256SUMS line {}: conflicting duplicate checksum for `{filename}`",
                idx + 1
            ));
        }
    }
    if map.is_empty() {
        return Err("SHA256SUMS is empty".to_string());
    }
    Ok(map)
}

pub fn constant_time_eq_hex(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x.to_ascii_lowercase() ^ y.to_ascii_lowercase();
    }
    diff == 0
}

pub fn verify_archive_sha256(archive_bytes: &[u8], expected_hex: &str) -> Result<String, String> {
    if expected_hex.len() != 64 || !expected_hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid expected SHA-256 `{expected_hex}`"));
    }
    let actual = sha256_hex(archive_bytes);
    if !constant_time_eq_hex(&actual, expected_hex) {
        return Err(format!(
            "SHA-256 checksum mismatch: expected {}, got {actual}",
            expected_hex.to_ascii_lowercase()
        ));
    }
    Ok(actual)
}

pub fn is_homebrew_managed(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.contains("/Cellar/blazar/") || s.contains("/opt/homebrew/") || s.contains("/home/linuxbrew/")
}

pub fn extract_tag_from_release_json(body: &str) -> Result<String, String> {
    let parsed =
        json::parse(body).map_err(|e| format!("failed to parse release metadata JSON: {e}"))?;
    if let Some(tag) = parsed.get("tag_name").and_then(JsonValue::as_str) {
        return Ok(tag.to_string());
    }
    if let Some(ver) = parsed.get("version").and_then(JsonValue::as_str) {
        return Ok(ver.to_string());
    }
    Err("release metadata JSON missing `tag_name` / `version` field".to_string())
}

fn curl_binary() -> &'static str {
    if cfg!(windows) { "curl.exe" } else { "curl" }
}

fn http_fetch_bytes(url: &str, auth_token: Option<&str>) -> Result<Vec<u8>, String> {
    validate_base_url(url)?;
    let mut cmd = Command::new(curl_binary());
    cmd.arg("--fail")
        .arg("--silent")
        .arg("--show-error")
        .arg("--location")
        .arg("--max-time")
        .arg("120")
        .arg("--user-agent")
        .arg(format!("blazar/{BLAZAR_VERSION}"));
    if is_loopback_http(url) {
        cmd.arg("--proto").arg("=http,https");
    } else {
        cmd.arg("--proto").arg("=https").arg("--tlsv1.2");
    }
    if let Some(token) = auth_token
        && (url.starts_with("https://api.github.com/") || url.starts_with("https://github.com/"))
    {
        cmd.arg("-H").arg(format!("Authorization: Bearer {token}"));
    }
    if url.starts_with("https://api.github.com/") {
        cmd.arg("-H").arg("Accept: application/vnd.github+json");
    }
    cmd.arg(url);

    let out = cmd
        .output()
        .map_err(|e| format!("failed to invoke `{}`: {e}", curl_binary()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("download failed for `{url}`: {stderr}"));
    }
    Ok(out.stdout)
}

fn unique_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = env::temp_dir().join(format!("{prefix}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create temp dir {}: {e}", dir.display()))?;
    Ok(dir)
}

fn extract_archive_binary(
    archive_path: &Path,
    extract_dir: &Path,
    ver: &SemVer,
    platform: TargetPlatform,
) -> Result<PathBuf, String> {
    fs::create_dir_all(extract_dir).map_err(|e| {
        format!(
            "failed to create extract dir {}: {e}",
            extract_dir.display()
        )
    })?;

    match platform {
        TargetPlatform::WindowsX64 => {
            let status = if cfg!(windows) {
                Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-NonInteractive",
                        "-Command",
                        &format!(
                            "Expand-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                            archive_path.display().to_string().replace('\'', "''"),
                            extract_dir.display().to_string().replace('\'', "''"),
                        ),
                    ])
                    .status()
                    .map_err(|e| format!("failed to invoke powershell Expand-Archive: {e}"))?
            } else {
                Command::new("unzip")
                    .arg("-q")
                    .arg("-o")
                    .arg(archive_path)
                    .arg("-d")
                    .arg(extract_dir)
                    .status()
                    .map_err(|e| format!("failed to invoke unzip: {e}"))?
            };
            if !status.success() {
                return Err(format!(
                    "failed to extract zip archive {}",
                    archive_path.display()
                ));
            }
        }
        _ => {
            let status = Command::new("tar")
                .arg("-xzf")
                .arg(archive_path)
                .arg("-C")
                .arg(extract_dir)
                .status()
                .map_err(|e| format!("failed to invoke tar: {e}"))?;
            if !status.success() {
                return Err(format!(
                    "failed to extract tar.gz archive {}",
                    archive_path.display()
                ));
            }
        }
    }

    let bin = platform.binary_name();
    let candidates = [
        extract_dir.join(platform.archive_stem(ver)).join(bin),
        extract_dir.join(bin),
    ];
    let canon_root = fs::canonicalize(extract_dir)
        .map_err(|e| format!("failed to canonicalize extract dir: {e}"))?;

    for cand in candidates {
        if let Ok(meta) = fs::symlink_metadata(&cand) {
            if meta.file_type().is_symlink() {
                return Err(format!(
                    "refusing symlink binary `{}` inside release archive",
                    cand.display()
                ));
            }
            if !meta.file_type().is_file() {
                continue;
            }
            let canon = fs::canonicalize(&cand)
                .map_err(|e| format!("failed to canonicalize {}: {e}", cand.display()))?;
            if !canon.starts_with(&canon_root) {
                return Err(format!(
                    "refusing extracted binary outside staging directory: {}",
                    cand.display()
                ));
            }
            return Ok(canon);
        }
    }

    Err(format!(
        "release archive did not contain `{}/{bin}` or `{bin}`",
        platform.archive_stem(ver)
    ))
}

fn set_executable_permissions(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(path, perms)
            .map_err(|e| format!("failed to chmod 0755 {}: {e}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn verify_staged_binary(staged: &Path) -> Result<(), String> {
    let out = Command::new(staged)
        .arg("version")
        .output()
        .map_err(|e| format!("failed to execute staged binary {}: {e}", staged.display()))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "staged binary failed `blazar version` smoke check: {}",
            stderr.trim()
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    if !stdout.trim_start().starts_with("blazar ") {
        return Err(format!(
            "staged binary returned unexpected `version` output: `{}`",
            stdout.trim()
        ));
    }
    Ok(())
}

fn install_binary_atomically(extracted: &Path, install_path: &Path) -> Result<(), String> {
    let parent = install_path.parent().ok_or_else(|| {
        format!(
            "cannot determine parent directory for install path {}",
            install_path.display()
        )
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        format!(
            "failed to create install directory {}: {e}",
            parent.display()
        )
    })?;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let staged = parent.join(format!(".blazar.upgrade.{}.{nanos}", std::process::id()));
    fs::copy(extracted, &staged).map_err(|e| {
        format!(
            "failed to stage upgraded binary at {}: {e}",
            staged.display()
        )
    })?;

    if let Err(err) = set_executable_permissions(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }
    if let Err(err) = verify_staged_binary(&staged) {
        let _ = fs::remove_file(&staged);
        return Err(err);
    }

    #[cfg(windows)]
    {
        let backup = parent.join(format!(".blazar.old.{}.{nanos}", std::process::id()));
        let had_existing = install_path.exists();
        if had_existing {
            if let Err(e) = fs::rename(install_path, &backup) {
                let _ = fs::remove_file(&staged);
                return Err(format!(
                    "failed to move existing binary aside at {}: {e}",
                    install_path.display()
                ));
            }
        }
        if let Err(e) = fs::rename(&staged, install_path) {
            let _ = fs::remove_file(&staged);
            if had_existing {
                let _ = fs::rename(&backup, install_path);
            }
            return Err(format!(
                "failed to replace binary at {}: {e}",
                install_path.display()
            ));
        }
        if had_existing {
            let _ = fs::remove_file(&backup);
        }
    }

    #[cfg(not(windows))]
    {
        if let Err(e) = fs::rename(&staged, install_path) {
            let _ = fs::remove_file(&staged);
            return Err(format!(
                "failed to atomically replace {}: {e}",
                install_path.display()
            ));
        }
    }

    Ok(())
}

pub fn resolve_install_path(opts: &UpgradeOptions) -> Result<PathBuf, String> {
    if let Some(dir) = &opts.install_dir {
        return Ok(dir.join(opts.platform.binary_name()));
    }
    let exe = env::current_exe()
        .map_err(|e| format!("failed to locate current blazar executable: {e}"))?;
    let resolved = fs::canonicalize(&exe).unwrap_or(exe);
    if !opts.force && is_homebrew_managed(&resolved) {
        return Err(format!(
            "blazar at {} appears to be managed by Homebrew; run `brew upgrade blazar` instead (or pass `--force` / `--install-dir <dir>`)",
            resolved.display()
        ));
    }
    Ok(resolved)
}

pub fn execute_upgrade(opts: &UpgradeOptions) -> Result<UpgradeOutcome, String> {
    validate_repo_slug(&opts.repo)?;
    if let Some(base) = &opts.base_url {
        validate_base_url(base)?;
    }

    let (target_tag, target_ver) = if let Some(requested) = &opts.target_version {
        let parsed = SemVer::parse(requested)?;
        let tag = if requested.trim().starts_with("blazar-v") {
            requested.trim().to_string()
        } else {
            parsed.tag()
        };
        (tag, parsed)
    } else {
        let meta_url = match &opts.base_url {
            Some(base) => format!("{}/latest.json", base.trim_end_matches('/')),
            None => format!("https://api.github.com/repos/{}/releases/latest", opts.repo),
        };
        let meta_bytes = http_fetch_bytes(&meta_url, opts.auth_token.as_deref())?;
        let meta_str = String::from_utf8(meta_bytes)
            .map_err(|_| "release metadata response is not valid UTF-8".to_string())?;
        let tag = extract_tag_from_release_json(&meta_str)?;
        let parsed = SemVer::parse(&tag)?;
        (tag, parsed)
    };

    let archive = opts.platform.archive_name(&target_ver);

    if target_ver <= opts.current_version && !opts.force {
        return Ok(UpgradeOutcome::UpToDate {
            current: opts.current_version,
            latest: target_ver,
        });
    }

    if opts.check_only {
        return Ok(UpgradeOutcome::UpdateAvailable {
            current: opts.current_version,
            latest: target_ver,
            archive,
        });
    }

    let install_path = resolve_install_path(opts)?;

    let (sums_url, archive_url) = match &opts.base_url {
        Some(base) => {
            let trimmed = base.trim_end_matches('/');
            (
                format!("{trimmed}/{target_tag}/SHA256SUMS"),
                format!("{trimmed}/{target_tag}/{archive}"),
            )
        }
        None => (
            format!(
                "https://github.com/{}/releases/download/{target_tag}/SHA256SUMS",
                opts.repo
            ),
            format!(
                "https://github.com/{}/releases/download/{target_tag}/{archive}",
                opts.repo
            ),
        ),
    };

    let sums_bytes = http_fetch_bytes(&sums_url, opts.auth_token.as_deref())?;
    let sums_text =
        String::from_utf8(sums_bytes).map_err(|_| "SHA256SUMS is not valid UTF-8".to_string())?;
    let checksums = parse_sha256sums(&sums_text)?;
    let expected_sha = checksums.get(&archive).ok_or_else(|| {
        format!("SHA256SUMS for release `{target_tag}` does not contain an entry for `{archive}`")
    })?;

    let archive_bytes = http_fetch_bytes(&archive_url, opts.auth_token.as_deref())?;
    let verified_sha = verify_archive_sha256(&archive_bytes, expected_sha)?;

    let work_dir = unique_temp_dir("blazar-upgrade")?;
    let result = (|| -> Result<UpgradeOutcome, String> {
        let archive_path = work_dir.join(&archive);
        fs::write(&archive_path, &archive_bytes)
            .map_err(|e| format!("failed to write downloaded archive: {e}"))?;
        let extract_dir = work_dir.join("extract");
        let extracted_bin =
            extract_archive_binary(&archive_path, &extract_dir, &target_ver, opts.platform)?;
        install_binary_atomically(&extracted_bin, &install_path)?;
        Ok(UpgradeOutcome::Upgraded {
            from: opts.current_version,
            to: target_ver,
            install_path: install_path.clone(),
            sha256: verified_sha,
            archive,
        })
    })();
    let _ = fs::remove_dir_all(&work_dir);
    result
}
