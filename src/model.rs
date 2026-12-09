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

/// A single parsed logcat (or ADB command output) line stored in `LogStore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    /// Monotonically increasing sequence ID assigned upon ingestion.
    pub id: u64,
    /// Logcat timestamp (e.g. `"04-19 14:23:01.123"`), if present.
    pub timestamp: Option<String>,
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
}

impl LogEntry {
    /// Constructs a `LogEntry` and automatically computes `dedup_hash`.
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
        let dedup_hash = compute_dedup_hash(level, &tag, &message);
        Self {
            id,
            timestamp,
            pid,
            tid,
            level,
            tag,
            message,
            raw,
            dedup_hash,
        }
    }

    /// Constructs an unstructured raw line entry (e.g., separator banners or ADB shell output).
    pub fn raw_line(id: u64, raw: String) -> Self {
        let message = raw.clone();
        Self::new(id, None, None, None, LogLevel::Unknown, String::new(), message, raw)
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
    LogBatch(Vec<LogEntry>),
    ConnectionChanged(ConnectionState),
    DevicesLoaded(Result<Vec<DeviceInfo>, String>),
    DeviceInfoLoaded(Result<DeviceInfo, String>),
    AdbCommandFinished(Result<AdbCommandResult, String>),
    BugreportFinished(Result<PathBuf, String>),
    LogcatCleared(Result<(), String>),
    PackagePidsResolved { package: String, pids: Vec<u32> },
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
}
