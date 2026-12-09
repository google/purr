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

//! Filtered log export and offline file / stdin logcat readers.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Local;

use crate::model::LogEntry;

/// Sanitizes an export filename prefix to prevent path traversal or invalid filename characters.
fn sanitize_prefix(prefix: &str) -> String {
    let cleaned: String = prefix
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        "purr-export".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// Exports `lines` to a timestamped file under `output_dir` and returns the written path.
pub fn export_logs(lines: &[String], output_dir: &Path, prefix: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(output_dir).with_context(|| {
        format!(
            "failed to create log export directory {}",
            output_dir.display()
        )
    })?;

    let safe_prefix = sanitize_prefix(prefix);
    let timestamp = Local::now().format("%Y%m%d_%H%M%S");

    for attempt in 0..1000u32 {
        let filename = if attempt == 0 {
            format!("{safe_prefix}_{timestamp}.log")
        } else {
            format!("{safe_prefix}_{timestamp}_{attempt}.log")
        };
        let path = output_dir.join(filename);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => {
                let mut writer = BufWriter::new(file);
                for line in lines {
                    writer.write_all(line.as_bytes())?;
                    writer.write_all(b"\n")?;
                }
                writer.flush().with_context(|| {
                    format!("failed to flush exported logs to {}", path.display())
                })?;
                return Ok(path);
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to create export file {}", path.display())
                });
            }
        }
    }

    bail!(
        "failed to allocate unique export file in {}",
        output_dir.display()
    )
}

/// Writes raw `lines` cleanly to an explicit target `path`.
pub fn export_logs_to_path(lines: &[String], path: &Path) -> Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).with_context(|| {
            format!("failed to create export directory {}", parent.display())
        })?;
    }
    let file = File::create(path)
        .with_context(|| format!("failed to create export file {}", path.display()))?;
    let mut writer = BufWriter::new(file);
    for line in lines {
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer
        .flush()
        .with_context(|| format!("failed to flush exported logs to {}", path.display()))?;
    Ok(())
}

/// Reads and parses all log lines from an offline file.
pub fn read_logs_from_file(path: &Path) -> Result<Vec<LogEntry>> {
    let file = File::open(path)
        .with_context(|| format!("failed to open log file {}", path.display()))?;
    read_logs_from_reader(BufReader::new(file))
}

/// Reads and parses all log lines from any buffered reader (e.g. piped stdin or tests).
///
/// Tolerates CRLF line endings and invalid UTF-8 bytes (replacing invalid sequences lossily) so
/// real-world Android logcat dumps never abort mid-file.
pub fn read_logs_from_reader<R: BufRead>(mut reader: R) -> Result<Vec<LogEntry>> {
    let mut entries = Vec::new();
    let mut buf = Vec::new();
    let mut next_id: u64 = 1;

    loop {
        buf.clear();
        let bytes_read = reader
            .read_until(b'\n', &mut buf)
            .context("failed to read log line")?;
        if bytes_read == 0 {
            break;
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        let line = String::from_utf8_lossy(&buf);
        let entry = crate::adb::parse_logcat_line(&line, next_id);
        next_id += 1;
        entries.push(entry);
    }

    Ok(entries)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn export_logs_roundtrip_and_prefix_sanitization() {
        let dir = tempfile::tempdir().unwrap();
        let lines = vec![
            "04-19 14:23:01.123  1234  5678 I ActivityManager: Start proc".to_owned(),
            "04-19 14:23:02.456  1234  5678 E CrashHandler: NullPointerException".to_owned(),
        ];

        let path = export_logs(&lines, dir.path(), "../evil/prefix").unwrap();
        assert_eq!(path.parent(), Some(dir.path()));
        let file_name = path.file_name().unwrap().to_string_lossy();
        assert!(file_name.starts_with("evil_prefix_"));
        assert!(file_name.ends_with(".log"));

        let raw = std::fs::read_to_string(&path).unwrap();
        let read_lines: Vec<String> = raw.lines().map(str::to_owned).collect();
        assert_eq!(read_lines, lines);

        // Second export in the same second should get a unique suffix, not clobber.
        let path2 = export_logs(&lines, dir.path(), "../evil/prefix").unwrap();
        assert_ne!(path, path2);
    }

    #[test]
    fn read_logs_from_reader_and_file_assigns_monotonic_ids() {
        let data = b"04-19 14:23:01.123  1234  5678 I MyTag: first line\r\n\
                     04-19 14:23:02.456  1234  5678 E MyTag: second line\n\
                     unstructured banner line\n";
        let entries = read_logs_from_reader(Cursor::new(&data[..])).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[1].id, 2);
        assert_eq!(entries[2].id, 3);
        assert_eq!(
            entries[0].raw,
            "04-19 14:23:01.123  1234  5678 I MyTag: first line"
        );
        assert_eq!(entries[2].raw, "unstructured banner line");

        // Roundtrip through export + read_logs_from_file.
        let dir = tempfile::tempdir().unwrap();
        let exported = export_logs(
            &entries.iter().map(|e| e.raw.clone()).collect::<Vec<_>>(),
            dir.path(),
            "roundtrip",
        )
        .unwrap();
        let reloaded = read_logs_from_file(&exported).unwrap();
        assert_eq!(reloaded, entries);
    }

    #[test]
    fn read_logs_from_reader_handles_invalid_utf8() {
        let data: &[u8] = b"04-19 14:23:01.123  100  200 W BinaryTag: bad \xff\xfe bytes\n";
        let entries = read_logs_from_reader(Cursor::new(data)).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, 1);
        assert!(entries[0].raw.contains("bad"));
    }
}
