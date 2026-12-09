class Purr < Formula
  desc "Fast, single-binary terminal UI for viewing and searching Android logcat"
  homepage "https://github.com/google/purr"
  url "https://github.com/google/purr/archive/refs/tags/v3.0.0.tar.gz"
  sha256 "REPLACE_WITH_RELEASE_TARBALL_SHA256"
  license "Apache-2.0"
  head "https://github.com/google/purr.git", branch: "main"

  depends_on "rust" => :build

  def install
    system "cargo", "install", *std_cargo_args
  end

  def caveats
    <<~EOS
      `purr` has no runtime dependencies for offline log files (`purr -f logcat.txt`)
      or piped input (`adb logcat | purr`).

      For live Android device streaming, ensure `adb` is installed on your PATH:
        brew install --cask android-platform-tools
    EOS
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/purr --version")
  end
end
