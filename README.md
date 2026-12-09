# purr

[![CI](https://github.com/google/purr/actions/workflows/ci.yml/badge.svg)](https://github.com/google/purr/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

`purr` is a fast, single-binary terminal UI (TUI) for viewing, filtering, and searching Android `logcat` streams and offline log files.

## Motivation

While Android Studio's logcat viewer works well for single-app development, it breaks down over SSH, in terminal-only workflows, or when switching rapidly across multiple devices. Dropping back to raw `adb logcat | grep` quickly becomes tedious and hard to navigate.

`purr` brings an interactive, keyboard-driven logcat experience directly to your terminal — capable of searching hundreds of thousands of lines in milliseconds while staying lightweight and self-contained.

Purr can be used for simple app debugging, providing a faster interface than standard Logcat:

https://github.com/google/purr/assets/126256142/527bb85d-bf50-4ea8-b74f-7751098a3162

For more complex diagnosis, `purr` shines at quickly jumping around and isolating relevant logs:

https://github.com/google/purr/assets/126256142/fa490ac4-4f20-4049-87df-ffb2b10c3fb2

It also includes an `adb shell` command mode so you can search directly through `dumpsys` and other device command output:

https://github.com/google/purr/assets/126256142/fb41ec9d-f5a7-43be-98be-9d04ed7b536e

## What's New in v3.0

`purr` v3.0 is a complete rewrite in Rust:

- **Single static binary, zero runtime dependencies beyond `adb`**: No more `zsh`, `fzf`, `perl`, or external `osc52` helper scripts.
- **Cross-platform**: Runs natively on Linux, macOS, and Windows.
- **SIMD fuzzy + structured search**: Powered by `nucleo-matcher`, with structured filters (`tag:`, `pid:`, `level:`, `'exact`, `"phrase"`, `!negation`, `/regex/`).
- **$O(1)$ Unique Mode (`Ctrl-U`)**: Instant in-memory log deduplication with repeat counts (fixes Issue #10).
- **Built-in clipboard & OSC-52**: Auto-detects `pbcopy`, `wl-copy`, `xclip`, and `xsel`, with built-in OSC-52 fallback (including `tmux`/`screen` DCS wrapping).
- **Offline files & piped stdin**: Inspect saved logs with `purr -f logcat.txt` or pipe streams directly via `adb logcat | purr`.
- **App package filtering**: Scope live logs to a specific Android package with `--package com.example.app`.
- **Filtered log export (`Ctrl-E`)**: Save the current filtered view to a file in one keystroke.

## Installation

### Homebrew (macOS & Linux)

```bash
brew install purr
```

> A release formula template is maintained in [`packaging/homebrew/purr.rb`](packaging/homebrew/purr.rb).

### Prebuilt Binaries

Download prebuilt release archives for Linux (`x86_64`, `aarch64`), macOS (Intel & Apple Silicon), and Windows (`x86_64`) from [GitHub Releases](https://github.com/google/purr/releases). Verify downloads against the attached `SHA256SUMS.txt`.

### Debian / Ubuntu (`.deb`)

Download the `.deb` package from [GitHub Releases](https://github.com/google/purr/releases) and install with:

```bash
sudo apt install ./purr_*.deb
```

See [`packaging/debian/README.md`](packaging/debian/README.md) for instructions on building `.deb` packages locally with `cargo-deb`.

### Cargo

```bash
cargo install --git https://github.com/google/purr
```

### Build from Source

Requires Rust (stable):

```bash
git clone https://github.com/google/purr.git
cd purr
cargo build --release
# Binary is at ./target/release/purr
```

## Dependencies

- **Live device mode**: [`adb`](https://developer.android.com/studio/command-line/adb) on your `PATH` (or specified via `-A` / `PURR_ADB_PATH`).
- **Offline file / stdin mode**: None.

## Usage

```bash
# Connect to the only attached device (or open the device picker if multiple are connected)
purr

# Target a specific device serial
purr -s emulator-5554

# Start with an initial query
purr -q "tag:ActivityManager !noisy"

# Filter live logs to a specific Android package
purr --package com.example.app

# Inspect an offline logcat file
purr -f logcat.txt

# Pipe logs from stdin
adb logcat -d | purr
```

### CLI Flags

| Flag | Env Var | Default | Description |
| --- | --- | --- | --- |
| `-q, --query <QUERY>` | — | `""` | Initial search query string upon launch |
| `-i, --no-instructions` | — | `false` | Disable the instruction preview panel on launch |
| `-a, --adb-args <ADB_ARGS>` | — | — | Extra arguments passed to `adb logcat` (space-delimited or repeatable) |
| `-A, --adb-path <ADB_PATH>` | `PURR_ADB_PATH` | `adb` | Path to the `adb` binary (useful for custom SDKs or mock `adb` in tests) |
| `-s, --serial <SERIAL>` | `ANDROID_SERIAL` | — | Target Android device serial |
| `-f, --file <FILE>` | — | — | Read logs from an offline logcat file instead of connecting to `adb` |
| `--package <PACKAGE>` | — | — | Filter logs to a specific Android package name (resolves PIDs via `pidof`) |
| `--max-lines <MAX_LINES>` | — | `500000` | Maximum number of log lines retained in the in-memory ring buffer |
| `-v, --version` | — | `false` | Print `purr` version and exit |
| `-V, --version-verbose` | — | `false` | Print verbose version info (`purr`, OS/arch, `adb`) and exit |
| `-h, --help` | — | — | Print help information and exit |

## Search Query Syntax

Multiple space-separated terms are combined with logical **AND**:

| Syntax | Example | Behavior |
| --- | --- | --- |
| Fuzzy term | `actmgr` | SIMD fuzzy match (`nucleo-matcher`) across log line |
| Exact substring | `'NullPointer` or `"failed to bind"` | Case-sensitive/literal substring match |
| Tag filter | `tag:ActivityManager` | Match entries by log tag |
| PID filter | `pid:1234` | Match entries by process ID |
| Level filter | `level:E` or `level:warn` | Match entries by log severity (`V`/`D`/`I`/`W`/`E`/`F`) |
| Regex | `/timeout\|refused/` | Regular expression match |
| Negation | `!noisy`, `!tag:SurfaceFlinger` | Exclude entries matching the clause |

## Hotkeys

### General

| Key | Action |
| --- | --- |
| `Esc` / `Ctrl-C` | Close active modal, or exit `purr` cleanly |
| `F1` / `F2` / `F3` / `F4` | Switch stream level: Error / Warning / Info / Verbose |
| `F5` | Open device serial picker (`Enter` selects device) |
| `F6` | Open ADB shell command mode (`Enter` runs command on device; output is searchable) |

### Preview Window

| Key | Action |
| --- | --- |
| `Ctrl-P` | Toggle preview pane on/off |
| `F7` | Show instruction / hotkey preview |
| `F9` | Show surrounding context in the current stream level |
| `F10` | Show surrounding context in the full verbose stream |
| `Shift-Up` / `Shift-Down` | Scroll preview pane up/down by one line |
| `Home` / `End` | Scroll preview pane up/down by one page |

### Navigation, Sorting & Deduplication

| Key | Action |
| --- | --- |
| `Ctrl-S` | Toggle scroll lock (keeps cursor anchored to selected entry) |
| `Ctrl-F` | Jump to selected line (enables scroll lock and clears query) |
| `Ctrl-J` | Toggle sort order between Chronological (default) and Relevance |
| `Ctrl-U` | Toggle $O(1)$ Unique Mode (deduplicates repeated messages with repeat counts) |

### Query Shortcuts & History

| Key | Action |
| --- | --- |
| `Ctrl-Alt-S` | Add the selected line's `tag:<tag>` to the query |
| `Ctrl-Alt-D` | Toggle negated `!tag:<tag>` for the selected line in the query |
| `Ctrl-R` | Open persistent query history picker (`Enter` loads query) |
| `Alt-Shift-Up` / `Alt-Shift-Down` | Cycle through query history inline |

> Non-empty queries are automatically saved to your XDG state/data history file (with `0600` permissions on Unix) after remaining unchanged for 3.5 seconds.

### ADB Shorthands

| Key | Action |
| --- | --- |
| `Ctrl-T` | Trim logs in-memory to entries at or after the selected line (no `adb` restart) |
| `Ctrl-Alt-T` | Untrim logs, showing all buffered entries again |
| `Ctrl-W` | Wipe device logcat (`adb logcat -c`) and clear the in-memory buffer |

### Selection, Clipboard, Editor & Export

| Key | Action |
| --- | --- |
| `Tab` | Toggle multi-select on the current line |
| `Ctrl-Y` | Copy selected line(s) (or current line) to the clipboard |
| `Ctrl-V` | Open selected line(s) (or current line + context) in your text editor |
| `Ctrl-E` | Export currently filtered logs to a file |
| `Ctrl-\` | Copy device info markdown summary and capture a background `adb bugreport` |

## Environment Variables

| Variable | Description |
| --- | --- |
| `ANDROID_SERIAL` | Default target Android device serial (overridden by `-s/--serial`) |
| `PURR_ADB_PATH` | Path to the `adb` binary (overridden by `-A/--adb-path`) |
| `EDITOR_PURR`, `EDITOR`, `VISUAL` | Editor command for `Ctrl-V`, checked in that order (default: `vim`). Parsed directly without shell `eval`. |
| `COPY_PROGRAM` | Custom clipboard command (or `osc52` to force OSC-52). Parsed directly without shell `eval`. |
| `PURR_CLIPBOARD` | Set to `osc52` to always emit OSC-52 escape sequences directly to the terminal |

## Development

```bash
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

## Support & Contributing

If you've found a bug or have a feature request, please file an issue:

https://github.com/google/purr/issues

Patches are welcome! See [`docs/contributing.md`](docs/contributing.md) for contribution guidelines.

## License

```text
Copyright 2022 Google LLC

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    http://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```
