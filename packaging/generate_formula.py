#!/usr/bin/env python3
"""Generate Homebrew Formula/blazar.rb from a release SHA256SUMS file."""

from __future__ import annotations

import argparse
import re
from pathlib import Path

REQUIRED_TARGETS = (
    "darwin-arm64",
    "darwin-x64",
    "linux-arm64",
    "linux-x64",
)


def parse_sha256sums(text: str) -> dict[str, str]:
    sums: dict[str, str] = {}
    for idx, raw in enumerate(text.splitlines(), start=1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        match = re.match(r"^([0-9a-fA-F]{64})\s+\*?([^\s/\\]+)$", line)
        if not match:
            raise ValueError(f"SHA256SUMS line {idx}: invalid format: {line!r}")
        digest, filename = match.group(1).lower(), match.group(2)
        if filename in sums and sums[filename] != digest:
            raise ValueError(f"SHA256SUMS line {idx}: conflicting digest for {filename}")
        sums[filename] = digest
    return sums


def render_formula(version: str, repo: str, sums: dict[str, str]) -> str:
    clean_ver = version.lstrip("v")
    if not re.match(r"^\d+\.\d+\.\d+$", clean_ver):
        raise ValueError(f"invalid version {version!r}: expected X.Y.Z")

    tag = f"v{clean_ver}"
    digests: dict[str, str] = {}
    for target in REQUIRED_TARGETS:
        filename = f"blazar-{clean_ver}-{target}.tar.gz"
        if filename not in sums:
            raise ValueError(f"SHA256SUMS missing required Homebrew artifact: {filename}")
        digests[target] = sums[filename]

    base = f"https://github.com/{repo}/releases/download/{tag}"
    return f'''class Blazar < Formula
  desc "Safe, fast, Go-inspired compiled language targeting zero-unsafe Rust 2024"
  homepage "https://github.com/{repo}"
  version "{clean_ver}"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "{base}/blazar-{clean_ver}-darwin-arm64.tar.gz"
      sha256 "{digests["darwin-arm64"]}"
    end
    on_intel do
      url "{base}/blazar-{clean_ver}-darwin-x64.tar.gz"
      sha256 "{digests["darwin-x64"]}"
    end
  end

  on_linux do
    on_arm do
      url "{base}/blazar-{clean_ver}-linux-arm64.tar.gz"
      sha256 "{digests["linux-arm64"]}"
    end
    on_intel do
      url "{base}/blazar-{clean_ver}-linux-x64.tar.gz"
      sha256 "{digests["linux-x64"]}"
    end
  end

  def install
    bin.install "blazar"
  end

  test do
    assert_match "blazar #{{version}}", shell_output("#{{bin}}/blazar version")
    (testpath/"hello.blz").write <<~EOS
      fn main() {{
          println("hello from homebrew");
      }}
    EOS
    assert_match "hello from homebrew", shell_output("#{{bin}}/blazar run --fast hello.blz")
  end
end
'''


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--version", required=True, help="Release version (e.g. 0.1.0)")
    parser.add_argument("--repo", default="razeenwasif/blazar", help="GitHub owner/repo")
    parser.add_argument("--checksums", required=True, type=Path, help="Path to SHA256SUMS")
    parser.add_argument("--out", required=True, type=Path, help="Output Formula/blazar.rb path")
    args = parser.parse_args()

    sums = parse_sha256sums(args.checksums.read_text(encoding="utf-8"))
    rendered = render_formula(args.version, args.repo, sums)
    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(rendered, encoding="utf-8")


if __name__ == "__main__":
    main()
