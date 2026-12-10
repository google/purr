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

//! Input sanitization and validation helpers for untrusted device metadata and CLI flags.

use anyhow::{bail, Result};

/// Maximum length of a single sanitized filename component.
const MAX_FILENAME_COMPONENT_LEN: usize = 64;

/// Maximum length of an Android package name.
const MAX_PACKAGE_NAME_LEN: usize = 255;

/// Sanitizes an untrusted string (e.g. from `getprop`) into a safe filename component,
/// preventing path traversal (`..`, `/`, `\`) and shell/control characters.
///
/// Rules:
/// - Strictly allows `[A-Za-z0-9._-]`; replaces every other character with `_`.
/// - Collapses runs of two or more dots (`..`, `...`, ...) into a single `.` so `..` never appears.
/// - Trims leading and trailing dots and dashes (`.` and `-`).
/// - Caps length at 64 ASCII characters (re-trimming trailing dots/dashes after truncation).
/// - Falls back to `"unknown"` if the result is empty or contains no ASCII alphanumeric characters.
pub fn sanitize_filename_component(input: &str) -> String {
    let mut sanitized = String::with_capacity(input.len().min(MAX_FILENAME_COMPONENT_LEN));
    let mut prev_was_dot = false;

    for ch in input.chars() {
        let mapped = if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            ch
        } else {
            '_'
        };

        if mapped == '.' {
            if prev_was_dot {
                // Collapse consecutive dots so `..` can never survive.
                continue;
            }
            prev_was_dot = true;
        } else {
            prev_was_dot = false;
        }

        sanitized.push(mapped);
    }

    let trimmed = sanitized.trim_matches(|c| c == '.' || c == '-');
    let capped = if trimmed.len() > MAX_FILENAME_COMPONENT_LEN {
        trimmed[..MAX_FILENAME_COMPONENT_LEN].trim_end_matches(|c| c == '.' || c == '-')
    } else {
        trimmed
    };

    if capped.is_empty() || !capped.bytes().any(|b| b.is_ascii_alphanumeric()) {
        "unknown".to_owned()
    } else {
        capped.to_owned()
    }
}

/// Validates that a logcat timestamp strictly matches `MM-DD HH:MM:SS.fff[...]` or
/// `YYYY-MM-DD HH:MM:SS.fff[...]` (with 3 to 9 fractional digits for `-v threadtime`,
/// `-v usec`, and `-v nsec`) so it can never be abused for flag or shell injection
/// when passed to `adb logcat -T`.
pub fn validate_logcat_timestamp(ts: &str) -> bool {
    if !ts.is_ascii() {
        return false;
    }
    let b = ts.as_bytes();
    if (18..=24).contains(&b.len()) && validate_mmdd_time(b) {
        return true;
    }
    if (23..=29).contains(&b.len())
        && b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && validate_mmdd_time(&b[5..])
    {
        return true;
    }
    false
}

/// Validates an ASCII slice against `MM-DD HH:MM:SS.fff[...]` (3..=9 fractional digits).
fn validate_mmdd_time(b: &[u8]) -> bool {
    if !(18..=24).contains(&b.len()) {
        return false;
    }
    if b[2] != b'-' || b[5] != b' ' || b[8] != b':' || b[11] != b':' || b[14] != b'.' {
        return false;
    }
    let Some(month) = parse_two_digits(&b[0..2]) else {
        return false;
    };
    let Some(day) = parse_two_digits(&b[3..5]) else {
        return false;
    };
    let Some(hour) = parse_two_digits(&b[6..8]) else {
        return false;
    };
    let Some(minute) = parse_two_digits(&b[9..11]) else {
        return false;
    };
    let Some(second) = parse_two_digits(&b[12..14]) else {
        return false;
    };
    let frac = &b[15..];
    if !(3..=9).contains(&frac.len()) || !frac.iter().all(u8::is_ascii_digit) {
        return false;
    }

    (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 59
}

fn parse_two_digits(b: &[u8]) -> Option<u8> {
    if b.len() != 2 || !b[0].is_ascii_digit() || !b[1].is_ascii_digit() {
        return None;
    }
    Some((b[0] - b'0') * 10 + (b[1] - b'0'))
}

/// Strictly validates an Android package name against `[A-Za-z0-9._]`.
/// Rejects empty strings, leading/trailing dots, `..`, and overly long names.
pub fn validate_package_name(package: &str) -> bool {
    if package.is_empty() || package.len() > MAX_PACKAGE_NAME_LEN {
        return false;
    }
    if package.starts_with('.') || package.ends_with('.') || package.contains("..") {
        return false;
    }
    package
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_')
}

/// Validates extra arguments forwarded to `adb logcat`.
/// Rejects NUL bytes and line breaks; arguments are always passed via `Command::args`
/// without any host shell interpretation.
pub fn validate_extra_logcat_args(args: &[String]) -> Result<()> {
    for arg in args {
        if arg.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
            bail!("extra logcat argument contains forbidden control character");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_basic_and_traversal_cases() {
        assert_eq!(sanitize_filename_component("Pixel 8 Pro"), "Pixel_8_Pro");
        assert_eq!(
            sanitize_filename_component("google/husky/husky:14"),
            "google_husky_husky_14"
        );
        assert_eq!(
            sanitize_filename_component("emulator-5554"),
            "emulator-5554"
        );
        assert_eq!(
            sanitize_filename_component("192.168.1.5:5555"),
            "192.168.1.5_5555"
        );

        // Path traversal attempts
        let traversal = sanitize_filename_component("../../etc/passwd");
        assert!(!traversal.contains(".."));
        assert!(!traversal.contains('/'));
        assert!(!traversal.contains('\\'));
        assert!(!traversal.starts_with('.'));
        assert!(!traversal.starts_with('-'));

        assert_eq!(sanitize_filename_component(".."), "unknown");
        assert_eq!(sanitize_filename_component("..."), "unknown");
        assert_eq!(sanitize_filename_component("../.."), "unknown");
        assert_eq!(sanitize_filename_component("///"), "unknown");
        assert_eq!(sanitize_filename_component(""), "unknown");
        assert_eq!(sanitize_filename_component("   \t\n\0  "), "unknown");
        assert_eq!(sanitize_filename_component("---"), "unknown");
        assert_eq!(sanitize_filename_component(".hidden."), "hidden");
        assert_eq!(sanitize_filename_component("-flag-"), "flag");
        assert_eq!(sanitize_filename_component("a..b...c"), "a.b.c");
        assert_eq!(sanitize_filename_component("$(rm -rf /)"), "__rm_-rf___");
    }

    #[test]
    fn sanitize_caps_length_and_re_trims() {
        let long = format!("{}---", "a".repeat(80));
        let out = sanitize_filename_component(&long);
        assert_eq!(out.len(), MAX_FILENAME_COMPONENT_LEN);
        assert!(out.bytes().all(|b| b == b'a'));

        // Truncation landing on a dot or dash must re-trim it.
        let boundary = format!("{}.{}", "x".repeat(63), "y".repeat(10));
        let out = sanitize_filename_component(&boundary);
        assert_eq!(out.len(), 63);
        assert!(!out.ends_with('.'));
    }

    #[test]
    fn validate_timestamp_valid_and_invalid() {
        assert!(validate_logcat_timestamp("01-15 12:34:56.789"));
        assert!(validate_logcat_timestamp("01-15 12:34:56.789123"));
        assert!(validate_logcat_timestamp("01-15 12:34:56.789123456"));
        assert!(validate_logcat_timestamp("12-31 23:59:59.000"));
        assert!(validate_logcat_timestamp("2026-01-15 12:34:56.789"));
        assert!(validate_logcat_timestamp("2026-01-15 12:34:56.789123"));
        assert!(validate_logcat_timestamp("2026-01-15 12:34:56.789123456"));
        assert!(validate_logcat_timestamp("1999-07-04 00:00:00.999"));

        // Out-of-range fields
        assert!(!validate_logcat_timestamp("00-15 12:34:56.789"));
        assert!(!validate_logcat_timestamp("13-15 12:34:56.789"));
        assert!(!validate_logcat_timestamp("01-00 12:34:56.789"));
        assert!(!validate_logcat_timestamp("01-32 12:34:56.789"));
        assert!(!validate_logcat_timestamp("01-15 24:00:00.000"));
        assert!(!validate_logcat_timestamp("01-15 12:60:00.000"));
        assert!(!validate_logcat_timestamp("01-15 12:34:60.000"));

        // Injection attempts and malformed formats
        assert!(!validate_logcat_timestamp(""));
        assert!(!validate_logcat_timestamp("-c"));
        assert!(!validate_logcat_timestamp("01-15 12:34:56.789; rm -rf /"));
        assert!(!validate_logcat_timestamp("01-15 12:34:56.789\n"));
        assert!(!validate_logcat_timestamp("01-15 12:34:56.78"));
        assert!(!validate_logcat_timestamp("01-15 12:34:56.1234567890"));
        assert!(!validate_logcat_timestamp("2026-01-15 12:34:56.1234567890"));
        assert!(!validate_logcat_timestamp("01-15T12:34:56.789"));
        assert!(!validate_logcat_timestamp("2026-01-15 12:34:56.789 $(id)"));
    }

    #[test]
    fn validate_package_name_cases() {
        assert!(validate_package_name("com.google.android.gms"));
        assert!(validate_package_name("com.example.my_app2"));
        assert!(validate_package_name("system_server"));

        assert!(!validate_package_name(""));
        assert!(!validate_package_name(".com.example"));
        assert!(!validate_package_name("com.example."));
        assert!(!validate_package_name("com..example"));
        assert!(!validate_package_name("com.example; id"));
        assert!(!validate_package_name("com.example/foo"));
        assert!(!validate_package_name("com.example-dash"));
        assert!(!validate_package_name("com.example$(id)"));
    }
}
