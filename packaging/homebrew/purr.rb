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
      or piped input (`adb logcat -d | purr` or live `adb logcat | purr`).

      For live Android device streaming, ensure `adb` is installed on your PATH:
        macOS: brew install --cask android-platform-tools
        Linux: sudo apt install adb (or your distribution's package manager)
    EOS
  end

  test do
    assert_match "purr #{version}", shell_output("#{bin}/purr -v")
    assert_match "os/arch:", shell_output("#{bin}/purr -V")

    sample = testpath/"sample.log"
    sample.write <<~EOS
      01-01 12:00:00.000  1000  1001 I TestTag : Hello from Homebrew test
    EOS

    require "io/console"
    require "pty"
    require "timeout"

    child_pid = nil
    begin
      Timeout.timeout(5) do
        PTY.spawn("#{bin}/purr", "-f", sample.to_s) do |r, w, pid|
          child_pid = pid
          w.winsize = [24, 80]

          # Wait briefly for initial TUI output, then send Esc and drain until clean exit.
          output = +""
          deadline = Time.now + 2.0
          while Time.now < deadline
            if IO.select([r], nil, nil, 0.05)
              begin
                output << r.read_nonblock(4096)
                break if output.include?("TestTag") || output.bytesize >= 64
              rescue IO::WaitReadable, Errno::EIO, EOFError
                break
              end
            end
          end

          w.write("\e")
          loop do
            break unless IO.select([r], nil, nil, 0.1)

            begin
              r.read_nonblock(4096)
            rescue IO::WaitReadable
              next
            rescue Errno::EIO, EOFError
              break
            end
          end

          _, status = Process.wait2(pid)
          child_pid = nil
          assert_equal 0, status.exitstatus
        end
      end
    ensure
      if child_pid
        begin
          Process.kill("TERM", child_pid)
          Process.wait(child_pid)
        rescue Errno::ESRCH, Errno::ECHILD
          nil
        end
      end
    end
  end
end
