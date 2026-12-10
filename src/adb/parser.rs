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

//! Parsers for Android `logcat -v threadtime` / `year,threadtime`, `adb devices -l`,
//! `dumpsys package`, and `pidof` outputs.

use std::borrow::Cow;

use crate::model::{DeviceInfo, DeviceState, LogEntry, LogLevel};

/// Strips ANSI escape sequences (CSI, OSC, DCS/APC/PM/SOS string sequences, and 2-byte ESC
/// sequences) from `input`. Always advances on valid UTF-8 char boundaries (never panics on
/// `ESC` followed by a multi-byte UTF-8 character). Zero-allocation fast path when no ESC
/// (`0x1b`) byte is present.
pub fn strip_ansi(input: &str) -> Cow<'_, str> {
    if !input.as_bytes().contains(&0x1b) {
        return Cow::Borrowed(input);
    }

    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    let mut last_copy = 0;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if last_copy < i {
                out.push_str(&input[last_copy..i]);
            }
            i += 1;
            if i >= bytes.len() {
                last_copy = i;
                break;
            }
            match bytes[i] {
                // CSI: ESC [ <parameter/intermediate bytes 0x20..=0x3F>* <final byte 0x40..=0x7E>
                b'[' => {
                    i += 1;
                    while i < bytes.len() && (0x20..=0x3f).contains(&bytes[i]) {
                        i += 1;
                    }
                    if i < bytes.len() && (0x40..=0x7e).contains(&bytes[i]) {
                        i += 1;
                    }
                }
                // OSC (ESC ]), DCS (ESC P), APC (ESC _), PM (ESC ^), SOS (ESC X):
                // terminated by BEL (0x07) or ST (ESC \) or end-of-string.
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
                // Simple 2-byte escape sequence (UTF-8 char-boundary safe!).
                _ => {
                    let step = input[i..].chars().next().map_or(1, char::len_utf8);
                    i += step;
                }
            }
            last_copy = i;
        } else {
            i += 1;
        }
    }

    if last_copy < bytes.len() {
        out.push_str(&input[last_copy..]);
    }
    Cow::Owned(out)
}

/// Strips ANSI escape sequences and C0/C1 control characters (`\x00-\x08`, `\x0b-\x1f`, `\x7f`,
/// `\u{0080}-\u{009f}`; also `\t` when `preserve_tab` is `false`).
pub(crate) fn sanitize_control_chars(input: &str, preserve_tab: bool) -> String {
    let clean = strip_ansi(input);
    clean
        .chars()
        .filter(|&c| {
            if c == '\t' {
                return preserve_tab;
            }
            !c.is_control()
        })
        .collect()
}

/// Stateful line parser for Android `logcat -v threadtime` / `-v year,threadtime` / `-v uid`
/// streams with multiline stack-trace / continuation awareness.
///
/// When a non-empty, non-banner line does not match the threadtime header format and a
/// previously parsed parent entry exists, it is emitted via [`LogEntry::continuation_from`]
/// so stack frames (`\tat ...`, `Caused by: ...`, `... N more`) inherit the parent's
/// `(level, tag, pid, tid, timestamp)` and are never dropped by `F1`–`F3`, `tag:`, `pid:`,
/// or `--package` filters. Logcat banners (`--------- ...`) and blank lines reset the parent.
#[derive(Debug, Default, Clone)]
pub struct LogcatLineParser {
    last_parent: Option<LogEntry>,
}

impl LogcatLineParser {
    /// Creates a fresh stateful logcat line parser with no parent context.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets any tracked parent entry (e.g., on stream reconnect or buffer clear).
    pub fn reset(&mut self) {
        self.last_parent = None;
    }

    /// Parses a single line, attaching non-empty, non-banner continuation lines to the
    /// most recent structured parent entry.
    pub fn parse_line(&mut self, raw: &str, id: u64) -> LogEntry {
        let clean = strip_ansi(raw);
        let clean_str = clean.as_ref();

        if let Some(parsed) = parse_threadtime_clean(clean_str) {
            let entry = LogEntry::new(
                id,
                Some(parsed.timestamp),
                Some(parsed.pid),
                Some(parsed.tid),
                parsed.level,
                parsed.tag,
                parsed.message,
                raw.to_owned(),
            );
            self.last_parent = Some(entry.clone());
            return entry;
        }

        if clean_str.starts_with("--------- ") || clean_str.trim().is_empty() {
            self.last_parent = None;
            return LogEntry::raw_line(id, raw.to_owned());
        }

        if let Some(ref parent) = self.last_parent {
            return LogEntry::continuation_from(id, parent, raw.to_owned());
        }

        LogEntry::raw_line(id, raw.to_owned())
    }
}

/// Parses a sequence of logcat lines with multiline stack-trace awareness, assigning
/// 1-based monotonic IDs.
pub fn parse_logcat_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> Vec<LogEntry> {
    let mut parser = LogcatLineParser::new();
    lines
        .into_iter()
        .enumerate()
        .map(|(idx, raw)| parser.parse_line(raw, (idx as u64) + 1))
        .collect()
}

/// Parses a single Android `logcat -v threadtime` (or `-v year,threadtime`) line into a [`LogEntry`].
///
/// Strips ANSI escape codes when extracting structured fields while preserving `raw` verbatim.
/// Falls back to [`LogEntry::raw_line`] for banner lines, continuation lines, empty lines,
/// or malformed input. Computes `dedup_hash` automatically via [`LogEntry::new`].
pub fn parse_logcat_line(raw: &str, id: u64) -> LogEntry {
    let clean = strip_ansi(raw);
    if let Some(parsed) = parse_threadtime_clean(clean.as_ref()) {
        return LogEntry::new(
            id,
            Some(parsed.timestamp),
            Some(parsed.pid),
            Some(parsed.tid),
            parsed.level,
            parsed.tag,
            parsed.message,
            raw.to_owned(),
        );
    }
    LogEntry::raw_line(id, raw.to_owned())
}

struct ParsedThreadtime {
    timestamp: String,
    pid: u32,
    tid: u32,
    level: LogLevel,
    tag: String,
    message: String,
}

fn parse_level_token(tok: &str) -> Option<LogLevel> {
    if tok.len() != 1 {
        return None;
    }
    let level = LogLevel::from_char(tok.chars().next()?);
    if level == LogLevel::Unknown {
        None
    } else {
        Some(level)
    }
}

fn parse_threadtime_clean(line: &str) -> Option<ParsedThreadtime> {
    if line.is_empty() || line.starts_with("--------- ") {
        return None;
    }

    let (date_tok, rest) = split_next_token(line)?;
    if !is_valid_date_token(date_tok) {
        return None;
    }

    let (time_tok, rest) = split_next_token(rest)?;
    if !is_valid_time_token(time_tok) {
        return None;
    }

    let (tok1, rest1) = split_next_token(rest)?;
    let (tok2, rest2) = split_next_token(rest1)?;
    let (tok3, rest3) = split_next_token(rest2)?;

    // Standard `threadtime`: `<date> <time> <pid> <tid> <L> <tag>: <msg>`
    // Dumpstate `-v uid`:    `<date> <time> <uid> <pid> <tid> <L> <tag>: <msg>`
    let (pid, tid, level, after_level) = if let (Ok(pid), Ok(tid), Some(level)) = (
        tok1.parse::<u32>(),
        tok2.parse::<u32>(),
        parse_level_token(tok3),
    ) {
        (pid, tid, level, rest3)
    } else {
        let pid: u32 = tok2.parse().ok()?;
        let tid: u32 = tok3.parse().ok()?;
        let (level_tok, rest4) = split_next_token(rest3)?;
        let level = parse_level_token(level_tok)?;
        (pid, tid, level, rest4)
    };

    // Standard `threadtime` places a single space after the level letter before the tag field.
    let tag_and_msg = after_level.strip_prefix(' ').unwrap_or(after_level);
    let (raw_tag, raw_message) = split_tag_and_message(tag_and_msg)?;

    let tag = sanitize_control_chars(raw_tag, false);
    let message = sanitize_control_chars(raw_message, true);
    let timestamp = format!("{date_tok} {time_tok}");
    Some(ParsedThreadtime {
        timestamp,
        pid,
        tid,
        level,
        tag,
        message,
    })
}

/// Splits off the next whitespace-delimited token, returning `(token, remainder_after_token)`
/// where `remainder_after_token` still begins with the delimiter whitespace (if any).
fn split_next_token(s: &str) -> Option<(&str, &str)> {
    let trimmed = s.trim_start_matches(|c: char| c == ' ' || c == '\t');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.find(|c: char| c == ' ' || c == '\t') {
        Some(idx) => Some((&trimmed[..idx], &trimmed[idx..])),
        None => Some((trimmed, "")),
    }
}

/// Validates `MM-DD` or `YYYY-MM-DD`.
fn is_valid_date_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    match b.len() {
        5 => {
            b[2] == b'-'
                && b[0..2].iter().all(u8::is_ascii_digit)
                && b[3..5].iter().all(u8::is_ascii_digit)
        }
        10 => {
            b[4] == b'-'
                && b[7] == b'-'
                && b[0..4].iter().all(u8::is_ascii_digit)
                && b[5..7].iter().all(u8::is_ascii_digit)
                && b[8..10].iter().all(u8::is_ascii_digit)
        }
        _ => false,
    }
}

/// Validates `HH:MM:SS.mmm` (also accepting microsecond/nanosecond fractional digits 3..=9).
fn is_valid_time_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.len() < 12 || b.len() > 18 {
        return false;
    }
    b[2] == b':'
        && b[5] == b':'
        && b[8] == b'.'
        && b[0..2].iter().all(u8::is_ascii_digit)
        && b[3..5].iter().all(u8::is_ascii_digit)
        && b[6..8].iter().all(u8::is_ascii_digit)
        && b[9..].iter().all(u8::is_ascii_digit)
}

/// Splits `Tag   : message` while gracefully handling colons inside tags, short tags ending
/// in `:` (e.g. `Foo:    : msg` -> tag `"Foo:"`), and colons in messages.
fn split_tag_and_message(s: &str) -> Option<(&str, &str)> {
    // Prefer the canonical threadtime `": "` delimiter so tags like `My:Tag  : msg: 1`
    // split cleanly at the padded `": "` boundary rather than the colon inside `My:Tag`.
    if let Some(idx) = s.find(": ") {
        let before = &s[..idx];
        let rest = &s[idx + 2..];
        // Handle short tags ending in `:` padded by `%-8s: ` (e.g. `Foo:    : msg` or `FooBar: : msg`):
        // if the char immediately before `:` is non-space and the remainder is spaces followed by
        // `": "` (or trailing `":"`), advance to that real delimiter.
        let prev_is_non_space = before.as_bytes().last().is_some_and(|&b| b != b' ');
        if prev_is_non_space {
            let trimmed_rest = rest.trim_start_matches(' ');
            if let Some(msg) = trimmed_rest.strip_prefix(": ") {
                let pad_len = rest.len() - trimmed_rest.len();
                let tag = s[..idx + 2 + pad_len].trim();
                return Some((tag, msg));
            }
            if trimmed_rest == ":" {
                let pad_len = rest.len() - trimmed_rest.len();
                let tag = s[..idx + 2 + pad_len].trim();
                return Some((tag, ""));
            }
        }
        return Some((before.trim(), rest));
    }

    // Empty message where trailing space after `:` was stripped (e.g. `My:Tag:` or `MyTag:`).
    if let Some(before) = s.strip_suffix(':') {
        return Some((before.trim(), ""));
    }

    // Compact `Tag:message` without space after colon.
    if let Some(idx) = s.find(':') {
        let tag = s[..idx].trim();
        let msg = &s[idx + 1..];
        return Some((tag, msg));
    }

    None
}

/// Parses `adb devices -l` stdout into a list of [`DeviceInfo`], sorted by `serial`.
pub fn parse_devices_output(stdout: &str) -> Vec<DeviceInfo> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with("* ")
        {
            continue;
        }

        let mut parts = trimmed.split_whitespace().peekable();
        let Some(raw_serial) = parts.next() else {
            continue;
        };
        let Some(state_str) = parts.next() else {
            continue;
        };

        let serial = sanitize_control_chars(raw_serial, false);
        if serial.is_empty() {
            continue;
        }

        let state = if state_str == "no" && parts.peek().copied() == Some("permissions") {
            let _ = parts.next();
            DeviceState::Unauthorized
        } else {
            let clean_state = sanitize_control_chars(state_str, false);
            DeviceState::from_adb_str(&clean_state)
        };

        let mut info = DeviceInfo::new(serial, state);
        for kv in parts {
            if let Some((k, v)) = kv.split_once(':') {
                let clean_v = sanitize_control_chars(v, false);
                if clean_v.is_empty() {
                    continue;
                }
                match k {
                    "model" => info.model = Some(clean_v),
                    "product" => info.product = Some(clean_v),
                    _ => {}
                }
            }
        }
        devices.push(info);
    }
    // Ready (`DeviceState::Device`) devices first so cursor 0 lands on a connectable device,
    // then lexicographically by serial.
    devices.sort_by(|a, b| {
        let a_ready = matches!(a.state, DeviceState::Device);
        let b_ready = matches!(b.state, DeviceState::Device);
        b_ready.cmp(&a_ready).then_with(|| a.serial.cmp(&b.serial))
    });
    devices
}

/// Extracts `versionName=<value>` from `dumpsys package com.google.android.gms` output.
pub fn parse_gms_version(dumpsys_stdout: &str) -> Option<String> {
    for line in dumpsys_stdout.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("versionName=") {
            let val = sanitize_control_chars(rest.trim(), false);
            if !val.is_empty() {
                return Some(val);
            }
        }
    }
    None
}

/// Parses whitespace-separated PIDs from `pidof <package>` stdout.
pub fn parse_pidof_output(stdout: &str) -> Vec<u32> {
    stdout
        .split_whitespace()
        .filter_map(|tok| tok.parse::<u32>().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::compute_dedup_hash;

    #[test]
    fn parse_standard_threadtime() {
        let raw = "01-15 12:34:56.789  1234  5678 I MyTag   : hello world";
        let entry = parse_logcat_line(raw, 42);
        assert_eq!(entry.id, 42);
        assert_eq!(entry.timestamp.as_deref(), Some("01-15 12:34:56.789"));
        assert_eq!(entry.pid, Some(1234));
        assert_eq!(entry.tid, Some(5678));
        assert_eq!(entry.level, LogLevel::Info);
        assert_eq!(entry.tag, "MyTag");
        assert_eq!(entry.message, "hello world");
        assert_eq!(entry.raw, raw);
        assert_eq!(
            entry.dedup_hash,
            compute_dedup_hash(LogLevel::Info, "MyTag", "hello world")
        );
    }

    #[test]
    fn parse_year_threadtime() {
        let raw = "2026-01-15 12:34:56.789  1234  5678 E CrashTag: boom: details";
        let entry = parse_logcat_line(raw, 7);
        assert_eq!(entry.timestamp.as_deref(), Some("2026-01-15 12:34:56.789"));
        assert_eq!(entry.pid, Some(1234));
        assert_eq!(entry.tid, Some(5678));
        assert_eq!(entry.level, LogLevel::Error);
        assert_eq!(entry.tag, "CrashTag");
        assert_eq!(entry.message, "boom: details");
    }

    #[test]
    fn parse_ansi_colored_line_preserves_raw() {
        let raw = "\x1b[31m01-15 12:34:56.789  1234  5678 E \x1b[1mMyTag\x1b[0m   : \x1b[33mfailed\x1b[0m";
        let entry = parse_logcat_line(raw, 1);
        assert_eq!(entry.timestamp.as_deref(), Some("01-15 12:34:56.789"));
        assert_eq!(entry.pid, Some(1234));
        assert_eq!(entry.tid, Some(5678));
        assert_eq!(entry.level, LogLevel::Error);
        assert_eq!(entry.tag, "MyTag");
        assert_eq!(entry.message, "failed");
        assert_eq!(entry.raw, raw);
    }

    #[test]
    fn parse_colons_in_tag_and_message() {
        let raw = "04-19 08:01:02.345   999  1000 W Foo:Bar : key: value: 123";
        let entry = parse_logcat_line(raw, 2);
        assert_eq!(entry.level, LogLevel::Warning);
        assert_eq!(entry.tag, "Foo:Bar");
        assert_eq!(entry.message, "key: value: 123");

        let empty_msg = "04-19 08:01:02.345   999  1000 D Foo:Bar:";
        let entry2 = parse_logcat_line(empty_msg, 3);
        assert_eq!(entry2.tag, "Foo:Bar");
        assert_eq!(entry2.message, "");

        let empty_tag = "04-19 08:01:02.345   999  1000 V         : lonely message";
        let entry3 = parse_logcat_line(empty_tag, 4);
        assert_eq!(entry3.level, LogLevel::Verbose);
        assert_eq!(entry3.tag, "");
        assert_eq!(entry3.message, "lonely message");
    }

    #[test]
    fn parse_utf8_and_non_threadtime_fallbacks() {
        let utf8 = "04-19 08:01:02.345  100  200 F 日本語タグ: 🦀 crash café";
        let entry = parse_logcat_line(utf8, 5);
        assert_eq!(entry.level, LogLevel::Fatal);
        assert_eq!(entry.tag, "日本語タグ");
        assert_eq!(entry.message, "🦀 crash café");

        for raw in [
            "--------- beginning of main",
            "--------- beginning of system",
            "    at com.example.Foo.bar(Foo.java:42)",
            "",
            "malformed line without timestamp",
            "01-15 12:34:56.789 notapid 5678 I Tag: msg",
            "01-15 12:34:56.789 1234 5678 Z Tag: bad level",
            "01-15 12:34:56.789 1234 5678 I TagWithoutColon",
        ] {
            let e = parse_logcat_line(raw, 99);
            assert_eq!(
                e.level,
                LogLevel::Unknown,
                "expected raw fallback for: {raw:?}"
            );
            assert_eq!(e.timestamp, None);
            assert_eq!(e.pid, None);
            assert_eq!(e.tid, None);
            assert_eq!(e.tag, "");
            assert_eq!(e.message, raw);
            assert_eq!(e.raw, raw);
        }
    }

    #[test]
    fn parse_devices_all_states() {
        let sample = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
emulator-5554          device product:sdk_gphone64_x86_64 model:Pixel_9_Pro device:emu64xa transport_id:1
192.168.1.5:5555       offline transport_id:2
ABC123                 unauthorized usb:1-1 transport_id:3
DEF456                 recovery product:husky model:Pixel_8_Pro transport_id:4
GHI789                 sideload
JKL012                 boot\x1b[31mloader\x07
NOP999                 no permissions (udev rules) usb:1-2 transport_id:5
";
        let devices = parse_devices_output(sample);
        assert_eq!(devices.len(), 7);

        // Ready (`DeviceState::Device`) devices come first, then alphabetical by serial.
        assert_eq!(devices[0].serial, "emulator-5554");
        assert_eq!(devices[0].state, DeviceState::Device);
        assert_eq!(devices[0].model.as_deref(), Some("Pixel_9_Pro"));
        assert_eq!(devices[0].product.as_deref(), Some("sdk_gphone64_x86_64"));

        assert_eq!(devices[1].serial, "192.168.1.5:5555");
        assert_eq!(devices[1].state, DeviceState::Offline);

        assert_eq!(devices[2].serial, "ABC123");
        assert_eq!(devices[2].state, DeviceState::Unauthorized);

        assert_eq!(devices[3].serial, "DEF456");
        assert_eq!(devices[3].state, DeviceState::Recovery);
        assert_eq!(devices[3].model.as_deref(), Some("Pixel_8_Pro"));

        assert_eq!(devices[4].serial, "GHI789");
        assert_eq!(devices[4].state, DeviceState::Sideload);

        assert_eq!(devices[5].serial, "JKL012");
        assert_eq!(devices[5].state, DeviceState::Unknown("bootloader".into()));

        assert_eq!(devices[6].serial, "NOP999");
        assert_eq!(devices[6].state, DeviceState::Unauthorized);
    }

    #[test]
    fn strip_ansi_utf8_and_dcs_apc_no_panic() {
        // ESC followed by multi-byte UTF-8 `é` (\xc3\xa9) must never panic!
        let esc_utf8 = "\x1b\u{00e9}hello";
        assert_eq!(strip_ansi(esc_utf8).as_ref(), "hello");

        // Malformed CSI interrupted by UTF-8 must not panic.
        let bad_csi = "pre\x1b[12\u{00e9}post";
        assert_eq!(strip_ansi(bad_csi).as_ref(), "pre\u{00e9}post");

        // DCS, APC, PM, SOS sequences terminated by ST (ESC \) must strip payloads completely.
        let dcs = "A\x1bP1$rpayload\x1b\\B\x1b_apc_data\x1b\\C\x1b^pm\x1b\\D\x1bXsos\x1b\\E";
        assert_eq!(strip_ansi(dcs).as_ref(), "ABCDE");

        // C0/C1 control chars stripped from tags and device fields.
        let ctrl_line = "01-15 12:34:56.789  100  200 I Bad\x07\u{009b}Tag: msg\x00\twith\x7ftab";
        let entry = parse_logcat_line(ctrl_line, 1);
        assert_eq!(entry.tag, "BadTag");
        assert_eq!(entry.message, "msg\twithtab");
    }

    #[test]
    fn parse_dumpstate_uid_format_and_short_colon_tags() {
        let uid_num = "01-15 12:34:56.789  1000  1234  5678 I ActivityManager: Start proc";
        let e1 = parse_logcat_line(uid_num, 1);
        assert_eq!(e1.timestamp.as_deref(), Some("01-15 12:34:56.789"));
        assert_eq!(e1.pid, Some(1234));
        assert_eq!(e1.tid, Some(5678));
        assert_eq!(e1.level, LogLevel::Info);
        assert_eq!(e1.tag, "ActivityManager");
        assert_eq!(e1.message, "Start proc");

        let uid_str = "2026-01-15 12:34:56.789123 u0_a123  2222  3333 E MyTag   : crash";
        let e2 = parse_logcat_line(uid_str, 2);
        assert_eq!(e2.timestamp.as_deref(), Some("2026-01-15 12:34:56.789123"));
        assert_eq!(e2.pid, Some(2222));
        assert_eq!(e2.tid, Some(3333));
        assert_eq!(e2.level, LogLevel::Error);
        assert_eq!(e2.tag, "MyTag");
        assert_eq!(e2.message, "crash");

        // Short tag ending in `:` padded by `%-8s: `.
        let colon_tag = "01-15 12:34:56.789  100  200 W Foo:    : msg";
        let e3 = parse_logcat_line(colon_tag, 3);
        assert_eq!(e3.tag, "Foo:");
        assert_eq!(e3.message, "msg");

        let colon_tag_7 = "01-15 12:34:56.789  100  200 W FooBar: : msg";
        let e4 = parse_logcat_line(colon_tag_7, 4);
        assert_eq!(e4.tag, "FooBar:");
        assert_eq!(e4.message, "msg");

        // Normal padded tag whose message literally starts with `: `.
        let msg_colon = "01-15 12:34:56.789  100  200 W MyTag   : : msg";
        let e5 = parse_logcat_line(msg_colon, 5);
        assert_eq!(e5.tag, "MyTag");
        assert_eq!(e5.message, ": msg");
    }

    #[test]
    fn stateful_parser_blank_line_resets_parent() {
        let mut parser = LogcatLineParser::new();
        let _ = parser.parse_line("01-15 12:34:56.789  100  200 E Tag: err", 1);
        let blank = parser.parse_line("   ", 2);
        assert!(!blank.is_continuation);
        assert_eq!(blank.level, LogLevel::Unknown);

        let after_blank = parser.parse_line("orphan after blank", 3);
        assert!(!after_blank.is_continuation);
        assert_eq!(after_blank.level, LogLevel::Unknown);
    }

    #[test]
    fn parse_gms_and_pidof() {
        let dumpsys = "  Packages:\n    Package [com.google.android.gms]\n      versionCode=241514038\n      versionName=24.15.14 (190400-623456)\n";
        assert_eq!(
            parse_gms_version(dumpsys).as_deref(),
            Some("24.15.14 (190400-623456)")
        );
        assert_eq!(parse_gms_version("no version here"), None);

        assert_eq!(parse_pidof_output("1234 5678\n"), vec![1234, 5678]);
        assert_eq!(parse_pidof_output(""), Vec::<u32>::new());
    }

    #[test]
    fn stateful_parser_inherits_parent_for_multiline_stack_traces() {
        use crate::model::StreamMode;

        let lines = [
            "--------- beginning of crash",
            "orphan line before any parent",
            "01-15 12:34:56.789  4321  4322 E AndroidRuntime: FATAL EXCEPTION: main",
            "\tat com.example.App.onCreate(App.java:42)",
            "Caused by: java.lang.NullPointerException: boom",
            "\t... 12 more",
            "",
            "--------- beginning of main",
            "post-banner orphan line",
            "01-15 12:34:57.001  5555  5556 I MyTag   : normal line",
        ];

        let entries = parse_logcat_lines(lines);
        assert_eq!(entries.len(), lines.len());

        // Banner resets parent; orphan before any parent stays raw_line.
        assert_eq!(entries[0].level, LogLevel::Unknown);
        assert!(!entries[0].is_continuation);
        assert_eq!(entries[1].level, LogLevel::Unknown);
        assert!(!entries[1].is_continuation);

        // Structured parent entry.
        assert_eq!(entries[2].level, LogLevel::Error);
        assert_eq!(entries[2].tag, "AndroidRuntime");
        assert_eq!(entries[2].pid, Some(4321));
        assert_eq!(entries[2].tid, Some(4322));
        assert!(!entries[2].is_continuation);

        // Stack-trace continuations inherit parent metadata and match F1 (Error) stream!
        for idx in [3, 4, 5] {
            let e = &entries[idx];
            assert!(e.is_continuation, "entry {idx} should be continuation");
            assert_eq!(e.level, LogLevel::Error);
            assert!(e.level.matches_stream(StreamMode::Error));
            assert_eq!(e.tag, "AndroidRuntime");
            assert_eq!(e.pid, Some(4321));
            assert_eq!(e.tid, Some(4322));
            assert_eq!(e.timestamp.as_deref(), Some("01-15 12:34:56.789"));
            assert_eq!(e.timestamp_ms, entries[2].timestamp_ms);
            assert_eq!(e.raw, lines[idx]);
        }

        // Empty line is NOT a continuation.
        assert_eq!(entries[6].level, LogLevel::Unknown);
        assert!(!entries[6].is_continuation);

        // Banner resets parent, so the line right after it is NOT a continuation.
        assert_eq!(entries[7].level, LogLevel::Unknown);
        assert!(!entries[7].is_continuation);
        assert_eq!(entries[8].level, LogLevel::Unknown);
        assert!(!entries[8].is_continuation);
        assert_eq!(entries[8].pid, None);

        // Subsequent structured entry parses normally.
        assert_eq!(entries[9].level, LogLevel::Info);
        assert_eq!(entries[9].tag, "MyTag");
        assert!(!entries[9].is_continuation);
    }

    #[test]
    fn stateful_parser_reset_clears_parent() {
        let mut parser = LogcatLineParser::new();
        let parent = parser.parse_line("01-15 12:34:56.789  100  200 E Tag: err", 1);
        assert_eq!(parent.level, LogLevel::Error);

        let cont = parser.parse_line("\tat Foo.bar(Foo.java:1)", 2);
        assert!(cont.is_continuation);
        assert_eq!(cont.level, LogLevel::Error);

        parser.reset();
        let after_reset = parser.parse_line("\tat Foo.bar(Foo.java:2)", 3);
        assert!(!after_reset.is_continuation);
        assert_eq!(after_reset.level, LogLevel::Unknown);
    }
}
