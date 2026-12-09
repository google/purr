#!/usr/bin/env python3
# Copyright 2026 Google LLC
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#      https://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.
"""Headless PTY E2E verification suite for the compiled `purr` Rust binary.

Drives `target/release/purr` inside a real Linux PTY against:
1. CLI version flags (`-v`, `-V`)
2. Live fake-ADB mode (`-A <fake-adb> -s FAKE-EMU-01`):
   - Live streaming logcat rendering
   - Query typing & filtering
   - Unique Mode toggle (Ctrl-U) with repeat count badge
   - Help overlay (F7 / Esc)
   - ADB command mode (F6) with host-shell metacharacter injection check
   - Clean exit (code 0), alternate screen restoration, zero orphaned processes
3. Offline file mode (`-f <logfile>`)
4. Piped stdin mode (`sample.log` piped to stdin with controlling PTY)
"""

import fcntl
import os
import pty
import re
import select
import signal
import stat
import struct
import subprocess
import sys
import tempfile
import termios
import time

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1bP.*?\x1b\\")


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def set_winsize(fd: int, rows: int = 35, cols: int = 120) -> None:
    winsize = struct.pack("HHHH", rows, cols, 0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsize)


def read_until(master_fd: int, predicate, timeout: float = 5.0) -> str:
    """Read from PTY master until predicate(accumulated_raw) is True or timeout."""
    buf = bytearray()
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        remaining = max(0.01, deadline - time.monotonic())
        r, _, _ = select.select([master_fd], [], [], min(0.1, remaining))
        if r:
            try:
                chunk = os.read(master_fd, 65536)
                if not chunk:
                    break
                buf.extend(chunk)
                decoded = buf.decode("utf-8", errors="replace")
                if predicate(decoded):
                    return decoded
            except OSError:
                break
    return buf.decode("utf-8", errors="replace")


def drain_pty(master_fd: int, duration: float = 0.25) -> str:
    buf = bytearray()
    deadline = time.monotonic() + duration
    while time.monotonic() < deadline:
        r, _, _ = select.select([master_fd], [], [], 0.05)
        if not r:
            continue
        try:
            chunk = os.read(master_fd, 65536)
            if not chunk:
                break
            buf.extend(chunk)
        except OSError:
            break
    return buf.decode("utf-8", errors="replace")


def spawn_in_pty(cmd, env, stdin_fd=None):
    """Spawn `cmd` in a new session attached to a fresh PTY."""
    master_fd, slave_fd = pty.openpty()
    set_winsize(slave_fd, 35, 120)

    def preexec():
        os.setsid()
        fcntl.ioctl(slave_fd, termios.TIOCSCTTY, 0)

    proc = subprocess.Popen(
        cmd,
        stdin=stdin_fd if stdin_fd is not None else slave_fd,
        stdout=slave_fd,
        stderr=slave_fd,
        env=env,
        preexec_fn=preexec,
        close_fds=True,
    )
    os.close(slave_fd)
    return proc, master_fd


def create_fake_adb(path: str, pid_file: str) -> None:
    script = f"""#!/usr/bin/env python3
import os, sys, time

args = sys.argv[1:]
if args == ["version"]:
    print("Android Debug Bridge version 1.0.41 (fake-e2e)")
    sys.exit(0)
if args[:2] == ["devices", "-l"]:
    print("List of devices attached")
    print("FAKE-EMU-01            device product:sdk_gphone64_x86_64 model:Pixel_9_Pro device:emu64x transport_id:1")
    sys.exit(0)

# Strip -s <serial>
if len(args) >= 2 and args[0] == "-s":
    serial = args[1]
    rest = args[2:]
else:
    serial = ""
    rest = args

if rest[:2] == ["shell", "getprop"]:
    prop = rest[2] if len(rest) > 2 else ""
    mapping = {{
        "ro.product.model": "Pixel 9 Pro",
        "ro.build.version.sdk": "35",
        "ro.build.fingerprint": "google/emu64x/emu64x:15/AP3A/12345:userdebug/dev-keys",
        "ro.product.vendor.name": "emu64x",
    }}
    print(mapping.get(prop, ""))
    sys.exit(0)

if rest[:2] == ["shell", "dumpsys"]:
    print("    versionName=24.36.33 (190400-672415)")
    sys.exit(0)

if rest[:2] == ["shell", "pidof"]:
    print("4242")
    sys.exit(0)

if rest and rest[0] == "shell":
    cmd_str = " ".join(rest[1:])
    print(f"FAKE_ADB_SHELL_OK: {{cmd_str}}")
    sys.exit(0)

if rest[:2] == ["logcat", "-c"]:
    sys.exit(0)

if rest and rest[0] == "logcat":
    with open({pid_file!r}, "w") as f:
        f.write(str(os.getpid()))
    lines = [
        "01-15 12:34:56.001  4242  4242 I BootTag  : Device boot complete",
        "01-15 12:34:56.002  4242  4242 W SpamTag  : Repeated heartbeat ping",
        "01-15 12:34:56.003  4242  4242 W SpamTag  : Repeated heartbeat ping",
        "01-15 12:34:56.004  4242  4242 W SpamTag  : Repeated heartbeat ping",
        "01-15 12:34:56.005  4242  4242 E CrashTag : NullPointerException in MainActivity",
    ]
    for ln in lines:
        print(ln, flush=True)
    # Keep streaming slowly until killed by purr on exit.
    try:
        while True:
            time.sleep(0.5)
    except KeyboardInterrupt:
        pass
    sys.exit(0)

sys.exit(1)
"""
    with open(path, "w") as f:
        f.write(script)
    os.chmod(path, 0o700)


def test_version_flags(binary: str, env: dict) -> None:
    out_v = subprocess.check_output([binary, "-v"], env=env, text=True)
    assert "purr" in out_v, f"Unexpected -v output: {out_v!r}"
    out_V = subprocess.check_output([binary, "-V"], env=env, text=True)
    assert "purr" in out_V, f"Unexpected -V output: {out_V!r}"
    print("[PASS] CLI -v and -V flags")


def test_live_fake_adb(binary: str, tmpdir: str, env: dict) -> None:
    fake_adb = os.path.join(tmpdir, "fake_adb.py")
    pid_file = os.path.join(tmpdir, "logcat.pid")
    sentinel = os.path.join(tmpdir, "pwn_f6_e2e")
    create_fake_adb(fake_adb, pid_file)

    proc, master_fd = spawn_in_pty(
        [binary, "-A", fake_adb, "-s", "FAKE-EMU-01"], env
    )
    try:
        # 1. Wait for live logcat lines to render
        raw = read_until(
            master_fd,
            lambda s: "NullPointerException" in strip_ansi(s) and "FAKE-EMU-01" in strip_ansi(s),
            timeout=6.0,
        )
        plain = strip_ansi(raw)
        assert "NullPointerException" in plain, f"Missing live log line in TUI:\n{plain[-800:]}"
        assert "FAKE-EMU-01" in plain, f"Missing device serial in header:\n{plain[-800:]}"

        # 2. Toggle Unique Mode (Ctrl-U = 0x15) -> expect repeat badge [×3]
        os.write(master_fd, b"\x15")
        raw_u = read_until(
            master_fd,
            lambda s: "×3" in strip_ansi(s),
            timeout=3.0,
        )
        assert "×3" in strip_ansi(raw_u), f"Unique Mode repeat badge [×3] not rendered:\n{strip_ansi(raw_u)[-600:]}"

        # Turn Unique Mode off again
        os.write(master_fd, b"\x15")
        drain_pty(master_fd, 0.15)

        # 3. Type query `CrashTag` -> expect CrashTag match (ratatui diff updates 5/5 -> 1/5 by emitting `1` and `CrashTag`)
        os.write(master_fd, b"CrashTag")
        raw_q = read_until(
            master_fd,
            lambda s: "CrashTag" in strip_ansi(s) and "NullPointerException" in strip_ansi(s),
            timeout=3.0,
        )
        assert "CrashTag" in strip_ansi(raw_q) and "NullPointerException" in strip_ansi(raw_q), (
            f"Expected CrashTag filtered match:\n{strip_ansi(raw_q)[-600:]}"
        )

        # 4. Toggle preview off (Ctrl-P = 0x10) then restore Instructions preview with F7 (\x1b[18~)
        os.write(master_fd, b"\x10")
        drain_pty(master_fd, 0.15)
        os.write(master_fd, b"\x1b[18~")
        raw_h = read_until(
            master_fd,
            lambda s: "Instructions" in strip_ansi(s) or "F1" in strip_ansi(s),
            timeout=3.0,
        )
        plain_h = strip_ansi(raw_h)
        assert "Instructions" in plain_h or "F1" in plain_h, (
            f"F7 Instructions preview not rendered:\n{plain_h[-600:]}"
        )

        # Clear query (`CrashTag`) so F6 ADB command output isn't filtered out
        os.write(master_fd, b"\x7f" * 8)
        drain_pty(master_fd, 0.15)

        # 5. Open F6 ADB Command modal (\x1b[17~), run command with host-shell metacharacters
        os.write(master_fd, b"\x1b[17~")
        drain_pty(master_fd, 0.2)
        cmd_payload = f"echo safe; touch {sentinel}\r".encode()
        os.write(master_fd, cmd_payload)
        raw_cmd = read_until(
            master_fd,
            lambda s: "FAKE_ADB_SHELL_OK" in strip_ansi(s),
            timeout=4.0,
        )
        assert "FAKE_ADB_SHELL_OK" in strip_ansi(raw_cmd), (
            f"F6 ADB shell output not rendered:\n{strip_ansi(raw_cmd)[-600:]}"
        )
        assert not os.path.exists(sentinel), "SECURITY FAILURE: F6 command executed on host shell!"

        # 6. Clean exit with Ctrl-C (0x03)
        os.write(master_fd, b"\x03")
        exit_out = drain_pty(master_fd, 0.8)
        rc = proc.wait(timeout=5.0)
        assert rc == 0, f"Expected exit code 0, got {rc}"
        assert "\x1b[?1049l" in exit_out, "Expected LeaveAlternateScreen sequence on exit"

        # 7. Verify zero orphaned fake-adb logcat child processes
        time.sleep(0.3)
        if os.path.exists(pid_file):
            child_pid = int(open(pid_file).read().strip())
            alive = True
            try:
                os.kill(child_pid, 0)
            except ProcessLookupError:
                alive = False
            assert not alive, f"Orphaned fake-adb logcat process {child_pid} still running!"
    finally:
        os.close(master_fd)
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    print("[PASS] Live fake-ADB PTY E2E (stream, Unique Mode, filter, F7 Help, F6 ADB cmd, clean exit, 0 orphans)")


def test_offline_file_mode(binary: str, tmpdir: str, env: dict) -> None:
    log_path = os.path.join(tmpdir, "sample.log")
    with open(log_path, "w") as f:
        f.write("01-15 10:00:00.100  1111  2222 I OfflineTag : Hello from offline file\n")
        f.write("01-15 10:00:00.200  1111  2222 E OfflineErr : Something broke\n")

    proc, master_fd = spawn_in_pty([binary, "-f", log_path], env)
    try:
        raw = read_until(
            master_fd,
            lambda s: "Hello from offline file" in strip_ansi(s) and "FILE" in strip_ansi(s),
            timeout=5.0,
        )
        plain = strip_ansi(raw)
        assert "Hello from offline file" in plain, f"Offline log not rendered:\n{plain[-600:]}"
        assert "FILE" in plain, f"Offline FILE badge not rendered:\n{plain[-600:]}"

        os.write(master_fd, b"\x03")
        exit_out = drain_pty(master_fd, 0.5)
        rc = proc.wait(timeout=5.0)
        assert rc == 0, f"Offline file mode exited with {rc}"
        assert "\x1b[?1049l" in exit_out
    finally:
        os.close(master_fd)
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    print("[PASS] Offline file (-f) PTY E2E")


def test_piped_stdin_mode(binary: str, tmpdir: str, env: dict) -> None:
    r_fd, w_fd = os.pipe()
    os.write(
        w_fd,
        b"01-15 11:00:00.100  3333  4444 I StdinTag : Hello from piped stdin\n",
    )
    os.close(w_fd)

    proc, master_fd = spawn_in_pty([binary], env, stdin_fd=r_fd)
    os.close(r_fd)
    try:
        raw = read_until(
            master_fd,
            lambda s: "Hello from piped stdin" in strip_ansi(s),
            timeout=5.0,
        )
        plain = strip_ansi(raw)
        assert "Hello from piped stdin" in plain, f"Piped stdin log not rendered:\n{plain[-600:]}"

        os.write(master_fd, b"\x03")
        exit_out = drain_pty(master_fd, 0.5)
        rc = proc.wait(timeout=5.0)
        assert rc == 0, f"Piped stdin mode exited with {rc}"
        assert "\x1b[?1049l" in exit_out
    finally:
        os.close(master_fd)
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    print("[PASS] Piped stdin PTY E2E")


def main() -> int:
    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    binary = sys.argv[1] if len(sys.argv) > 1 else os.path.join(repo_root, "target", "release", "purr")
    if not os.path.isfile(binary):
        print(f"ERROR: purr binary not found at {binary}", file=sys.stderr)
        return 1

    with tempfile.TemporaryDirectory(prefix="purr-e2e-") as tmpdir:
        env = os.environ.copy()
        env["HOME"] = tmpdir
        env["XDG_STATE_HOME"] = os.path.join(tmpdir, "state")
        env["XDG_DATA_HOME"] = os.path.join(tmpdir, "data")
        env["TERM"] = "xterm-256color"
        env["PURR_CLIPBOARD"] = "osc52"

        test_version_flags(binary, env)
        test_live_fake_adb(binary, tmpdir, env)
        test_offline_file_mode(binary, tmpdir, env)
        test_piped_stdin_mode(binary, tmpdir, env)

    print("ALL HEADLESS PTY E2E TESTS PASSED!")
    return 0


if __name__ == "__main__":
    sys.exit(main())
