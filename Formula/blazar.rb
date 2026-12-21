class Blazar < Formula
  desc "Safe, fast, Go-inspired compiled language targeting zero-unsafe Rust 2024"
  homepage "https://github.com/razeenwasif/blazar"
  version "0.1.0"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-darwin-arm64.tar.gz"
      sha256 "4c33567d5767a1368e1df9d4a1fec0071b9f1e8c3c0e63a759ad6cf5700a2c4e"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-darwin-x64.tar.gz"
      sha256 "9060291dd1c44479b90751f6a014b8b0b3aa93dbb51886295ffaf8a4625bd225"
    end
  end

  on_linux do
    on_arm do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-linux-arm64.tar.gz"
      sha256 "0fe03f330ff995f16e9d5fe56c65f50e8f66a04aa05853edd90db68c641b8ab2"
    end
    on_intel do
      url "https://github.com/razeenwasif/blazar/releases/download/v0.1.0/blazar-0.1.0-linux-x64.tar.gz"
      sha256 "716a367186779cb0d42e2beb6f2983dc303cc17980ee340fc2bf3b986b11b12c"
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
