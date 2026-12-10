// Copyright 2026 Google LLC
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//      https://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

use std::fmt;
use std::path::PathBuf;

use chrono::{NaiveDate, NaiveDateTime, NaiveTime};
use clap::ValueEnum;
use crossterm::event::{KeyEvent, MouseEvent};
use serde::{Deserialize, Serialize};

/// Android logcat priority level, ordered from least to most severe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum LogLevel {
    Unknown,
    Verbose,
    Debug,
    Info,
    Warning,
    Error,
    Fatal,
}

impl LogLevel {
    /// Total number of `LogLevel` variants (used to size `StoreStats::level_counts`).
    pub const COUNT: usize = 7;

    /// Stable array index into [`StoreStats::level_counts`].
    pub const fn index(self) -> usize {
        match self {
            Self::Unknown => 0,
            Self::Verbose => 1,
            Self::Debug => 2,
            Self::Info => 3,
            Self::Warning => 4,
            Self::Error => 5,
            Self::Fatal => 6,
        }
    }

    /// Parses a single-character Android logcat priority token (`V`, `D`, `I`, `W`, `E`, `F`, `A`).
    pub fn from_char(c: char) -> Self {
        match c.to_ascii_uppercase() {
            'V' => Self::Verbose,
            'D' => Self::Debug,
            'I' => Self::Info,
            'W' => Self::Warning,
            'E' => Self::Error,
            'F' | 'A' => Self::Fatal,
            _ => Self::Unknown,
        }
    }

    /// Parses a level name or single letter (case-insensitive), used by `level:` query filters.
    pub fn from_filter_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "v" | "verbose" => Some(Self::Verbose),
            "d" | "debug" => Some(Self::Debug),
            "i" | "info" => Some(Self::Info),
            "w" | "warn" | "warning" => Some(Self::Warning),
            "e" | "err" | "error" => Some(Self::Error),
            "f" | "fatal" | "a" | "assert" => Some(Self::Fatal),
            _ => None,
        }
    }

    /// Returns the single-character logcat code.
    pub fn as_char(self) -> char {
        match self {
            Self::Verbose => 'V',
            Self::Debug => 'D',
            Self::Info => 'I',
            Self::Warning => 'W',
            Self::Error => 'E',
            Self::Fatal => 'F',
            Self::Unknown => '?',
        }
    }

    /// Returns a human-readable level label.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Verbose => "VERBOSE",
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warning => "WARN",
            Self::Error => "ERROR",
            Self::Fatal => "FATAL",
            Self::Unknown => "UNKNOWN",
        }
    }

    /// Returns `true` if this level should be visible under the given `StreamMode`.
    pub fn matches_stream(self, mode: StreamMode) -> bool {
        match mode {
            StreamMode::Error => matches!(self, Self::Error | Self::Fatal),
            StreamMode::Warning => matches!(self, Self::Warning | Self::Error | Self::Fatal),
            StreamMode::Info => {
                matches!(self, Self::Info | Self::Warning | Self::Error | Self::Fatal)
            }
            StreamMode::Verbose | StreamMode::AdbCommand => true,
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Deterministic 64-bit FNV-1a hash over `(level, tag, message)` for O(1) Unique Mode deduplication.
pub fn compute_dedup_hash(level: LogLevel, tag: &str, message: &str) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf29ce484222325;
    const FNV_PRIME: u64 = 0x00000100000001b3;

    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for &b in bytes {
            hash ^= u64::from(b);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
    };

    feed(&[level.as_char() as u8, 0]);
    feed(tag.as_bytes());
    feed(&[0]);
    feed(message.as_bytes());
    hash
}

fn strip_ansi_inner(input: &str, single_line: bool) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i >= bytes.len() {
                break;
            }
            match bytes[i] {
                // CSI: ESC [ (parameter/intermediate bytes 0x20..=0x3f)* final byte 0x40..=0x7e
                b'[' => {
                    i += 1;
                    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                }
                // OSC (ESC ]) and string sequences DCS/APC/PM/SOS (ESC P / _ / ^ / X)
                // terminated by BEL (0x07) or ST (ESC \)
                b']' | b'P' | b'_' | b'^' | b'X' => {
                    i += 1;
                    while i < bytes.len() {
                        if bytes[i] == 0x07 {
                            i += 1;
                            break;
                        }
                        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                }
                // Unknown 2-byte ESC sequence: advance by a full UTF-8 character so we never
                // land mid-codepoint on multi-byte sequences like `\x1bé`.
                _ => {
                    let step = input[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
                    i += step;
                }
            }
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if single_line {
            if matches!(ch, '\t' | '\r' | '\n') {
                out.push(' ');
            } else if !ch.is_control() {
                out.push(ch);
            }
        } else if ch == '\t' || !ch.is_control() {
            out.push(ch);
        }
    }

    out
}

/// Strips ANSI escape sequences (CSI, OSC, DCS/APC/PM/SOS, 2-byte ESC) and non-printable
/// ASCII/C1 control chars (preserving `\t`) so continuation messages and dedup hashes are
/// never polluted by terminal escape codes. UTF-8 safe for arbitrary byte sequences.
pub fn strip_ansi_and_controls(input: &str) -> String {
    strip_ansi_inner(input, false)
}

/// Strips ANSI escape sequences and control characters, replacing `\t`, `\r`, and `\n` with
/// spaces for safe single-line UI chrome (headers, toasts, pills).
pub fn strip_ansi_single_line(input: &str) -> String {
    strip_ansi_inner(input, true)
}

/// Parses an Android logcat timestamp (`MM-DD HH:MM:SS.mmm` or `YYYY-MM-DD HH:MM:SS.mmm`,
/// supporting 3..=9 fractional digits for `-v threadtime`, `-v usec`, and `-v nsec`)
/// into milliseconds since Unix epoch (using a fixed leap-year reference `2024` when year is
/// omitted so relative deltas across Feb 29 and month boundaries remain accurate).
pub fn parse_timestamp_ms(ts: &str) -> Option<i64> {
    let trimmed = ts.trim();
    let (date_part, time_part) = trimmed.split_once(' ')?;
    let time_part = time_part.trim_start();

    let (year, month, day) = match date_part.len() {
        5 => {
            // MM-DD
            let (m, d) = date_part.split_once('-')?;
            (2024i32, m.parse::<u32>().ok()?, d.parse::<u32>().ok()?)
        }
        10 => {
            // YYYY-MM-DD
            let mut it = date_part.split('-');
            let y = it.next()?.parse::<i32>().ok()?;
            let m = it.next()?.parse::<u32>().ok()?;
            let d = it.next()?.parse::<u32>().ok()?;
            if it.next().is_some() {
                return None;
            }
            (y, m, d)
        }
        _ => return None,
    };

    let (hms, frac) = time_part.split_once('.')?;
    let mut hms_it = hms.split(':');
    let hour = hms_it.next()?.parse::<u32>().ok()?;
    let min = hms_it.next()?.parse::<u32>().ok()?;
    let sec = hms_it.next()?.parse::<u32>().ok()?;
    if hms_it.next().is_some() {
        return None;
    }

    // Support 3..=9 fractional digits (millis / usec / nsec) by normalizing to milliseconds.
    if !(3..=9).contains(&frac.len()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let millis: u32 = frac[..3].parse().ok()?;

    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = NaiveTime::from_hms_milli_opt(hour, min, sec, millis)?;
    Some(NaiveDateTime::new(date, time).and_utc().timestamp_millis())
}

/// A single parsed logcat (or ADB command output) line stored in `LogStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Monotonically increasing sequence ID assigned upon ingestion.
    pub id: u64,
    /// Logcat timestamp (e.g. `"04-19 14:23:01.123"`), if present.
    pub timestamp: Option<String>,
    /// Pre-parsed millisecond timestamp for O(1) relative time-delta rendering (`Alt-T`).
    #[serde(default)]
    pub timestamp_ms: Option<i64>,
    /// Process ID, if present.
    pub pid: Option<u32>,
    /// Thread ID, if present.
    pub tid: Option<u32>,
    /// Parsed log priority level.
    pub level: LogLevel,
    /// Log tag (trimmed), empty if unstructured.
    pub tag: String,
    /// Log message payload.
    pub message: String,
    /// Original raw line text.
    pub raw: String,
    /// Precomputed hash of `(level, tag, message)` for O(1) Unique Mode.
    pub dedup_hash: u64,
    /// `true` when this line is a multiline stack-trace / continuation frame inheriting its
    /// parent entry's `(level, tag, pid, tid, timestamp)`.
    #[serde(default)]
    pub is_continuation: bool,
}

impl LogEntry {
    /// Constructs a `LogEntry` and automatically computes `dedup_hash` and `timestamp_ms`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        timestamp: Option<String>,
        pid: Option<u32>,
        tid: Option<u32>,
        level: LogLevel,
        tag: String,
        message: String,
        raw: String,
    ) -> Self {
        let timestamp_ms = timestamp.as_deref().and_then(parse_timestamp_ms);
        let dedup_hash = compute_dedup_hash(level, &tag, &message);
        Self {
            id,
            timestamp,
            timestamp_ms,
            pid,
            tid,
            level,
            tag,
            message,
            raw,
            dedup_hash,
            is_continuation: false,
        }
    }

    /// Constructs an unstructured raw line entry (e.g., separator banners or ADB shell output).
    /// Computes `dedup_hash` on ANSI/control-stripped text while preserving `raw`.
    pub fn raw_line(id: u64, raw: String) -> Self {
        let message = strip_ansi_and_controls(&raw);
        Self::new(
            id,
            None,
            None,
            None,
            LogLevel::Unknown,
            String::new(),
            message,
            raw,
        )
    }

    /// Constructs a continuation line (e.g., Java/Kotlin stack frame `\tat ...` or `Caused by:`)
    /// inheriting structured metadata from `parent` so `F1`–`F3`, `tag:`, `pid:`, and `--package`
    /// never drop stack traces. ANSI escape sequences and control bytes are stripped from
    /// `message` and `dedup_hash` while preserving `raw`.
    pub fn continuation_from(id: u64, parent: &LogEntry, raw: String) -> Self {
        let message = strip_ansi_and_controls(&raw);
        let dedup_hash = compute_dedup_hash(parent.level, &parent.tag, &message);
        Self {
            id,
            timestamp: parent.timestamp.clone(),
            timestamp_ms: parent.timestamp_ms,
            pid: parent.pid,
            tid: parent.tid,
            level: parent.level,
            tag: parent.tag.clone(),
            message,
            raw,
            dedup_hash,
            is_continuation: true,
        }
    }
}

/// Frequency counter for a single log tag, used by the Live Stats & Noisy-Tag Inspector (`F8`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagStat {
    pub tag: String,
    pub count: usize,
}

/// Real-time statistics snapshot produced by `LogStore::stats` for the `F8` Inspector modal.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct StoreStats {
    pub total: usize,
    pub max_lines: usize,
    /// Per-level counts indexed by [`LogLevel::index`].
    pub level_counts: [usize; LogLevel::COUNT],
    pub unique_templates: usize,
    /// Top-N noisiest tags sorted by count descending, then tag ascending.
    pub top_tags: Vec<TagStat>,
}

/// Built-in color theme names configurable via `config.toml` or `--theme`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ThemeName {
    #[default]
    Dark,
    Light,
    HighContrast,
    Solarized,
}

impl ThemeName {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
            Self::Solarized => "solarized",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Dark => Self::Light,
            Self::Light => Self::HighContrast,
            Self::HighContrast => Self::Solarized,
            Self::Solarized => Self::Dark,
        }
    }
}

impl fmt::Display for ThemeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A named reusable filter preset (built-in or defined in `~/.config/purr/config.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterPreset {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    pub query: String,
    /// Optional stream mode name (`"error"`, `"warn"`, `"info"`, `"verbose"`).
    #[serde(default)]
    pub stream: Option<String>,
}

/// Output format for filtered log exports (`Ctrl-E` / `Ctrl-Alt-E`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    #[default]
    Plain,
    Jsonl,
}

impl ExportFormat {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Plain => "log",
            Self::Jsonl => "jsonl",
        }
    }
}

/// ADB device connection state reported by `adb devices -l`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceState {
    Device,
    Offline,
    Unauthorized,
    Recovery,
    Sideload,
    Unknown(String),
}

impl DeviceState {
    pub fn from_adb_str(s: &str) -> Self {
        match s.trim() {
            "device" => Self::Device,
            "offline" => Self::Offline,
            "unauthorized" => Self::Unauthorized,
            "recovery" => Self::Recovery,
            "sideload" => Self::Sideload,
            other => Self::Unknown(other.to_owned()),
        }
    }

    pub fn as_str(&self) -> &str {
        match self {
            Self::Device => "device",
            Self::Offline => "offline",
            Self::Unauthorized => "unauthorized",
            Self::Recovery => "recovery",
            Self::Sideload => "sideload",
            Self::Unknown(s) => s.as_str(),
        }
    }
}

impl fmt::Display for DeviceState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Metadata describing an Android device discovered via `adb`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub state: DeviceState,
    pub model: Option<String>,
    pub sdk: Option<String>,
    pub fingerprint: Option<String>,
    pub product: Option<String>,
    pub gms_version: Option<String>,
}

impl DeviceInfo {
    pub fn new(serial: impl Into<String>, state: DeviceState) -> Self {
        Self {
            serial: serial.into(),
            state,
            model: None,
            sdk: None,
            fingerprint: None,
            product: None,
            gms_version: None,
        }
    }

    /// Formats a markdown-fenced device summary suitable for Ctrl-\ clipboard copy.
    pub fn format_clipboard_summary(&self) -> String {
        format!(
            "```\nSerial: {}\nModel: {}\nFingerprint: {}\nSDK Version: {}\nGMS Version: {}\n```",
            self.serial,
            self.model.as_deref().unwrap_or("unknown"),
            self.fingerprint.as_deref().unwrap_or("unknown"),
            self.sdk.as_deref().unwrap_or("unknown"),
            self.gms_version.as_deref().unwrap_or("unknown"),
        )
    }
}

/// Active log stream / view mode (F1-F4, F6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StreamMode {
    /// F1: Error & Fatal logs only.
    Error,
    /// F2: Warning, Error & Fatal logs.
    Warning,
    /// F3: Info, Warning, Error & Fatal logs.
    Info,
    /// F4: All log levels (default).
    Verbose,
    /// F6: Output of an `adb shell` command.
    AdbCommand,
}

impl StreamMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN",
            Self::Info => "INFO",
            Self::Verbose => "VERBOSE",
            Self::AdbCommand => "ADB CMD",
        }
    }

    /// Parses a stream mode name from config presets (case-insensitive).
    pub fn from_config_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "e" | "err" | "error" => Some(Self::Error),
            "w" | "warn" | "warning" => Some(Self::Warning),
            "i" | "info" => Some(Self::Info),
            "v" | "verbose" | "all" => Some(Self::Verbose),
            _ => None,
        }
    }
}

impl fmt::Display for StreamMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Search result ordering (Ctrl-J).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SortMode {
    /// Preserve logcat arrival order (default).
    Chronological,
    /// Rank by fuzzy match score descending, breaking ties chronologically.
    Relevance,
}

impl SortMode {
    pub fn toggle(self) -> Self {
        match self {
            Self::Chronological => Self::Relevance,
            Self::Relevance => Self::Chronological,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Chronological => "CHRONO",
            Self::Relevance => "RELEVANCE",
        }
    }
}

impl fmt::Display for SortMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Side/bottom preview pane mode (Ctrl-P, F7, F9, F10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PreviewMode {
    /// Preview pane hidden (Ctrl-P toggle or `-i`).
    Hidden,
    /// F7: Keyboard shortcut reference / instructions.
    Instructions,
    /// F9: Context lines around the selected entry in the current stream level.
    CurrentStreamContext,
    /// F10: Context lines around the selected entry in the full verbose stream.
    VerboseContext,
}

/// Result of executing a one-shot `adb shell` command in F6 mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdbCommandResult {
    pub command: String,
    pub stdout_lines: Vec<String>,
    pub stderr_lines: Vec<String>,
    pub exit_code: i32,
}

/// Severity level for transient status toast notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

/// Transient inline status toast rendered in the UI footer/header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    pub message: String,
    pub level: ToastLevel,
}

impl Toast {
    pub fn info(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            level: ToastLevel::Info,
        }
    }

    pub fn success(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            level: ToastLevel::Success,
        }
    }

    pub fn warning(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            level: ToastLevel::Warning,
        }
    }

    pub fn error(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            level: ToastLevel::Error,
        }
    }
}

/// Current status of the log source connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected(String),
    Reconnecting {
        serial: String,
        attempt: u32,
        last_error: Option<String>,
    },
    OfflineFile(String),
    Disconnected(String),
}

/// Unified event bus fed into the TUI event loop.
#[derive(Debug)]
pub enum AppEvent {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    LogBatch {
        stream_gen: u64,
        entries: Vec<LogEntry>,
    },
    ConnectionChanged {
        stream_gen: u64,
        state: ConnectionState,
    },
    DevicesLoaded(Result<Vec<DeviceInfo>, String>),
    DeviceInfoLoaded(Result<DeviceInfo, String>),
    AdbCommandFinished {
        req_id: u64,
        result: Result<AdbCommandResult, String>,
    },
    BugreportFinished(Result<PathBuf, String>),
    LogcatCleared {
        stream_gen: u64,
        result: Result<(), String>,
    },
    PackagePidsResolved {
        serial: String,
        package: String,
        pids: Vec<u32>,
    },
    Toast(Toast),
    Tick,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dedup_hash_ignores_timestamp_and_pid() {
        let a = LogEntry::new(
            1,
            Some("04-19 10:00:00.000".into()),
            Some(100),
            Some(101),
            LogLevel::Error,
            "MyTag".into(),
            "Something failed".into(),
            "raw1".into(),
        );
        let b = LogEntry::new(
            2,
            Some("04-19 10:05:00.999".into()),
            Some(200),
            Some(201),
            LogLevel::Error,
            "MyTag".into(),
            "Something failed".into(),
            "raw2".into(),
        );
        assert_eq!(a.dedup_hash, b.dedup_hash);

        let c = LogEntry::new(
            3,
            None,
            None,
            None,
            LogLevel::Warning,
            "MyTag".into(),
            "Something failed".into(),
            "raw3".into(),
        );
        assert_ne!(a.dedup_hash, c.dedup_hash);
    }

    #[test]
    fn stream_mode_filtering() {
        assert!(LogLevel::Error.matches_stream(StreamMode::Error));
        assert!(LogLevel::Fatal.matches_stream(StreamMode::Error));
        assert!(!LogLevel::Warning.matches_stream(StreamMode::Error));
        assert!(LogLevel::Warning.matches_stream(StreamMode::Warning));
        assert!(LogLevel::Info.matches_stream(StreamMode::Info));
        assert!(!LogLevel::Debug.matches_stream(StreamMode::Info));
        assert!(LogLevel::Verbose.matches_stream(StreamMode::Verbose));
    }

    #[test]
    fn parse_timestamp_ms_handles_short_and_year_formats() {
        let t1 = parse_timestamp_ms("04-19 10:00:00.125").unwrap();
        let t2 = parse_timestamp_ms("04-19 10:00:01.625").unwrap();
        assert_eq!(t2 - t1, 1500);

        let y1 = parse_timestamp_ms("2026-04-19 23:59:59.500").unwrap();
        let y2 = parse_timestamp_ms("2026-04-20 00:00:00.750").unwrap();
        assert_eq!(y2 - y1, 1250);

        // Microseconds (6 digits) and nanoseconds (9 digits)
        let u1 = parse_timestamp_ms("04-19 10:00:00.125999").unwrap();
        let n1 = parse_timestamp_ms("04-19 10:00:00.125999888").unwrap();
        assert_eq!(u1, t1);
        assert_eq!(n1, t1);

        assert!(parse_timestamp_ms("not-a-timestamp").is_none());
    }

    #[test]
    fn continuation_inherits_parent_metadata_and_strips_ansi() {
        let parent = LogEntry::new(
            1,
            Some("04-19 10:00:00.000".into()),
            Some(4242),
            Some(4243),
            LogLevel::Error,
            "AndroidRuntime".into(),
            "java.lang.NullPointerException".into(),
            "04-19 10:00:00.000  4242  4243 E AndroidRuntime: java.lang.NullPointerException"
                .into(),
        );
        let cont = LogEntry::continuation_from(
            2,
            &parent,
            "\x1b[31m\tat com.example.Main.run(Main.kt:12)\x1b[0m".into(),
        );
        let cont_plain =
            LogEntry::continuation_from(3, &parent, "\tat com.example.Main.run(Main.kt:12)".into());
        assert!(cont.is_continuation);
        assert_eq!(cont.level, LogLevel::Error);
        assert_eq!(cont.tag, "AndroidRuntime");
        assert_eq!(cont.pid, Some(4242));
        assert_eq!(cont.tid, Some(4243));
        assert_eq!(cont.timestamp_ms, parent.timestamp_ms);
        assert_eq!(cont.message, "\tat com.example.Main.run(Main.kt:12)");
        assert_eq!(cont.dedup_hash, cont_plain.dedup_hash);
        assert!(cont.level.matches_stream(StreamMode::Error));
    }

    #[test]
    fn strip_ansi_handles_utf8_esc_and_dcs_apc_without_panicking() {
        assert_eq!(strip_ansi_and_controls("\x1béhello"), "hello");
        assert_eq!(
            strip_ansi_and_controls("before\x1bP1$r0m\x1b\\mid\x1b_apc\x1b\\after"),
            "beforemidafter"
        );
        assert_eq!(
            strip_ansi_single_line("\x1b[31merr\tline\r\nnext\x1b[0m"),
            "err line  next"
        );
        let a = LogEntry::raw_line(1, "\x1b[32mhello\x1b[0m".into());
        let b = LogEntry::raw_line(2, "hello".into());
        assert_eq!(a.dedup_hash, b.dedup_hash);
    }
}
