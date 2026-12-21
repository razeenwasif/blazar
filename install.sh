#!/bin/sh
# Blazar cross-machine installer (macOS arm64/x64, Linux x64/arm64).
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/razeenwasif/blazar/main/install.sh | sh
# Environment overrides:
#   BLAZAR_VERSION          Pin a version (e.g. 0.1.0 or v0.1.0; default: latest)
#   BLAZAR_INSTALL_DIR      Install directory (default: "$HOME/.local/bin")
#   BLAZAR_RELEASE_REPO     GitHub repo slug (default: "razeenwasif/blazar")
#   BLAZAR_RELEASE_BASE_URL Custom mirror / local HTTP base URL
#   BLAZAR_NO_MODIFY_PATH   Set to 1 to skip shell profile PATH updates
#   GITHUB_TOKEN            Optional token for private mirrors / higher API rate limits
set -eu

REPO="${BLAZAR_RELEASE_REPO:-razeenwasif/blazar}"
INSTALL_DIR="${BLAZAR_INSTALL_DIR:-$HOME/.local/bin}"
BASE_URL="${BLAZAR_RELEASE_BASE_URL:-}"
REQ_VERSION="${BLAZAR_VERSION:-}"
NO_MODIFY_PATH="${BLAZAR_NO_MODIFY_PATH:-0}"

say() { printf 'blazar-install: %s\n' "$*"; }
err() { printf 'blazar-install: error: %s\n' "$*" >&2; exit 1; }

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "required command not found: $1"
}

detect_target() {
  os="$(uname -s)"
  arch="$(uname -m)"

  case "$os" in
    Darwin)
      os_slug="darwin"
      # Prefer native arm64 binary even if shell is running under Rosetta 2.
      if [ "$arch" = "x86_64" ] && command -v sysctl >/dev/null 2>&1; then
        if [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || printf '0')" = "1" ]; then
          arch="arm64"
        fi
      fi
      ;;
    Linux)
      os_slug="linux"
      ;;
    *)
      err "unsupported OS: $os (use install.ps1 on Windows)"
      ;;
  esac

  case "$arch" in
    arm64|aarch64) arch_slug="arm64" ;;
    x86_64|amd64)  arch_slug="x64" ;;
    *) err "unsupported architecture: $arch" ;;
  esac

  printf '%s-%s' "$os_slug" "$arch_slug"
}

fetch() {
  url="$1"
  dest="$2"
  proto_flag="--proto =https --tlsv1.2"
  case "$url" in
    http://127.0.0.1*|http://localhost*|http://\[::1\]*)
      proto_flag="--proto =http,https"
      ;;
    http://*)
      err "refusing insecure http:// URL: $url"
      ;;
  esac

  if command -v curl >/dev/null 2>&1; then
    if [ -n "${GITHUB_TOKEN:-}" ] && [ -z "$BASE_URL" ]; then
      # shellcheck disable=SC2086
      curl -fsSL $proto_flag -H "Authorization: Bearer ${GITHUB_TOKEN}" -o "$dest" "$url"
    else
      # shellcheck disable=SC2086
      curl -fsSL $proto_flag -o "$dest" "$url"
    fi
  elif command -v wget >/dev/null 2>&1; then
    if [ -n "${GITHUB_TOKEN:-}" ] && [ -z "$BASE_URL" ]; then
      wget -q --header="Authorization: Bearer ${GITHUB_TOKEN}" -O "$dest" "$url"
    else
      wget -q -O "$dest" "$url"
    fi
  else
    err "either curl or wget is required"
  fi
}

sha256_file() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    err "either sha256sum or shasum is required to verify download integrity"
  fi
}

resolve_version() {
  if [ -n "$REQ_VERSION" ]; then
    clean="$(printf '%s' "$REQ_VERSION" | sed 's/^blazar-v//; s/^v//')"
    case "$clean" in
      *[!0-9.]*|""|*..* ) err "invalid BLAZAR_VERSION: $REQ_VERSION" ;;
    esac
    printf '%s' "$clean"
    return
  fi

  meta_file="$TMP_DIR/latest.json"
  if [ -n "$BASE_URL" ]; then
    fetch "${BASE_URL%/}/latest.json" "$meta_file"
  else
    fetch "https://api.github.com/repos/${REPO}/releases/latest" "$meta_file"
  fi

  tag="$(tr -d '\r\n' < "$meta_file" | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')"
  if [ -z "$tag" ]; then
    tag="$(tr -d '\r\n' < "$meta_file" | sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p')"
  fi
  [ -n "$tag" ] || err "could not determine latest Blazar version from release metadata"
  printf '%s' "$tag" | sed 's/^blazar-v//; s/^v//'
}

add_to_path_if_needed() {
  [ "$NO_MODIFY_PATH" = "1" ] && return 0
  case ":${PATH:-}:" in
    *":${INSTALL_DIR}:"*) return 0 ;;
  esac

  shell_name="$(basename "${SHELL:-sh}")"
  export_line="export PATH=\"${INSTALL_DIR}:\$PATH\""
  case "$shell_name" in
    zsh)  rc_file="$HOME/.zshrc" ;;
    bash)
      if [ -f "$HOME/.bashrc" ]; then rc_file="$HOME/.bashrc"; else rc_file="$HOME/.bash_profile"; fi
      ;;
    fish)
      rc_file="$HOME/.config/fish/config.fish"
      export_line="fish_add_path -g \"${INSTALL_DIR}\""
      ;;
    *)    rc_file="$HOME/.profile" ;;
  esac

  mkdir -p "$(dirname "$rc_file")"
  if [ ! -f "$rc_file" ] || ! grep -F "$INSTALL_DIR" "$rc_file" >/dev/null 2>&1; then
    printf '\n# Added by Blazar installer\n%s\n' "$export_line" >> "$rc_file"
    say "added ${INSTALL_DIR} to PATH in ${rc_file}"
  fi
  say "restart your shell or run: export PATH=\"${INSTALL_DIR}:\$PATH\""
}

need_cmd tar
TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/blazar-install.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT INT TERM

TARGET="$(detect_target)"
VERSION="$(resolve_version)"
TAG="v${VERSION}"
STEM="blazar-${VERSION}-${TARGET}"
ARCHIVE="${STEM}.tar.gz"

if [ -n "$BASE_URL" ]; then
  SUMS_URL="${BASE_URL%/}/${TAG}/SHA256SUMS"
  ARCHIVE_URL="${BASE_URL%/}/${TAG}/${ARCHIVE}"
else
  SUMS_URL="https://github.com/${REPO}/releases/download/${TAG}/SHA256SUMS"
  ARCHIVE_URL="https://github.com/${REPO}/releases/download/${TAG}/${ARCHIVE}"
fi

say "installing blazar ${VERSION} (${TARGET}) into ${INSTALL_DIR}"
fetch "$SUMS_URL" "$TMP_DIR/SHA256SUMS"
EXPECTED_SHA="$(awk -v f="$ARCHIVE" '$2 == f || $2 == "*"f {print tolower($1); exit}' "$TMP_DIR/SHA256SUMS")"
[ -n "$EXPECTED_SHA" ] || err "SHA256SUMS missing checksum entry for ${ARCHIVE}"

fetch "$ARCHIVE_URL" "$TMP_DIR/$ARCHIVE"
ACTUAL_SHA="$(sha256_file "$TMP_DIR/$ARCHIVE" | tr '[:upper:]' '[:lower:]')"
if [ "$ACTUAL_SHA" != "$EXPECTED_SHA" ]; then
  err "SHA-256 checksum mismatch for ${ARCHIVE}: expected ${EXPECTED_SHA}, got ${ACTUAL_SHA}"
fi
say "verified SHA-256 (${ACTUAL_SHA})"

mkdir -p "$TMP_DIR/extract"
tar -xzf "$TMP_DIR/$ARCHIVE" -C "$TMP_DIR/extract"

if [ -f "$TMP_DIR/extract/${STEM}/blazar" ] && [ ! -L "$TMP_DIR/extract/${STEM}/blazar" ]; then
  EXTRACTED="$TMP_DIR/extract/${STEM}/blazar"
elif [ -f "$TMP_DIR/extract/blazar" ] && [ ! -L "$TMP_DIR/extract/blazar" ]; then
  EXTRACTED="$TMP_DIR/extract/blazar"
else
  err "archive did not contain expected blazar binary"
fi

mkdir -p "$INSTALL_DIR"
STAGED="${INSTALL_DIR}/.blazar.install.$$"
cp "$EXTRACTED" "$STAGED"
chmod 0755 "$STAGED"

if ! "$STAGED" version >/dev/null 2>&1; then
  rm -f "$STAGED"
  err "installed binary failed 'blazar version' verification"
fi

mv -f "$STAGED" "${INSTALL_DIR}/blazar"
add_to_path_if_needed

INSTALLED_VER="$("${INSTALL_DIR}/blazar" version)"
say "installed: ${INSTALLED_VER}"
