# Changelog

All notable changes to `purr` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [3.0.0] - 2026-12-10

Complete rewrite of `purr` from Zsh + `fzf` + Perl into a single, cross-platform native Rust binary (`ratatui` + `crossterm` + `tokio`).

### Breaking Changes

- **`-f` flag repurposed**: `-f` / `--file <FILE>` now opens an offline logcat file (`.log`, `.txt`, `.gz`, or Android `bugreport-*.zip`, or `-` for stdin) instead of passing custom `fzf` arguments. `fzf` is no longer used.
- **Dropped runtime dependencies**: `zsh`, `fzf`, `perl`, and the bundled `osc52_copy` helper script are no longer required. Only `adb` is needed for live device streaming (offline files and piped stdin require zero external dependencies).
- **Removed legacy debug flags**: `-D` (custom temp dir) and `-X` (skip `fzf`) have been removed; use `-A` / `--adb-path` for custom/mock `adb` binaries.
- **`-v` version output format**: Prints `purr 3.0.0` (previously bare `2.0.5`).
- **`Home` / `End` navigation**: Unmodified `Home` / `End` now jump to the top/bottom of the log list; preview pane top/bottom and page scrolling use `Shift-Home` / `Shift-End` and `Shift-PageUp` / `Shift-PageDown`.
- **Bugreport filename format**: Saved under `$TMPDIR` as `bugreport_<model>_<serial>_<YYYYMMDD_HHMMSS>.zip` with sanitized filename components.

### Added

- **Single native binary & cross-platform support**: Native builds for Linux (`x86_64`, `aarch64`), macOS (Intel & Apple Silicon), and Windows (`x86_64`).
- **Fast substring, SIMD fuzzy & structured search**:
  - Case-insensitive exact substring matching by default (matching `purr` v2's `fzf --exact`).
  - Opt-in SIMD fuzzy matching via `~term` (and `!~term`) powered by `nucleo-matcher`.
  - `|` OR combinator and `^`/`$` prefix/suffix anchors.
  - Structured filters: `tag:`, `pid:`, `tid:`, `level:`, `>=W`, `'exact`, `"quoted phrase"`, `!negation`, and `/regex/[ims]`.
  - Live inline search match highlighting in the log viewport.
- **$O(1)$ Unique Mode (`Ctrl-U`)**: Instant in-memory hash-based deduplication with `[×N]` repeat counts, achieving >1M lines/sec end-to-end throughput (fixes Issue #10).
- **Multiline stack-trace awareness**: Continuation lines (`\tat ...`, `Caused by: ...`, `... N more`) inherit their parent entry's level, tag, PID/TID, and timestamp so filtering never orphans stack frames.
- **Redesigned TUI**: Full-width aligned columns by default, bottom-split `F9`/`F10` context preview, right-edge scrollbars, `F7`/`?` two-column help modal, `NO_COLOR` support, and dedicated status/key-hint bars.
- **Live Stats & Noisy-Tag Inspector (`F8`)**: Real-time `F/E/W/I/D/V` counts, ingestion rate, ring-buffer usage, and Top-N tags with one-key include (`Enter`) and exclude (`!`/`d`) filtering.
- **Navigation, Bookmarks & Display toggles**:
  - Bookmarks (`Ctrl-B`, `Alt-,` / `Alt-.`, with `Alt-]` alias) and Error/Fatal jump (`Alt-E`, `Alt-Shift-E`).
  - Soft line wrap (`Alt-W`), relative inter-line time deltas (`Alt-T`), color theme cycling (`Alt-C`), and mouse capture toggle (`Alt-M`).
- **Themes, Filter Presets & TOML configuration**:
  - Four built-in themes (`dark`, `light`, `high-contrast`, `solarized`) via `--theme` / `Alt-C`.
  - Built-in Android debugging presets (`crashes`, `anr`, `gc`, `oom`, `strictmode`) plus custom `[[presets]]` via `--preset` / `Alt-P`.
  - Optional `~/.config/purr/config.toml` (or `$PURR_CONFIG`).
- **Offline files & piped stdin**: Direct support for `.log`, `.txt`, `.gz`, Android `bugreport-*.zip`, and piped `stdin` (`adb logcat -d | purr` and live streaming `adb logcat | purr`).
- **App package filtering & log export**: `--package <name>` live PID filtering, plus filtered log export in plain text (`Ctrl-E`) and JSONL (`Ctrl-Alt-E`, `--export-format`).
- **Built-in clipboard & OSC-52**: Auto-detects `pbcopy`, `wl-copy`, `xclip`, `xsel`, and `clip`, with built-in OSC-52 fallback (including `tmux` and GNU `screen` DCS passthrough).
- **CI/CD & Packaging**: GitHub Actions CI across Linux/macOS/Windows with headless PTY E2E tests, plus tagged GitHub Releases (`v*` and `X.Y.Z`) with prebuilt archives, `.deb` packages, `SHA256SUMS.txt`, and ready-to-submit Homebrew `purr.rb` (closes Issue #2).

### Security & Reliability

- Eliminated all host-shell `eval` and `sh -c` invocations across `adb shell` (`F6`), `$EDITOR` (`Ctrl-V`), clipboard (`Ctrl-Y`), and bugreport capture (`Ctrl-\`).
- Added strict allowlist validation for bugreport filenames, `-T` reconnect timestamps, and `--package` names to prevent path traversal and flag injection.
- Replaced raw ANSI passthrough with a safe SGR-only parser that strips non-SGR CSI/OSC terminal escape sequences from untrusted logs.
- Enforced `0600` file / `0700` directory permissions on Unix for persistent XDG query history, with atomic writes and flush-on-exit.
- Single-stream `adb logcat` ingestion with bounded exponential-backoff auto-reconnect and boundary-timestamp deduplication on `-T` resumes.
