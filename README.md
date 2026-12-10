# purr

[![CI](https://github.com/google/purr/actions/workflows/ci.yml/badge.svg)](https://github.com/google/purr/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/License-Apache_2.0-blue.svg)](LICENSE)

`purr` is a fast, single-binary terminal UI (TUI) for viewing, filtering, and searching Android `logcat` streams and offline log files.

## Motivation

While Android Studio's logcat viewer works well for single-app development, it breaks down over SSH, in terminal-only workflows, or when switching rapidly across multiple devices. Dropping back to raw `adb logcat | grep` quickly becomes tedious and hard to navigate.

`purr` brings an interactive, keyboard-driven logcat experience directly to your terminal — capable of searching hundreds of thousands of lines in milliseconds while staying lightweight and self-contained.

> *Note: The demo videos below were recorded on `purr` v2; v3 introduces a redesigned native Rust TUI with full-width aligned columns, bottom-split context preview, and live stats while preserving the same workflows.*

Purr can be used for simple app debugging, providing a faster interface than standard Logcat:

https://github.com/google/purr/assets/126256142/527bb85d-bf50-4ea8-b74f-7751098a3162

For more complex diagnosis, `purr` shines at quickly jumping around and isolating relevant logs:

https://github.com/google/purr/assets/126256142/fa490ac4-4f20-4049-87df-ffb2b10c3fb2

It also includes an `adb shell` command mode so you can search directly through `dumpsys` and other device command output:

https://github.com/google/purr/assets/126256142/fb41ec9d-f5a7-43be-98be-9d04ed7b536e

## What's New in v3.0

`purr` v3.0 is a complete rewrite in Rust:

- **Single native binary, zero runtime dependencies beyond `adb`**: No more `zsh`, `fzf`, `perl`, or external `osc52` helper scripts.
- **Cross-platform**: Runs natively on Linux, macOS, and Windows.
- **Fast substring, SIMD fuzzy & structured search with match highlighting**: Case-insensitive exact substring matching by default (like `purr` v2's `--exact`), opt-in SIMD fuzzy search (`~term` via `nucleo-matcher`), `|` OR and `^`/`$` anchors, structured filters (`tag:`, `pid:`, `tid:`, `level:`, `"phrase"`, `!negation`, `/regex/i`), and live inline match highlighting.
- **Multiline stack-trace awareness**: Continuation lines (Java/Kotlin exceptions, `at ...`, `Caused by:`) stay grouped with their parent entry so filtering and jumping never lose stack context.
- **$O(1)$ Unique Mode (`Ctrl-U`)**: Instant in-memory log deduplication with repeat counts (fixes Issue #10).
- **Live Stats & Noisy-Tag Inspector (`F8`)**: Real-time level counts, ingestion rate, ring-buffer usage, and Top-N tags with one-key include/exclude filtering.
- **Bookmarks, Error Jump & Relative Time Deltas**: Bookmark key lines (`Ctrl-B`), jump across bookmarks (`Alt-,` / `Alt-.`) and errors (`Alt-E`), toggle `+12ms` inter-line deltas (`Alt-T`), and soft-wrap long lines (`Alt-W`).
- **Themes, Presets & TOML Config**: Built-in themes (`dark`, `light`, `high-contrast`, `solarized`), built-in Android debugging presets (`crashes`, `anr`, `gc`, `oom`, `strictmode`), and `~/.config/purr/config.toml`.
- **Offline files, `.gz`, Android `bugreport-*.zip` & piped stdin**: Inspect plain logs, gzipped logs, or full Android bugreport zips with `purr -f`, or pipe streams via `adb logcat -d | purr` (and live streaming `adb logcat | purr`).
- **Built-in clipboard & OSC-52**: Auto-detects `pbcopy`, `wl-copy`, `xclip`, and `xsel`, with built-in OSC-52 fallback (including `tmux`/`screen` DCS wrapping).
- **App package filtering & log export**: Scope live logs with `--package com.example.app`, and export filtered views as plain text (`Ctrl-E`) or JSONL (`Ctrl-Alt-E`).

> **Upgrading from v2:** `purr` v3 is a standalone Rust binary — `zsh`, `fzf`, `perl`, and the `osc52_copy` helper are no longer required. Note that `-f` now means `--file <FILE>` (open an offline `.log`, `.txt`, `.gz`, or Android `bugreport-*.zip`) instead of passing custom `fzf` flags. See [`CHANGELOG.md`](CHANGELOG.md) for the full list of changes.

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

# Start with an initial query or built-in preset
purr -q "tag:ActivityManager !noisy"
purr --preset crashes

# Filter live logs to a specific Android package
purr --package com.example.app

# Inspect an offline logcat file, gzip archive, or Android bugreport zip
purr -f logcat.txt
purr -f logcat.txt.gz
purr -f bugreport-pixel-2026-01-01.zip

# Pipe logs from stdin (snapshot or live streaming)
adb logcat -d | purr
adb logcat | purr
```

### CLI Flags

| Flag | Env Var | Default | Description |
| --- | --- | --- | --- |
| `-q, --query <QUERY>` | — | `""` | Initial search query string upon launch |
| `-i, --no-instructions` | — | `false` | Kept for v2 compatibility (no-op; full-width logs are shown by default) |
| `-a, --adb-args <ADB_ARGS>` | — | — | Extra arguments passed to `adb logcat` (space-delimited or repeatable) |
| `-A, --adb-path <ADB_PATH>` | `PURR_ADB_PATH` | `adb` | Path to the `adb` binary (useful for custom SDKs or mock `adb` in tests) |
| `-s, --serial <SERIAL>` | `ANDROID_SERIAL` | — | Target Android device serial |
| `-f, --file <FILE>` | — | — | Read logs from an offline logcat file (`.log`, `.txt`, `.gz`, or Android `bugreport-*.zip`) |
| `--package <PACKAGE>` | — | — | Filter logs to a specific Android package name (resolves PIDs via `pidof`) |
| `--max-lines <MAX_LINES>` | — | `500000` | Maximum number of log lines retained in the in-memory ring buffer |
| `--theme <THEME>` | — | `dark` | Color theme override (`dark`, `light`, `high-contrast`, `solarized`) |
| `--preset <PRESET>` | — | — | Apply a named filter preset on startup (built-in or from `config.toml`) |
| `--export-format <FORMAT>` | — | `plain` | Default export format for `Ctrl-E` (`plain` or `jsonl`) |
| `-v, --version` | — | `false` | Print `purr` version and exit |
| `-V, --version-verbose` | — | `false` | Print verbose version info (`purr`, OS/arch, `adb`) and exit |
| `-h, --help` | — | — | Print help information and exit |

## Configuration (`config.toml`)

`purr` optionally reads defaults and custom filter presets from `~/.config/purr/config.toml` (or `$XDG_CONFIG_HOME/purr/config.toml`, or an explicit path via `$PURR_CONFIG`). CLI flags override values from `config.toml`.

```toml
# UI theme: "dark" | "light" | "high-contrast" | "solarized"
theme = "dark"

# Ring-buffer capacity and view defaults
max_lines = 500000
line_wrap = false
relative_time = false
mouse_enabled = false
export_format = "plain" # "plain" | "jsonl"

# Custom filter presets (merged with built-ins: crashes, anr, gc, oom, strictmode)
[[presets]]
name = "network"
description = "OkHttp and Cronet requests"
query = "/OkHttp|Cronet/i"
stream = "info"

[[presets]]
name = "crashes"
description = "Override built-in crashes preset"
query = '/FATAL\s+EXCEPTION|AndroidRuntime/i'
stream = "error"
```

## Search Query Syntax

Multiple space-separated terms are combined with logical **AND**, and matching spans are highlighted directly in the log viewport:

| Syntax | Example | Behavior |
| --- | --- | --- |
| Substring term (default) | `NullPointer`, `'exact`, `"failed to bind"` | Case-insensitive exact substring match (like `purr` v2 `--exact`) |
| Prefix / suffix anchor | `^FATAL`, `timeout$` | Anchor match to start (`^`) or end (`$`) of message/line |
| Logical OR | `crash \| anr` | Match either left or right clause (`\|` operator) |
| Fuzzy term | `~actmgr` | Opt-in SIMD fuzzy match (`nucleo-matcher`) across log line |
| Tag filter | `tag:ActivityManager` | Match entries by log tag (supports `tag:"My Tag"`) |
| PID / TID filter | `pid:1234`, `tid:5678` | Match entries by process ID or thread ID |
| Level filter | `level:E`, `level:warn`, `>=W` | Match entries by log severity (`V`/`D`/`I`/`W`/`E`/`F`) |
| Regex | `/timeout\|refused/i` | Regular expression match (optional `i`/`m`/`s` flags) |
| Negation | `!noisy`, `!~actmgr`, `!tag:SurfaceFlinger` | Exclude entries matching the clause |

## Hotkeys

### General & Modals

| Key | Action |
| --- | --- |
| `Esc` | Close active modal, or exit `purr` cleanly |
| `Ctrl-C` | Always exit `purr` cleanly |
| `F1` / `F2` / `F3` / `F4` | Switch stream level: Error / Warning / Info / Verbose |
| `Alt-D` | Toggle `level:debug` filter in the query |
| `F5` | Open device serial picker (`Enter` selects device) |
| `F6` | Open ADB shell command mode (`Enter` runs command on device; `Ctrl-H` fetches `--help`) |
| `F7` / `?` | Show keybindings & query syntax help (`?` opens full help modal when query is empty) |
| `F8` | Open Live Stats & Noisy-Tag Inspector (`Enter` adds `tag:<name>`, `!`/`d` excludes `!tag:<name>`) |
| `Alt-P` | Open Filter Presets picker (`Enter` applies preset query & stream) |

### Preview Window & Display

| Key | Action |
| --- | --- |
| `Ctrl-P` | Toggle preview pane on/off |
| `F9` | Show surrounding context in the current stream level |
| `F10` | Show surrounding context in the full verbose stream |
| `Shift-Up` / `Shift-Down` | Scroll preview pane up/down by one line |
| `Shift-PageUp` / `Shift-PageDown` | Scroll preview pane up/down by 10 lines (`Shift-Home` / `Shift-End` jump to top/bottom) |
| `Shift-Left` / `Shift-Right` | Scroll long log messages horizontally (gutter & tag stay pinned) |
| `Alt-W` | Toggle soft line wrap for long log lines |
| `Alt-T` | Toggle relative time-delta column (`+12ms`, `+1.4s`) |
| `Alt-C` | Cycle color theme (`dark` → `light` → `high-contrast` → `solarized`) |
| `Alt-M` | Toggle mouse capture (scroll & click-to-select vs native terminal text selection) |

### Navigation, Bookmarks, Sorting & Deduplication

| Key | Action |
| --- | --- |
| `Ctrl-S` | Toggle scroll lock (keeps cursor anchored to selected entry) |
| `Ctrl-F` | Jump to selected line (enables scroll lock and clears query) |
| `Ctrl-J` | Toggle sort order between Chronological (default) and Relevance |
| `Ctrl-U` | Toggle $O(1)$ Unique Mode (deduplicates repeated messages with repeat counts) |
| `Ctrl-B` | Toggle bookmark on the current log entry |
| `Alt-,` / `Alt-.` | Jump to previous / next bookmarked entry (`Alt-]` also works for next) |
| `Alt-E` / `Alt-Shift-E` | Jump to next / previous `Error` or `Fatal` entry |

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
| `Ctrl-E` | Export currently filtered logs (uses `--export-format` / `config.toml`, default plain text) |
| `Ctrl-Alt-E` | Export currently filtered logs as JSONL (`.jsonl`) |
| `Ctrl-\` | Copy device info markdown summary and capture a background `adb bugreport` |

## Environment Variables

| Variable | Description |
| --- | --- |
| `ANDROID_SERIAL` | Default target Android device serial (overridden by `-s/--serial`) |
| `PURR_ADB_PATH` | Path to the `adb` binary (overridden by `-A/--adb-path`) |
| `PURR_CONFIG` | Explicit path to `config.toml` (overrides `~/.config/purr/config.toml`) |
| `EDITOR_PURR`, `EDITOR`, `VISUAL` | Editor command for `Ctrl-V`, checked in that order (default: `vim`). Parsed directly without shell `eval`. |
| `COPY_PROGRAM` | Custom clipboard command (or `osc52` to force OSC-52). Parsed directly without shell `eval`. |
| `PURR_CLIPBOARD` | Set to `osc52` to always emit OSC-52 escape sequences directly to the terminal |
| `NO_COLOR` | When set and non-empty, disables all ANSI colors per [no-color.org](https://no-color.org) |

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
Copyright 2022-2026 Google LLC

Licensed under the Apache License, Version 2.0 (the "License");
you may not use this file except in compliance with the License.
You may obtain a copy of the License at

    https://www.apache.org/licenses/LICENSE-2.0

Unless required by applicable law or agreed to in writing, software
distributed under the License is distributed on an "AS IS" BASIS,
WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
See the License for the specific language governing permissions and
limitations under the License.
```
