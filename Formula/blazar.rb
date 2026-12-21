class Blazar < Formula
  desc "Safe, fast, Go-inspired compiled language targeting zero-unsafe Rust 2024"
  homepage "https://github.com/razeenwasif/blazar"
  version "0.1.0"
  license "Apache-2.0"

  # Auto-updated by .github/workflows/release.yml with real SHA256SUMS digests on tag release.
  on_macos do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-darwin-arm64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-darwin-x64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-linux-arm64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-linux-x64.tar.gz"
      sha256 "0000000000000000000000000000000000000000000000000000000000000000"
    end
  end

  def install
    bin.install "blazar"
  end

  test do
    assert_match "blazar #{version}", shell_output("#{bin}/blazar version")
    (testpath/"hello.blz").write <<~EOS
      fn main() {
          println("hello from homebrew");
      }
    EOS
    assert_match "hello from homebrew", shell_output("#{bin}/blazar run --fast hello.blz")
  end
end
