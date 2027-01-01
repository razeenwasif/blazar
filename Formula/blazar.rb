class Blazar < Formula
  desc "Safe, fast, Go-inspired compiled language targeting zero-unsafe Rust 2024"
  homepage "https://github.com/razeenwasif/blazar"
  version "0.2.0"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.2.0/blazar-0.2.0-darwin-arm64.tar.gz"
      sha256 "e1af977da54b5918c59fa8a679c9ed59840af7a86e34b3a8f63f3eb29d3e6aea"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.2.0/blazar-0.2.0-darwin-x64.tar.gz"
      sha256 "dd09a3312563cb53610509b95bcef5584c3a87f274c6c4f49acbbb4e4939fb7c"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.2.0/blazar-0.2.0-linux-arm64.tar.gz"
      sha256 "44b07d11e40b43c712d2c71347cdc8fbc59166cc047aafd8e8650fe5e1edea36"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.2.0/blazar-0.2.0-linux-x64.tar.gz"
      sha256 "a8fa6724867c8a1c1482760fda11a10e6074a77b1b7aeca64f563ca5e02eeddd"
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
