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

//! Filtered log export (`Plain` and `Jsonl`) and offline file / stdin / `.gz` / `bugreport-*.zip`
//! logcat readers with multiline stack-trace awareness and decompression safety caps.

use std::cmp::Reverse;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Cursor, Read, Seek, Write};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::Local;
use flate2::read::MultiGzDecoder;
use zip::ZipArchive;

use crate::adb::LogcatLineParser;
use crate::model::{ExportFormat, LogEntry};

/// Safe upper bound (256 MiB) on decompressed bytes read from `.gz` or `.zip` archives
/// to protect against zip/gzip bombs.
pub const MAX_DECOMPRESSED_BYTES: u64 = 256 * 1024 * 1024;

/// A [`Read`] wrapper that enforces a strict byte ceiling, returning an `InvalidData` error
/// if the underlying stream produces more than `limit` bytes.
struct LimitedReader<R> {
    inner: R,
    remaining: u64,
    limit: u64,
}

impl<R: Read> LimitedReader<R> {
    fn new(inner: R, limit: u64) -> Self {
        Self {
            inner,
            remaining: limit,
            limit,
        }
    }

    fn bytes_read(&self) -> u64 {
        self.limit.saturating_sub(self.remaining)
    }
}

impl<R: Read> Read for LimitedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let mut probe = [0u8; 1];
            match self.inner.read(&mut probe)? {
                0 => return Ok(0),
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "decompressed stream exceeded safety limit of {} bytes",
                            self.limit
                        ),
                    ));
                }
            }
        }
        let max_len = (self.remaining as usize).min(buf.len());
        let n = self.inner.read(&mut buf[..max_len])?;
        self.remaining = self.remaining.saturating_sub(n as u64);
        Ok(n)
    }
}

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

/// Opens a unique timestamped file in `output_dir` with `0o600` permissions on Unix.
fn create_unique_export_file(
    output_dir: &Path,
    prefix: &str,
    extension: &str,
) -> Result<(PathBuf, File)> {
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
            format!("{safe_prefix}_{timestamp}.{extension}")
        } else {
            format!("{safe_prefix}_{timestamp}_{attempt}.{extension}")
        };
        let path = output_dir.join(filename);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to create export file {}", path.display()));
            }
        }
    }

    bail!(
        "failed to allocate unique export file in {}",
        output_dir.display()
    )
}

/// Creates/truncates `path` with `0o600` permissions on Unix.
fn create_private_export_file(path: &Path) -> Result<File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create export directory {}", parent.display()))?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts
        .open(path)
        .with_context(|| format!("failed to create export file {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).with_context(
            || {
                format!(
                    "failed to set 0600 permissions on export file {}",
                    path.display()
                )
            },
        )?;
    }
    Ok(file)
}

fn write_entries_with_format<W: Write>(
    mut writer: BufWriter<W>,
    entries: &[&LogEntry],
    format: ExportFormat,
    path: &Path,
) -> Result<()> {
    match format {
        ExportFormat::Plain => {
            for entry in entries {
                writer.write_all(entry.raw.as_bytes())?;
                writer.write_all(b"\n")?;
            }
        }
        ExportFormat::Jsonl => {
            for entry in entries {
                let json =
                    serde_json::to_string(entry).context("failed to serialize LogEntry as JSON")?;
                writer.write_all(json.as_bytes())?;
                writer.write_all(b"\n")?;
            }
        }
    }
    writer
        .flush()
        .with_context(|| format!("failed to flush exported logs to {}", path.display()))?;
    Ok(())
}

/// Exports `entries` to a timestamped `0600` file under `dir` using `format` (`Plain` `.log` or
/// `Jsonl` `.jsonl`) and returns the written path.
pub fn export_logs_with_format(
    dir: &Path,
    entries: &[&LogEntry],
    prefix: &str,
    format: ExportFormat,
) -> Result<PathBuf> {
    let (path, file) = create_unique_export_file(dir, prefix, format.extension())?;
    write_entries_with_format(BufWriter::new(file), entries, format, &path)?;
    Ok(path)
}

/// Writes `entries` to an explicit target `path` (`0600` on Unix) using `format` (`Plain` or
/// `Jsonl`).
pub fn export_logs_to_path_with_format(
    path: &Path,
    entries: &[&LogEntry],
    format: ExportFormat,
) -> Result<()> {
    let file = create_private_export_file(path)?;
    write_entries_with_format(BufWriter::new(file), entries, format, path)
}

/// Exports raw `lines` to a timestamped `0600` `.log` file under `output_dir` and returns the
/// written path.
pub fn export_logs(lines: &[String], output_dir: &Path, prefix: &str) -> Result<PathBuf> {
    let (path, file) =
        create_unique_export_file(output_dir, prefix, ExportFormat::Plain.extension())?;
    let mut writer = BufWriter::new(file);
    for line in lines {
        writer.write_all(line.as_bytes())?;
        writer.write_all(b"\n")?;
    }
    writer
        .flush()
        .with_context(|| format!("failed to flush exported logs to {}", path.display()))?;
    Ok(path)
}

/// Writes raw `lines` cleanly to an explicit target `path` (`0600` on Unix).
pub fn export_logs_to_path(lines: &[String], path: &Path) -> Result<()> {
    let file = create_private_export_file(path)?;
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

/// Reads up to `buf.len()` bytes from `reader`, retrying short reads until full or EOF.
fn read_prefix<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<usize> {
    let mut total = 0;
    while total < buf.len() {
        match reader.read(&mut buf[total..]) {
            Ok(0) => break,
            Ok(n) => total += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    Ok(total)
}

/// Reads and parses all log lines from an offline file or non-seekable FIFO (`<(...)`).
///
/// Automatically detects and decompresses `.gz` files (including multi-member gzip streams) and
/// Android `bugreport-*.zip` archives (with a 256 MiB decompression safety cap), preserving
/// multiline stack-trace metadata.
pub fn read_logs_from_file(path: &Path) -> Result<Vec<LogEntry>> {
    let mut file = File::open(path).map_err(|err| {
        let looks_like_flag = path.to_str().is_some_and(|s| s.starts_with('-'));
        if err.kind() == io::ErrorKind::NotFound && looks_like_flag {
            anyhow::Error::new(err).context(format!(
                "failed to open log file {}\nnote: in purr v3, -f/--file opens a log file (.log/.gz/.zip); fzf is no longer used",
                path.display()
            ))
        } else {
            anyhow::Error::new(err)
                .context(format!("failed to open log file {}", path.display()))
        }
    })?;

    let mut magic = [0u8; 4];
    let magic_len = read_prefix(&mut file, &mut magic)
        .with_context(|| format!("failed to probe header of {}", path.display()))?;

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);

    let is_gzip =
        ext.as_deref() == Some("gz") || (magic_len >= 2 && magic[0] == 0x1f && magic[1] == 0x8b);
    let is_zip = ext.as_deref() == Some("zip")
        || (magic_len >= 4
            && magic[0] == b'P'
            && magic[1] == b'K'
            && matches!((magic[2], magic[3]), (0x03, 0x04) | (0x05, 0x06)));

    if is_zip {
        file.rewind()
            .with_context(|| format!("failed to rewind zip archive {}", path.display()))?;
        return read_logs_from_zip(file, MAX_DECOMPRESSED_BYTES)
            .with_context(|| format!("failed to read zip archive {}", path.display()));
    }

    // Chain the probed prefix bytes back in front of `file` so non-seekable FIFOs / `<(...)`
    // work without calling `rewind()`.
    let chained = Cursor::new(magic[..magic_len].to_vec()).chain(file);

    if is_gzip {
        return read_logs_from_gzip(chained, MAX_DECOMPRESSED_BYTES)
            .with_context(|| format!("failed to read gzip log file {}", path.display()));
    }

    read_logs_from_reader(BufReader::new(chained))
}

fn read_logs_from_gzip<R: Read>(reader: R, max_bytes: u64) -> Result<Vec<LogEntry>> {
    let decoder = MultiGzDecoder::new(reader);
    let limited = LimitedReader::new(decoder, max_bytes);
    read_logs_from_reader(BufReader::new(limited))
}

/// Sort key for Android `FS/data/misc/logd/logcat*` entries so older rotated logs come FIRST and
/// the newest `logcat` file comes LAST: `logcat.10` -> ... -> `logcat.02` -> `logcat.01` -> `logcat`.
fn logd_chronological_sort_key(name: &str) -> (u8, Reverse<u64>, &str) {
    let file_name = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(name);
    if let Some(num) = file_name
        .strip_prefix("logcat.")
        .and_then(|suffix| suffix.parse::<u64>().ok())
    {
        (0, Reverse(num), name)
    } else if file_name == "logcat" {
        (2, Reverse(0), name)
    } else {
        (1, Reverse(0), name)
    }
}

fn read_logs_from_zip<R: Read + Seek>(reader: R, max_bytes: u64) -> Result<Vec<LogEntry>> {
    let mut archive = ZipArchive::new(reader).context("invalid zip archive")?;

    let mut logd_names = Vec::new();
    let mut bugreport_txt_names = Vec::new();
    let mut fallback_text_names = Vec::new();

    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .with_context(|| format!("failed to inspect zip entry #{i}"))?;
        if entry.is_dir() {
            continue;
        }
        let name = entry.name().to_owned();
        if name.starts_with("FS/data/misc/logd/logcat") {
            logd_names.push(name);
        } else {
            let file_name = Path::new(&name)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("");
            if file_name.starts_with("bugreport-") && file_name.ends_with(".txt") {
                bugreport_txt_names.push(name);
            } else if file_name.ends_with(".log") || file_name.ends_with(".txt") {
                fallback_text_names.push(name);
            }
        }
    }

    // 1. Prefer `FS/data/misc/logd/logcat*` entries if present, ordered oldest -> newest.
    if !logd_names.is_empty() {
        logd_names
            .sort_by(|a, b| logd_chronological_sort_key(a).cmp(&logd_chronological_sort_key(b)));
        let mut entries = Vec::new();
        let mut next_id: u64 = 1;
        let mut remaining_budget = max_bytes;
        let mut parser = LogcatLineParser::new();

        for name in &logd_names {
            let zip_file = archive
                .by_name(name)
                .with_context(|| format!("failed to open zip entry '{name}'"))?;
            if zip_file.size() > remaining_budget {
                bail!(
                    "zip entry '{name}' uncompressed size ({} bytes) exceeds safety limit ({max_bytes} bytes)",
                    zip_file.size()
                );
            }
            let limited = LimitedReader::new(zip_file, remaining_budget);
            let mut buf_reader = BufReader::new(limited);
            parser.reset();
            parse_lines_into(&mut buf_reader, &mut parser, &mut next_id, &mut entries)
                .with_context(|| format!("failed while reading zip entry '{name}'"))?;
            let used = buf_reader.into_inner().bytes_read();
            remaining_budget = remaining_budget.saturating_sub(used);
        }
        return Ok(entries);
    }

    // 2. Otherwise extract `------ SYSTEM LOG` / `------ MAIN AND SYSTEM LOG` from `bugreport-*.txt`
    //    (falling back to the first `.log`/`.txt` entry if no `bugreport-*.txt` exists).
    bugreport_txt_names.sort();
    fallback_text_names.sort();
    let target_name = bugreport_txt_names
        .first()
        .or_else(|| fallback_text_names.first())
        .cloned();

    let Some(name) = target_name else {
        bail!("no FS/data/misc/logd/logcat* or bugreport-*.txt entries found in zip archive");
    };

    let zip_file = archive
        .by_name(&name)
        .with_context(|| format!("failed to open zip entry '{name}'"))?;
    if zip_file.size() > max_bytes {
        bail!(
            "zip entry '{name}' uncompressed size ({} bytes) exceeds safety limit ({max_bytes} bytes)",
            zip_file.size()
        );
    }
    let limited = LimitedReader::new(zip_file, max_bytes);
    read_bugreport_txt_logs(BufReader::new(limited))
        .with_context(|| format!("failed while reading zip entry '{name}'"))
}

fn is_bugreport_log_section_header(line: &str) -> bool {
    line.starts_with("------ SYSTEM LOG") || line.starts_with("------ MAIN AND SYSTEM LOG")
}

/// Extracts `------ SYSTEM LOG` / `------ MAIN AND SYSTEM LOG` sections from a bugreport text
/// stream (resetting `LogcatLineParser` between sections), or falls back to parsing the full
/// stream when no bugreport section headers are present.
fn read_bugreport_txt_logs<R: BufRead>(mut reader: R) -> Result<Vec<LogEntry>> {
    let mut all_lines = Vec::new();
    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut in_section = false;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        let bytes_read = reader
            .read_until(b'\n', &mut buf)
            .context("failed to read bugreport line")?;
        if bytes_read == 0 {
            break;
        }
        if buf.last() == Some(&b'\n') {
            buf.pop();
        }
        if buf.last() == Some(&b'\r') {
            buf.pop();
        }
        let line = String::from_utf8_lossy(&buf).into_owned();

        if is_bugreport_log_section_header(&line) {
            sections.push(Vec::new());
            in_section = true;
            continue;
        }
        if in_section {
            if line.starts_with("------ ") {
                in_section = false;
            } else if let Some(current) = sections.last_mut() {
                current.push(line);
            }
        } else if sections.is_empty() {
            all_lines.push(line);
        }
    }

    let mut parser = LogcatLineParser::new();
    let mut entries = Vec::new();
    let mut next_id: u64 = 1;

    if !sections.is_empty() {
        for section in &sections {
            parser.reset();
            for line in section {
                entries.push(parser.parse_line(line, next_id));
                next_id += 1;
            }
        }
    } else {
        for line in &all_lines {
            entries.push(parser.parse_line(line, next_id));
            next_id += 1;
        }
    }
    Ok(entries)
}

fn parse_lines_into<R: BufRead>(
    reader: &mut R,
    parser: &mut LogcatLineParser,
    next_id: &mut u64,
    out: &mut Vec<LogEntry>,
) -> Result<()> {
    let mut buf = Vec::new();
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
        let entry = parser.parse_line(&line, *next_id);
        *next_id += 1;
        out.push(entry);
    }
    Ok(())
}

/// Reads and parses all log lines from any buffered reader (e.g. piped stdin or tests).
///
/// Uses [`LogcatLineParser`] so multiline stack traces inherit parent metadata, and tolerates
/// CRLF line endings and invalid UTF-8 bytes so real-world logcat dumps never abort mid-file.
pub fn read_logs_from_reader<R: BufRead>(mut reader: R) -> Result<Vec<LogEntry>> {
    let mut entries = Vec::new();
    let mut next_id: u64 = 1;
    let mut parser = LogcatLineParser::new();
    parse_lines_into(&mut reader, &mut parser, &mut next_id, &mut entries)?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use flate2::write::GzEncoder;
    use flate2::Compression;
    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use super::*;
    use crate::model::LogLevel;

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

    #[cfg(unix)]
    #[test]
    fn exported_files_have_0600_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let data = b"04-19 14:23:01.123  1234  5678 I Sensitive: token=secret\n";
        let entries = read_logs_from_reader(Cursor::new(&data[..])).unwrap();
        let refs: Vec<&LogEntry> = entries.iter().collect();

        let log_path =
            export_logs_with_format(dir.path(), &refs, "priv", ExportFormat::Plain).unwrap();
        let jsonl_path =
            export_logs_with_format(dir.path(), &refs, "priv", ExportFormat::Jsonl).unwrap();
        let explicit_path = dir.path().join("explicit.jsonl");
        export_logs_to_path_with_format(&explicit_path, &refs, ExportFormat::Jsonl).unwrap();

        for path in [&log_path, &jsonl_path, &explicit_path] {
            let mode = std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(
                mode,
                0o600,
                "expected 0600 permissions on {}",
                path.display()
            );
        }
    }

    #[test]
    fn export_logs_jsonl_and_plain_format_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"04-19 14:23:01.123  1234  5678 I ActivityManager: Start proc\n\
                     04-19 14:23:02.456  1234  5678 E AndroidRuntime: java.lang.NullPointerException\n\
                     \tat com.example.Main.run(Main.kt:42)\n";
        let entries = read_logs_from_reader(Cursor::new(&data[..])).unwrap();
        let refs: Vec<&LogEntry> = entries.iter().collect();

        // JSONL export via directory helper.
        let jsonl_path =
            export_logs_with_format(dir.path(), &refs, "crash", ExportFormat::Jsonl).unwrap();
        assert!(jsonl_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .ends_with(".jsonl"));

        let raw_jsonl = std::fs::read_to_string(&jsonl_path).unwrap();
        let decoded: Vec<LogEntry> = raw_jsonl
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(decoded, entries);

        // Plain export via explicit path helper.
        let plain_path = dir.path().join("explicit.log");
        export_logs_to_path_with_format(&plain_path, &refs, ExportFormat::Plain).unwrap();
        let reloaded = read_logs_from_file(&plain_path).unwrap();
        assert_eq!(reloaded, entries);
    }

    #[test]
    fn read_logs_from_reader_and_file_assigns_monotonic_ids_and_continuations() {
        let data = b"04-19 14:23:01.123  1234  5678 I MyTag: first line\r\n\
                     04-19 14:23:02.456  1234  5678 E CrashTag: fatal error\n\
                     \tat com.example.App.crash(App.kt:10)\n\
                     --------- beginning of main\n\
                     unstructured banner line\n";
        let entries = read_logs_from_reader(Cursor::new(&data[..])).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].id, 1);
        assert_eq!(entries[1].id, 2);
        assert_eq!(entries[2].id, 3);
        assert_eq!(entries[3].id, 4);
        assert_eq!(entries[4].id, 5);

        // Stack trace continuation inherits parent metadata.
        assert!(entries[2].is_continuation);
        assert_eq!(entries[2].level, LogLevel::Error);
        assert_eq!(entries[2].tag, "CrashTag");
        assert_eq!(entries[2].pid, Some(1234));

        // Banner resets continuation parent.
        assert!(!entries[4].is_continuation);
        assert_eq!(entries[4].raw, "unstructured banner line");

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

    #[test]
    fn read_logs_from_multi_member_gzip_file() {
        let dir = tempfile::tempdir().unwrap();
        let gz_path = dir.path().join("logcat.txt.gz");

        let member1 = "04-19 14:23:01.123  100  200 E GzipTag: boom\n\
                       \tat com.example.Gzip.run(Gzip.kt:7)\n";
        let member2 = "04-19 14:23:02.456  100  200 I GzipTag2: second member\n";

        let mut enc1 = GzEncoder::new(Vec::new(), Compression::default());
        enc1.write_all(member1.as_bytes()).unwrap();
        let mut combined = enc1.finish().unwrap();

        let mut enc2 = GzEncoder::new(Vec::new(), Compression::default());
        enc2.write_all(member2.as_bytes()).unwrap();
        combined.extend_from_slice(&enc2.finish().unwrap());

        std::fs::write(&gz_path, &combined).unwrap();

        let entries = read_logs_from_file(&gz_path).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].tag, "GzipTag");
        assert_eq!(entries[0].level, LogLevel::Error);
        assert!(entries[1].is_continuation);
        assert_eq!(entries[1].tag, "GzipTag");
        assert_eq!(entries[2].tag, "GzipTag2");
        assert_eq!(entries[2].message, "second member");
    }

    #[test]
    fn read_logs_from_bugreport_zip_orders_rotated_logd_oldest_to_newest() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bugreport-pixel9-2026.zip");

        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

            // Insert intentionally out of chronological order.
            zw.start_file("FS/data/misc/logd/logcat", opts).unwrap();
            zw.write_all(
                b"04-19 14:22:00.003  100  101 E NewestTag: crash\n\tat Foo.bar(Foo.java:1)\n",
            )
            .unwrap();

            zw.start_file("FS/data/misc/logd/logcat.01", opts).unwrap();
            zw.write_all(b"04-19 14:21:00.002  100  101 I MidTag: middle\n")
                .unwrap();

            zw.start_file("FS/data/misc/logd/logcat.02", opts).unwrap();
            zw.write_all(b"04-19 14:20:00.001  100  101 I OlderTag: older\n")
                .unwrap();

            zw.start_file("FS/data/misc/logd/logcat.10", opts).unwrap();
            zw.write_all(b"04-19 14:19:00.000  100  101 I OldestTag: oldest\n")
                .unwrap();

            zw.start_file("bugreport-pixel9-2026.txt", opts).unwrap();
            zw.write_all(
                b"------ SYSTEM LOG (logcat) ------\n04-19 14:23:00.004  1  2 I Ignored: txt\n",
            )
            .unwrap();

            zw.finish().unwrap();
        }
        std::fs::write(&zip_path, buf.into_inner()).unwrap();

        let entries = read_logs_from_file(&zip_path).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].tag, "OldestTag");
        assert_eq!(entries[1].tag, "OlderTag");
        assert_eq!(entries[2].tag, "MidTag");
        assert_eq!(entries[3].tag, "NewestTag");
        assert!(entries[4].is_continuation);
        assert_eq!(entries[4].tag, "NewestTag");
    }

    #[test]
    fn read_logs_from_bugreport_zip_extracts_sections_and_resets_parser() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("bugreport-section.zip");

        let bugreport_txt = "\
========================================================
== dumpstate: 2026-04-19 14:23:00
========================================================
Build: google/husky/husky:15
------ DUMPSYS MEMINFO ------
Total PSS: 123456K
------ MAIN AND SYSTEM LOG (logcat -v threadtime) ------
04-19 14:23:01.123  500  501 I SysTag: boot complete
04-19 14:23:02.456  500  501 E CrashTag: exception
\tat com.example.Service.start(Service.kt:99)
------ 0.123s was the duration of 'MAIN AND SYSTEM LOG' ------
------ EVENT LOG ------
04-19 14:23:03.000  500  501 I EventTag: ignored outside section
------ SYSTEM LOG (logcat -b system) ------
unstructured header in second section
04-19 14:23:04.000  500  501 W SecondTag: resumed
------ 0.050s was the duration of 'SYSTEM LOG' ------
";

        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zw.start_file("bugreport-husky-2026.txt", opts).unwrap();
            zw.write_all(bugreport_txt.as_bytes()).unwrap();
            zw.finish().unwrap();
        }
        std::fs::write(&zip_path, buf.into_inner()).unwrap();

        let entries = read_logs_from_file(&zip_path).unwrap();
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[0].tag, "SysTag");
        assert_eq!(entries[1].tag, "CrashTag");
        assert!(entries[2].is_continuation);
        assert_eq!(entries[2].tag, "CrashTag");
        // Second section must NOT inherit `CrashTag` from the first section.
        assert!(!entries[3].is_continuation);
        assert_eq!(entries[3].raw, "unstructured header in second section");
        assert_eq!(entries[4].tag, "SecondTag");
    }

    #[test]
    fn decompression_cap_rejects_oversized_streams() {
        let big = "04-19 14:23:01.123  100  200 I Tag: payload\n".repeat(100);
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(big.as_bytes()).unwrap();
        let compressed = encoder.finish().unwrap();

        let err = read_logs_from_gzip(Cursor::new(compressed), 128).unwrap_err();
        assert!(
            format!("{err:#}").contains("safety limit"),
            "unexpected error: {err:#}"
        );
    }

    #[test]
    fn missing_dash_prefixed_file_prints_v3_migration_hint() {
        let err = read_logs_from_file(Path::new("--reverse")).unwrap_err();
        let msg = format!("{err:#}");
        assert!(
            msg.contains("note: in purr v3, -f/--file opens a log file (.log/.gz/.zip); fzf is no longer used"),
            "expected v3 migration hint, got: {msg}"
        );

        let regular_err =
            read_logs_from_file(Path::new("definitely_nonexistent_purr_log_12345.log"))
                .unwrap_err();
        let regular_msg = format!("{regular_err:#}");
        assert!(
            !regular_msg.contains("fzf is no longer used"),
            "unexpected fzf hint for regular missing file: {regular_msg}"
        );
    }
}
