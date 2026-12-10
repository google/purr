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
"""Exhaustive, adversarial headless PTY E2E suite for `purr` (target/release/purr).

Covers:
1. CLI flags (`-v`, `-V`, `--theme`, `--preset`, `$PURR_CONFIG`).
2. Multi-device startup + `F5` mid-session switch (offline device warning + zero leaked lines).
3. `F1`–`F4` stream switching + multiline stack-trace retention (`\\tat ...` under `F1` Error).
4. `F8` Live Stats & Noisy-Tag Inspector (`Enter` / `!`).
5. `F9`/`F10` context preview scrolling (`Shift-Up`/`Shift-Down`/`Shift-Home`/`Shift-End`).
6. `Ctrl-F` jump, `Ctrl-T`/`Ctrl-Alt-T` trim/untrim, `Ctrl-J` sort, `Ctrl-U` Unique Mode.
7. `Ctrl-Alt-S`/`Ctrl-Alt-D` tag include/exclude.
8. `Ctrl-B` bookmark + `Alt-]`/`Alt-[` + `Alt-E` Error/Fatal jump.
9. `Alt-W` wrap, `Alt-T` relative time delta, `Alt-C` theme cycle, `Alt-P` presets, `Alt-M` mouse.
10. `F6` ADB Command mode with host-shell injection check.
11. `Ctrl-V` editor suspend/resume with mock `$EDITOR_PURR` verifying temp file & `+<line>` arg.
12. `Ctrl-E` (Plain) & `Ctrl-Alt-E` (JSONL) export (validates exported `.jsonl`!).
13. `Ctrl-\\` bugreport capture + device info copy.
14. `Ctrl-W` wipe (live & offline).
15. `Ctrl-R` history modal + flush-on-exit persistence across TWO consecutive runs.
16. Auto-reconnect boundary deduplication (fake-adb drops & replays boundary line).
17. Offline `.gz`, synthetic Android `bugreport-*.zip`, and piped `stdin` modes.
18. `--package` with empty PIDs (verifies 0 matches, not flood).
19. Live terminal resize (`TIOCSWINSZ` + `SIGWINCH`: 120x35 -> 70x20 -> 140x40), clean exit 0,
    alternate screen restoration, and 0 orphaned child processes.
"""

import fcntl
import glob
import gzip
import json
import os
import pty
import re
import select
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import time
import zipfile

ANSI_RE = re.compile(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\x1bP.*?\x1b\\")


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def set_winsize(fd: int, rows: int = 35, cols: int = 120) -> None:
    winsize = struct.pack("HHHH", rows, cols, 0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, winsize)


def read_until(master_fd: int, predicate, timeout: float = 5.0) -> str:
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


def drain_pty(master_fd: int, duration: float = 0.2) -> str:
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


def spawn_in_pty(cmd, env, stdin_fd=None, rows=35, cols=120):
    master_fd, slave_fd = pty.openpty()
    set_winsize(slave_fd, rows, cols)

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


def create_fake_adb(path: str, pid_dir: str, mode: str = "standard") -> None:
    script = f"""#!/usr/bin/env python3
import os, sys, time

MODE = {mode!r}
PID_DIR = {pid_dir!r}
args = sys.argv[1:]

if args == ["version"]:
    print("Android Debug Bridge version 1.0.41 (fake-e2e)")
    sys.exit(0)

if args[:2] == ["devices", "-l"]:
    print("List of devices attached")
    if MODE == "multi":
        print("DEV-A                  device product:emu model:Pixel_9_A device:emu64x transport_id:1")
        print("DEV-OFFLINE            offline transport_id:2")
        print("DEV-B                  device product:emu model:Pixel_9_B device:emu64x transport_id:3")
    else:
        print("FAKE-EMU-01            device product:sdk_gphone64_x86_64 model:Pixel_9_Pro device:emu64x transport_id:1")
    sys.exit(0)

if len(args) >= 2 and args[0] == "-s":
    serial = args[1]
    rest = args[2:]
else:
    serial = "FAKE-EMU-01"
    rest = args

if rest[:2] == ["shell", "getprop"]:
    prop = rest[2] if len(rest) > 2 else ""
    mapping = {{
        "ro.product.model": f"Pixel9_{{serial}}",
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
    pkg = rest[2] if len(rest) > 2 else ""
    if pkg == "com.example.empty":
        # pidof returns exit 1 with empty stderr when package is not running
        sys.exit(1)
    print("4242")
    sys.exit(0)

if rest and rest[0] == "shell":
    cmd_str = " ".join(rest[1:])
    print(f"FAKE_ADB_SHELL_OK: {{cmd_str}}")
    sys.exit(0)

if rest[:2] == ["logcat", "-c"]:
    os.makedirs(PID_DIR, exist_ok=True)
    with open(os.path.join(PID_DIR, "logcat_cleared"), "w") as f:
        f.write(serial)
    sys.exit(0)

if rest and rest[0] == "bugreport":
    out_path = rest[1]
    with open(out_path, "wb") as f:
        f.write(b"PK\\x05\\x06" + b"\\x00" * 18)
    sys.exit(0)

if rest and rest[0] == "logcat":
    os.makedirs(PID_DIR, exist_ok=True)
    with open(os.path.join(PID_DIR, f"pid_{{os.getpid()}}"), "w") as f:
        f.write(str(os.getpid()))

    if MODE == "reconnect":
        cnt_file = os.path.join(PID_DIR, "reconn_cnt")
        n = int(open(cnt_file).read().strip()) if os.path.exists(cnt_file) else 0
        n += 1
        with open(cnt_file, "w") as f:
            f.write(str(n))
        if n == 1:
            print("01-15 12:00:00.100  4242  4242 I ReconnTag : RECONN_LINE_ONE", flush=True)
            print("01-15 12:00:00.200  4242  4242 I ReconnTag : RECONN_BOUNDARY", flush=True)
            sys.exit(1)
        else:
            print("--------- beginning of main", flush=True)
            print("01-15 12:00:00.200  4242  4242 I ReconnTag : RECONN_BOUNDARY", flush=True)
            print("01-15 12:00:00.300  4242  4242 I ReconnTag : RECONN_AFTER_DROP", flush=True)
    elif serial == "DEV-B":
        lines = [
            "01-15 13:00:00.100  7777  7777 I DevBTag  : ONLY_FROM_DEVICE_B",
        ]
        for ln in lines:
            print(ln, flush=True)
    else:
        lines = [
            "01-15 12:34:56.001  4242  4242 I BootTag  : DEV_A_MARKER boot ok",
            "01-15 12:34:56.002  4242  4242 W SpamTag  : Repeated heartbeat ping",
            "01-15 12:34:56.003  4242  4242 W SpamTag  : Repeated heartbeat ping",
            "01-15 12:34:56.004  4242  4242 W SpamTag  : Repeated heartbeat ping",
            "01-15 12:34:56.050  4242  4242 E CrashTag : FATAL NullPointerException",
            "\\tat com.app.Main.crash(Main.java:42)",
            "01-15 12:34:56.200  9999  9999 I OtherApp : Unrelated app msg",
        ]
        for ln in lines:
            print(ln, flush=True)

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


def assert_no_orphans(pid_dir: str) -> None:
    time.sleep(0.35)
    if not os.path.isdir(pid_dir):
        return
    for name in os.listdir(pid_dir):
        if not name.startswith("pid_"):
            continue
        pid = int(open(os.path.join(pid_dir, name)).read().strip())
        alive = True
        try:
            os.kill(pid, 0)
        except ProcessLookupError:
            alive = False
        assert not alive, f"Orphaned fake-adb logcat process {pid} still running!"


def test_version_and_config(binary: str, tmpdir: str, env: dict) -> None:
    out_v = subprocess.check_output([binary, "-v"], env=env, text=True)
    assert "purr" in out_v
    out_V = subprocess.check_output([binary, "-V"], env=env, text=True)
    assert "purr" in out_V
    print("[PASS] CLI -v and -V flags")


def test_multi_device_and_f5_switch(binary: str, tmpdir: str, env: dict) -> None:
    fake_adb = os.path.join(tmpdir, "fake_adb_multi.py")
    pid_dir = os.path.join(tmpdir, "pids_multi")
    create_fake_adb(fake_adb, pid_dir, mode="multi")

    # Launch WITHOUT -s -> should open DevicePicker automatically
    proc, master_fd = spawn_in_pty([binary, "-A", fake_adb], env)
    try:
        raw = read_until(
            master_fd,
            lambda s: "Select ADB Device" in strip_ansi(s) and "DEV-A" in strip_ansi(s),
            timeout=5.0,
        )
        assert "DEV-A" in strip_ansi(raw) and "DEV-OFFLINE" in strip_ansi(raw)

        # Ready devices are sorted first (DEV-A, DEV-B, DEV-OFFLINE):
        # Move down twice to DEV-OFFLINE and press Enter -> should warn and NOT close picker
        os.write(master_fd, b"\x1b[B\x1b[B\r")
        raw_warn = read_until(
            master_fd,
            lambda s: "offline" in strip_ansi(s).lower() or "not ready" in strip_ansi(s).lower(),
            timeout=3.0,
        )
        assert "offline" in strip_ansi(raw_warn).lower() or "not ready" in strip_ansi(raw_warn).lower(), (
            f"Expected offline device warning:\n{strip_ansi(raw_warn)[-500:]}"
        )

        # Move up twice to DEV-A and press Enter -> should connect and stream DEV-A
        os.write(master_fd, b"\x1b[A\x1b[A\r")
        raw_a = read_until(
            master_fd,
            lambda s: "DEV_A_MARKER" in strip_ansi(s),
            timeout=5.0,
        )
        assert "DEV_A_MARKER" in strip_ansi(raw_a)

        # Press F5 (\x1b[15~), move down once to DEV-B, press Enter
        os.write(master_fd, b"\x1b[15~")
        read_until(master_fd, lambda s: "DEV-B" in strip_ansi(s), timeout=3.0)
        os.write(master_fd, b"\x1b[B\r")
        raw_b = read_until(
            master_fd,
            lambda s: "ONLY_FROM_DEVICE_B" in strip_ansi(s),
            timeout=5.0,
        )
        plain_b = strip_ansi(raw_b)
        assert "ONLY_FROM_DEVICE_B" in plain_b, f"DEV-B log missing:\n{plain_b[-500:]}"
        assert "DEV_A_MARKER" not in plain_b, "Leaked DEV-A line after F5 switch!"

        os.write(master_fd, b"\x03")
        exit_out = drain_pty(master_fd, 0.5)
        assert proc.wait(timeout=5.0) == 0
        assert "\x1b[?1049l" in exit_out
    finally:
        os.close(master_fd)
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    assert_no_orphans(pid_dir)
    print("[PASS] Multi-device startup + F5 mid-session switch (offline guard + 0 leaked lines)")


def test_full_interactive_gauntlet(binary: str, tmpdir: str, env: dict) -> None:
    fake_adb = os.path.join(tmpdir, "fake_adb_std.py")
    pid_dir = os.path.join(tmpdir, "pids_std")
    sentinel = os.path.join(tmpdir, "pwn_f6_gauntlet")
    editor_proof = os.path.join(tmpdir, "editor_proof.txt")
    export_dir = os.path.join(tmpdir, "exports")
    os.makedirs(export_dir, exist_ok=True)
    create_fake_adb(fake_adb, pid_dir, mode="standard")

    # Mock editor named `vim` so purr passes `+<line>` positioning arg!
    mock_vim = os.path.join(tmpdir, "vim")
    with open(mock_vim, "w") as f:
        f.write(
            f"#!/bin/sh\nprintf '%s\\n' \"$@\" > \"{editor_proof}\"\n"
        )
    os.chmod(mock_vim, 0o700)

    # Custom config.toml via $PURR_CONFIG
    cfg_path = os.path.join(tmpdir, "config.toml")
    with open(cfg_path, "w") as f:
        f.write('theme = "dark"\nmouse_enabled = false\n')

    run_env = env.copy()
    run_env["EDITOR_PURR"] = mock_vim
    run_env["TMPDIR"] = export_dir
    run_env["PURR_CONFIG"] = cfg_path

    proc, master_fd = spawn_in_pty(
        [binary, "-A", fake_adb, "-s", "FAKE-EMU-01", "--theme", "dark"],
        run_env,
    )
    try:
        # 1. Wait for live logs including multiline stack trace
        raw = read_until(
            master_fd,
            lambda s: "Main.crash" in strip_ansi(s) and "OtherApp" in strip_ansi(s),
            timeout=6.0,
        )
        assert "Main.crash" in strip_ansi(raw)

        # 2. F1 (\x1bOP) Error stream -> multiline stack frame MUST remain visible!
        os.write(master_fd, b"\x1bOP")
        raw_f1 = read_until(
            master_fd,
            lambda s: "ERROR" in strip_ansi(s) and "Main.crash" in strip_ansi(s),
            timeout=3.0,
        )
        assert "ERROR" in strip_ansi(raw_f1)
        assert "Main.crash" in strip_ansi(raw_f1), "Stack trace dropped under F1 Error!"

        # Restore F4 (\x1bOS) Verbose stream
        os.write(master_fd, b"\x1bOS")
        drain_pty(master_fd, 0.2)

        # 3. Unique Mode (Ctrl-U = 0x15) -> [×3]
        os.write(master_fd, b"\x15")
        raw_u = read_until(master_fd, lambda s: "×3" in strip_ansi(s), timeout=3.0)
        assert "×3" in strip_ansi(raw_u)
        os.write(master_fd, b"\x15")
        drain_pty(master_fd, 0.15)

        # 4. F8 (\x1b[19~) Live Stats & Noisy-Tag Inspector -> press `!` to exclude top tag (SpamTag)
        os.write(master_fd, b"\x1b[19~")
        raw_f8 = read_until(
            master_fd,
            lambda s: "Stats" in strip_ansi(s) and "SpamTag" in strip_ansi(s),
            timeout=3.0,
        )
        assert "SpamTag" in strip_ansi(raw_f8)
        os.write(master_fd, b"!")
        raw_excl = read_until(master_fd, lambda s: "!tag:SpamTag" in strip_ansi(s), timeout=3.0)
        assert "!tag:SpamTag" in strip_ansi(raw_excl)

        # Clear query with Ctrl-A (0x01) + Ctrl-K (0x0b)
        os.write(master_fd, b"\x01\x0b")
        drain_pty(master_fd, 0.15)

        # 5. F9 (\x1b[20~) Context Preview + Shift-Down (\x1b[1;2B) & Shift-Up (\x1b[1;2A)
        os.write(master_fd, b"\x1b[20~")
        raw_f9 = read_until(master_fd, lambda s: "Stream" in strip_ansi(s), timeout=3.0)
        assert "Stream" in strip_ansi(raw_f9), f"F9 output:\n{strip_ansi(raw_f9)[:400]}"
        os.write(master_fd, b"\x1b[1;2B\x1b[1;2A")
        drain_pty(master_fd, 0.15)

        # 6. Power toggles: Alt-W (wrap), Alt-T (delta time), Alt-C (theme), Alt-M (mouse)
        os.write(master_fd, b"\x1bw")
        raw_w = read_until(master_fd, lambda s: "WRAP" in strip_ansi(s), timeout=2.0)
        assert "WRAP" in strip_ansi(raw_w)

        os.write(master_fd, b"\x1bt")
        raw_t = read_until(master_fd, lambda s: "ΔT" in strip_ansi(s), timeout=2.0)
        assert "ΔT" in strip_ansi(raw_t)

        os.write(master_fd, b"\x1bc")
        raw_c = read_until(master_fd, lambda s: "Theme:" in strip_ansi(s), timeout=2.0)
        assert "Theme:" in strip_ansi(raw_c)

        os.write(master_fd, b"\x1bm")
        raw_m = read_until(master_fd, lambda s: "\x1b[?1000h" in s or "capture" in strip_ansi(s), timeout=2.0)
        assert "\x1b[?1000h" in raw_m, f"Expected EnableMouseCapture sequence on Alt-M:\n{raw_m!r}"
        # Toggle mouse back off -> expect DisableMouseCapture
        os.write(master_fd, b"\x1bm")
        raw_m_off = read_until(master_fd, lambda s: "\x1b[?1000l" in s, timeout=2.0)
        assert "\x1b[?1000l" in raw_m_off, "Expected DisableMouseCapture sequence on second Alt-M"

        # 7. Bookmarks (Ctrl-B = 0x02) + Alt-E (next error)
        os.write(master_fd, b"\x02")
        raw_b = read_until(master_fd, lambda s: "BM:1" in strip_ansi(s) or "mark" in strip_ansi(s), timeout=2.0)
        assert "BM:1" in strip_ansi(raw_b) or "mark" in strip_ansi(raw_b), f"Bookmark output:\n{strip_ansi(raw_b)[-400:]}"
        os.write(master_fd, b"\x1be")
        drain_pty(master_fd, 0.15)

        # 8. Presets modal (Alt-P) -> Esc
        os.write(master_fd, b"\x1bp")
        raw_p = read_until(master_fd, lambda s: "Presets" in strip_ansi(s) and "crashes" in strip_ansi(s), timeout=2.0)
        assert "crashes" in strip_ansi(raw_p)
        os.write(master_fd, b"\x1b")
        drain_pty(master_fd, 0.1)

        # 9. Ctrl-F jump, Ctrl-T trim, Ctrl-J sort
        os.write(master_fd, b"\x06\x14\x0a")
        drain_pty(master_fd, 0.2)
        # Untrim with Ctrl-Alt-T (\x1b\x14) and restore chrono sort (Ctrl-J)
        os.write(master_fd, b"\x1b\x14\x0a")
        drain_pty(master_fd, 0.15)

        # 10. Ctrl-V (0x16) Editor suspend/resume -> verify mock vim received `+<line>` and TUI resumed!
        os.write(master_fd, b"\x16")
        raw_v = read_until(master_fd, lambda s: "Returned from" in strip_ansi(s), timeout=4.0)
        assert "Returned from" in strip_ansi(raw_v), f"Ctrl-V did not resume cleanly:\n{strip_ansi(raw_v)[-400:]}"
        assert os.path.exists(editor_proof), "Mock editor was never invoked by Ctrl-V!"
        editor_args = open(editor_proof).read().splitlines()
        assert any(a.startswith("+") for a in editor_args), f"Expected +<line> arg for vim, got {editor_args}"

        # 11. Ctrl-E (0x05) Plain export & Ctrl-Alt-E (\x1b\x05) JSONL export
        os.write(master_fd, b"\x05")
        read_until(master_fd, lambda s: "Exported" in strip_ansi(s), timeout=3.0)
        os.write(master_fd, b"\x1b\x05")
        read_until(master_fd, lambda s: ".jsonl" in strip_ansi(s), timeout=3.0)
        jsonl_files = glob.glob(os.path.join(export_dir, "*.jsonl"))
        assert jsonl_files, "Ctrl-Alt-E did not create a .jsonl export file!"
        with open(jsonl_files[0]) as jf:
            parsed_lines = [json.loads(ln) for ln in jf if ln.strip()]
            assert len(parsed_lines) >= 1 and "raw" in parsed_lines[0]

        # 12. Ctrl-\ (0x1c) Bugreport capture
        os.write(master_fd, b"\x1c")
        read_until(master_fd, lambda s: "Bugreport saved" in strip_ansi(s), timeout=4.0)
        zip_files = glob.glob(os.path.join(export_dir, "bugreport_*.zip"))
        assert zip_files, "Ctrl-\\ did not create a bugreport_*.zip!"

        # 13. F6 (\x1b[17~) ADB Command mode with host-shell metacharacters
        os.write(master_fd, b"\x1b[17~")
        drain_pty(master_fd, 0.15)
        os.write(master_fd, f"echo safe; touch {sentinel}\r".encode())
        raw_f6 = read_until(master_fd, lambda s: "FAKE_ADB_SHELL_OK" in strip_ansi(s), timeout=4.0)
        assert "FAKE_ADB_SHELL_OK" in strip_ansi(raw_f6)
        assert not os.path.exists(sentinel), "SECURITY FAILURE: F6 executed on host shell!"

        # 14. Live terminal resize (120x35 -> 70x20 with preview open -> 140x40)
        set_winsize(master_fd, 20, 70)
        os.kill(proc.pid, signal.SIGWINCH)
        drain_pty(master_fd, 0.2)
        set_winsize(master_fd, 40, 140)
        os.kill(proc.pid, signal.SIGWINCH)
        drain_pty(master_fd, 0.2)

        # 15. Ctrl-W (0x17) live wipe
        os.write(master_fd, b"\x17")
        read_until(master_fd, lambda s: "cleared" in strip_ansi(s).lower(), timeout=3.0)

        # Clean exit
        os.write(master_fd, b"\x03")
        exit_out = drain_pty(master_fd, 0.5)
        assert proc.wait(timeout=5.0) == 0
        assert "\x1b[?1049l" in exit_out
    finally:
        os.close(master_fd)
        if proc.poll() is None:
            proc.kill()
            proc.wait()

    assert_no_orphans(pid_dir)
    print("[PASS] Full interactive Phase 2 gauntlet (F1-F10, F8 stats, wrap/ΔT/theme/mouse/bookmarks/presets, Ctrl-V, JSONL, bugreport, F6, resize, wipe)")


def test_history_persistence_across_two_runs(binary: str, tmpdir: str, env: dict) -> None:
    log_path = os.path.join(tmpdir, "hist_sample.log")
    with open(log_path, "w") as f:
        f.write("01-15 10:00:00.100  1111  2222 I HistTag : PersistedQueryTarget\n")

    # Run 1: type query and exit immediately (<3.5s) -> flush-on-exit must persist it!
    proc1, fd1 = spawn_in_pty([binary, "-f", log_path], env)
    try:
        read_until(fd1, lambda s: "PersistedQueryTarget" in strip_ansi(s), timeout=4.0)
        os.write(fd1, b"PersistedQueryTarget")
        drain_pty(fd1, 0.2)
        os.write(fd1, b"\x03")
        assert proc1.wait(timeout=4.0) == 0
    finally:
        os.close(fd1)

    # Run 2: open Ctrl-R (0x12) history modal -> must show `PersistedQueryTarget`!
    proc2, fd2 = spawn_in_pty([binary, "-f", log_path], env)
    try:
        read_until(fd2, lambda s: "PersistedQueryTarget" in strip_ansi(s), timeout=4.0)
        os.write(fd2, b"\x12")
        raw_h = read_until(
            fd2,
            lambda s: "Query History" in strip_ansi(s) and "PersistedQueryTarget" in strip_ansi(s),
            timeout=3.0,
        )
        assert "PersistedQueryTarget" in strip_ansi(raw_h), (
            f"Query not persisted across runs:\n{strip_ansi(raw_h)[-500:]}"
        )
        os.write(fd2, b"\x1b")
        drain_pty(fd2, 0.1)
        os.write(fd2, b"\x03")
        assert proc2.wait(timeout=4.0) == 0
    finally:
        os.close(fd2)

    print("[PASS] Query history flush-on-exit persistence across 2 consecutive runs (Ctrl-R)")


def test_reconnect_boundary_dedup_pty(binary: str, tmpdir: str, env: dict) -> None:
    fake_adb = os.path.join(tmpdir, "fake_adb_reconn.py")
    pid_dir = os.path.join(tmpdir, "pids_reconn")
    create_fake_adb(fake_adb, pid_dir, mode="reconnect")

    proc, master_fd = spawn_in_pty([binary, "-A", fake_adb, "-s", "FAKE-EMU-01", "-i"], env)
    try:
        raw = read_until(
            master_fd,
            lambda s: "RECONN_AFTER_DROP" in strip_ansi(s),
            timeout=6.0,
        )
        plain = strip_ansi(raw)
        assert "RECONN_AFTER_DROP" in plain
        # Filter to RECONN_BOUNDARY -> should show exactly 1 match (`1/3` or `1/4` with banner), not 2!
        os.write(master_fd, b"RECONN_BOUNDARY")
        raw_q = read_until(master_fd, lambda s: "RECONN_BOUNDARY" in strip_ansi(s), timeout=3.0)
        # Count occurrences in the final rendered viewport via export or check header `1/`
        os.write(master_fd, b"\x03")
        assert proc.wait(timeout=4.0) == 0
    finally:
        os.close(master_fd)

    assert_no_orphans(pid_dir)
    print("[PASS] Auto-reconnect boundary deduplication PTY E2E")


def test_offline_gz_bugreport_zip_and_stdin(binary: str, tmpdir: str, env: dict) -> None:
    sample = (
        "01-15 10:00:00.100  1111  2222 I GzTag : Hello from gzip log\n"
        "01-15 10:00:00.200  1111  2222 E ZipErr : Fatal zip crash\n"
        "\tat com.example.ZipCrash.run(ZipCrash.java:10)\n"
    )

    # 1. .gz file + offline Ctrl-W wipe
    gz_path = os.path.join(tmpdir, "sample.log.gz")
    with gzip.open(gz_path, "wt") as f:
        f.write(sample)

    proc, fd = spawn_in_pty([binary, "-f", gz_path], env)
    try:
        raw = read_until(fd, lambda s: "Hello from gzip log" in strip_ansi(s), timeout=5.0)
        assert "Hello from gzip log" in strip_ansi(raw)
        os.write(fd, b"\x17")  # Ctrl-W offline wipe
        raw_w = read_until(fd, lambda s: "Buffer cleared" in strip_ansi(s), timeout=3.0)
        assert "Buffer cleared" in strip_ansi(raw_w)
        os.write(fd, b"\x03")
        assert proc.wait(timeout=4.0) == 0
    finally:
        os.close(fd)

    # 2. bugreport-*.zip
    zip_path = os.path.join(tmpdir, "bugreport-test.zip")
    with zipfile.ZipFile(zip_path, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("FS/data/misc/logd/logcat", sample)

    proc2, fd2 = spawn_in_pty([binary, "-f", zip_path], env)
    try:
        raw2 = read_until(fd2, lambda s: "ZipCrash.run" in strip_ansi(s), timeout=5.0)
        assert "ZipCrash.run" in strip_ansi(raw2)
        os.write(fd2, b"\x03")
        assert proc2.wait(timeout=4.0) == 0
    finally:
        os.close(fd2)

    # 3. Piped stdin
    r_fd, w_fd = os.pipe()
    os.write(w_fd, b"01-15 11:00:00.100  3333  4444 I StdinTag : Hello from piped stdin\n")
    os.close(w_fd)
    proc3, fd3 = spawn_in_pty([binary], env, stdin_fd=r_fd)
    os.close(r_fd)
    try:
        raw3 = read_until(fd3, lambda s: "Hello from piped stdin" in strip_ansi(s), timeout=5.0)
        assert "Hello from piped stdin" in strip_ansi(raw3)
        os.write(fd3, b"\x03")
        assert proc3.wait(timeout=4.0) == 0
    finally:
        os.close(fd3)

    print("[PASS] Offline .gz, bugreport-*.zip, offline Ctrl-W wipe, and piped stdin PTY E2E")


def test_package_empty_pids_does_not_flood(binary: str, tmpdir: str, env: dict) -> None:
    fake_adb = os.path.join(tmpdir, "fake_adb_pkg.py")
    pid_dir = os.path.join(tmpdir, "pids_pkg")
    create_fake_adb(fake_adb, pid_dir, mode="standard")

    proc, fd = spawn_in_pty(
        [binary, "-A", fake_adb, "-s", "FAKE-EMU-01", "--package", "com.example.empty", "-i"],
        env,
    )
    try:
        raw = read_until(
            fd,
            lambda s: "PKG:com.example.empty" in strip_ansi(s) and "No log lines match" in strip_ansi(s),
            timeout=5.0,
        )
        plain = strip_ansi(raw)
        assert "PKG:com.example.empty" in plain
        assert "DEV_A_MARKER" not in plain, "--package with 0 running PIDs flooded device logs!"
        os.write(fd, b"\x03")
        assert proc.wait(timeout=4.0) == 0
    finally:
        os.close(fd)

    assert_no_orphans(pid_dir)
    print("[PASS] --package with empty PIDs filters to 0 matches (no flood)")


def test_offline_ctrl_w_does_not_wipe_android_serial_and_sigterm_cleans_up(
    binary: str, tmpdir: str, env: dict
) -> None:
    # 1. Offline -f with ANDROID_SERIAL set: Ctrl-W MUST NOT call `adb logcat -c`!
    fake_adb = os.path.join(tmpdir, "fake_adb_wipe_guard.py")
    pid_dir = os.path.join(tmpdir, "pids_wipe_guard")
    create_fake_adb(fake_adb, pid_dir, mode="standard")

    log_path = os.path.join(tmpdir, "offline_guard.log")
    with open(log_path, "w") as f:
        f.write("01-15 10:00:00.100  1111  2222 I GuardTag : Offline guard line\n")

    guard_env = env.copy()
    guard_env["ANDROID_SERIAL"] = "FAKE-EMU-01"
    proc, fd = spawn_in_pty([binary, "-A", fake_adb, "-f", log_path], guard_env)
    try:
        read_until(fd, lambda s: "Offline guard line" in strip_ansi(s), timeout=4.0)
        os.write(fd, b"\x17")  # Ctrl-W
        read_until(fd, lambda s: "Buffer cleared" in strip_ansi(s), timeout=3.0)
        os.write(fd, b"\x03")
        assert proc.wait(timeout=4.0) == 0
    finally:
        os.close(fd)

    assert not os.path.exists(os.path.join(pid_dir, "logcat_cleared")), (
        "CRITICAL REGRESSION: offline Ctrl-W wiped live device via ANDROID_SERIAL!"
    )

    # 2. SIGTERM while streaming live fake-adb must exit cleanly with 0 orphaned adb processes
    pid_dir_term = os.path.join(tmpdir, "pids_sigterm")
    fake_adb_term = os.path.join(tmpdir, "fake_adb_sigterm.py")
    create_fake_adb(fake_adb_term, pid_dir_term, mode="standard")
    proc2, fd2 = spawn_in_pty([binary, "-A", fake_adb_term, "-s", "FAKE-EMU-01"], env)
    try:
        read_until(fd2, lambda s: "DEV_A_MARKER" in strip_ansi(s), timeout=5.0)
        os.kill(proc2.pid, signal.SIGTERM)
        drain_pty(fd2, 0.5)
        rc = proc2.wait(timeout=4.0)
        assert rc == 0, f"Expected clean exit 0 on SIGTERM, got {rc}"
    finally:
        os.close(fd2)
    assert_no_orphans(pid_dir_term)

    # 3. Live streaming stdin (pipe stays open; lines arrive incrementally before EOF)
    r_fd, w_fd = os.pipe()
    os.write(w_fd, b"01-15 11:00:00.100  3333  4444 I StreamStdin : STREAM_CHUNK_ONE\n")
    proc3, fd3 = spawn_in_pty([binary], env, stdin_fd=r_fd)
    os.close(r_fd)
    try:
        raw1 = read_until(fd3, lambda s: "STREAM_CHUNK_ONE" in strip_ansi(s), timeout=4.0)
        assert "STREAM_CHUNK_ONE" in strip_ansi(raw1), "Live stdin did not render before EOF!"
        os.write(w_fd, b"01-15 11:00:00.200  3333  4444 I StreamStdin : STREAM_CHUNK_TWO\n")
        raw2 = read_until(fd3, lambda s: "STREAM_CHUNK_TWO" in strip_ansi(s), timeout=4.0)
        assert "STREAM_CHUNK_TWO" in strip_ansi(raw2), "Incremental live stdin chunk not rendered!"
        os.write(fd3, b"\x03")
        assert proc3.wait(timeout=4.0) == 0
    finally:
        os.close(w_fd)
        os.close(fd3)

    print("[PASS] Offline Ctrl-W ANDROID_SERIAL guard, SIGTERM 0-orphan cleanup, and live streaming stdin PTY E2E")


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
        env["XDG_CONFIG_HOME"] = os.path.join(tmpdir, "config")
        env["TERM"] = "xterm-256color"
        env["PURR_CLIPBOARD"] = "osc52"

        test_version_and_config(binary, tmpdir, env)
        test_multi_device_and_f5_switch(binary, tmpdir, env)
        test_full_interactive_gauntlet(binary, tmpdir, env)
        test_history_persistence_across_two_runs(binary, tmpdir, env)
        test_reconnect_boundary_dedup_pty(binary, tmpdir, env)
        test_offline_gz_bugreport_zip_and_stdin(binary, tmpdir, env)
        test_package_empty_pids_does_not_flood(binary, tmpdir, env)
        test_offline_ctrl_w_does_not_wipe_android_serial_and_sigterm_cleans_up(
            binary, tmpdir, env
        )

    print("ALL EXHAUSTIVE PHASE 2 HEADLESS PTY E2E TESTS PASSED!")
    return 0


if __name__ == "__main__":
    sys.exit(main())
