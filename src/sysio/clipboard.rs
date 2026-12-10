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

//! Native clipboard and built-in OSC-52 support (with tmux and GNU screen DCS passthrough).
//!
//! All external clipboard commands receive text strictly over `stdin` (`Stdio::piped()`) and are
//! invoked directly via `std::process::Command` with zero shell interpretation.

#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::Write;
use std::process::{Command, Stdio};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::Engine;

use crate::config::ClipboardMode;

/// Safe maximum length (in bytes) of an emitted OSC-52 escape sequence.
///
/// Many terminals enforce a ~100 KB limit on OSC-52 payloads; rejecting larger sequences avoids
/// partial copies or terminal parser hangs.
pub const MAX_OSC52_SEQUENCE_BYTES: usize = 100_000;

/// Chunk size (in base64 bytes) used when wrapping OSC-52 payloads in GNU `screen` DCS sequences.
/// GNU `screen` limits each DCS block to 768 bytes; 76-byte chunks match standard `osc52.sh`.
const SCREEN_DCS_CHUNK_LEN: usize = 76;

/// Formats an OSC-52 escape sequence for `text`, applying DCS passthrough wrapping
/// when running inside `tmux` or GNU `screen`.
///
/// If both `in_tmux` and `in_screen` are `true`, `tmux` takes precedence.
pub fn format_osc52(text: &str, in_tmux: bool, in_screen: bool) -> String {
    let encoded = BASE64_STANDARD.encode(text.as_bytes());
    format_osc52_encoded(&encoded, in_tmux, in_screen)
}

/// Formats an OSC-52 escape sequence for `text`, detecting `tmux` or GNU `screen` from `term` and
/// `in_tmux`, and rejecting sequences that exceed [`MAX_OSC52_SEQUENCE_BYTES`].
pub fn format_osc52_checked(text: &str, term: Option<&str>, in_tmux: bool) -> Result<String> {
    // Fast-path reject before allocating a large base64 buffer.
    let estimated_b64_len = text.len().div_ceil(3).saturating_mul(4);
    if estimated_b64_len > MAX_OSC52_SEQUENCE_BYTES {
        bail!(
            "OSC-52 payload too large (estimated {estimated_b64_len} bytes exceeds limit of {MAX_OSC52_SEQUENCE_BYTES} bytes)"
        );
    }

    let is_tmux = in_tmux || term.is_some_and(|t| t.starts_with("tmux"));
    let is_screen = !is_tmux && term.is_some_and(|t| t.starts_with("screen"));

    let encoded = BASE64_STANDARD.encode(text.as_bytes());
    let seq = format_osc52_encoded(&encoded, is_tmux, is_screen);
    if seq.len() > MAX_OSC52_SEQUENCE_BYTES {
        bail!(
            "OSC-52 sequence too large ({} bytes exceeds limit of {MAX_OSC52_SEQUENCE_BYTES} bytes)",
            seq.len()
        );
    }
    Ok(seq)
}

fn format_osc52_encoded(encoded: &str, in_tmux: bool, in_screen: bool) -> String {
    if in_tmux {
        // tmux DCS passthrough requires doubling inner ESC bytes.
        format!("\x1bPtmux;\x1b\x1b]52;c;{encoded}\x07\x1b\\")
    } else if in_screen {
        // GNU screen requires chunking DCS sequences well below its 768-byte buffer limit.
        if encoded.len() <= SCREEN_DCS_CHUNK_LEN {
            return format!("\x1bP\x1b]52;c;{encoded}\x07\x1b\\");
        }
        let mut out =
            String::with_capacity(encoded.len() + (encoded.len() / SCREEN_DCS_CHUNK_LEN + 2) * 8);
        let chunks: Vec<&str> = encoded
            .as_bytes()
            .chunks(SCREEN_DCS_CHUNK_LEN)
            .map(|c| {
                // Base64 output is strictly ASCII.
                std::str::from_utf8(c).expect("base64 is valid ASCII")
            })
            .collect();
        let last_idx = chunks.len() - 1;
        for (idx, chunk) in chunks.into_iter().enumerate() {
            out.push_str("\x1bP");
            if idx == 0 {
                out.push_str("\x1b]52;c;");
            }
            out.push_str(chunk);
            if idx == last_idx {
                out.push('\x07');
            }
            out.push_str("\x1b\\");
        }
        out
    } else {
        format!("\x1b]52;c;{encoded}\x07")
    }
}

/// Copies `text` to the system clipboard using the configured [`ClipboardMode`].
///
/// Returns the name of the backend used (e.g. `"pbcopy"`, `"wl-copy"`, `"xclip"`, `"xsel"`,
/// `"OSC-52"`, or the external program name). Never passes `text` through a shell.
pub fn copy_to_clipboard(text: &str, mode: &ClipboardMode) -> Result<String> {
    match mode {
        ClipboardMode::Osc52Only => {
            write_osc52_to_terminal(text)?;
            Ok("OSC-52".to_owned())
        }
        ClipboardMode::External { program, args } => {
            if program.trim().is_empty() {
                bail!("external clipboard program cannot be empty");
            }
            pipe_to_command(program, args, text).with_context(|| {
                format!("failed to copy via external clipboard command '{program}'")
            })?;
            Ok(program.clone())
        }
        ClipboardMode::Auto => copy_auto(text),
    }
}

fn copy_auto(text: &str) -> Result<String> {
    let is_ssh = std::env::var_os("SSH_TTY").is_some()
        || std::env::var_os("SSH_CONNECTION").is_some()
        || std::env::var_os("SSH_CLIENT").is_some();

    #[cfg(target_os = "macos")]
    {
        if !is_ssh && pipe_to_command("pbcopy", &[], text).is_ok() {
            return Ok("pbcopy".to_owned());
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if !is_ssh {
            if std::env::var_os("WAYLAND_DISPLAY").is_some()
                && pipe_to_command("wl-copy", &[], text).is_ok()
            {
                return Ok("wl-copy".to_owned());
            }
            if std::env::var_os("DISPLAY").is_some() {
                let xclip_args = ["-selection".to_owned(), "clipboard".to_owned()];
                if pipe_to_command("xclip", &xclip_args, text).is_ok() {
                    return Ok("xclip".to_owned());
                }
                let xsel_args = ["--clipboard".to_owned(), "--input".to_owned()];
                if pipe_to_command("xsel", &xsel_args, text).is_ok() {
                    return Ok("xsel".to_owned());
                }
            }
        }
    }

    #[cfg(windows)]
    {
        if !is_ssh && pipe_to_command("clip", &[], text).is_ok() {
            return Ok("clip".to_owned());
        }
    }

    write_osc52_to_terminal(text)?;
    Ok("OSC-52".to_owned())
}

/// Spawns `program` directly with `args` (no shell) and writes `text` to its stdin.
pub(crate) fn pipe_to_command(program: &str, args: &[String], text: &str) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn clipboard command '{program}'"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .with_context(|| format!("failed to write clipboard text to '{program}' stdin"))?;
    }

    let status = child
        .wait()
        .with_context(|| format!("failed to wait for clipboard command '{program}'"))?;

    if !status.success() {
        bail!("clipboard command '{program}' exited with status {status}");
    }
    Ok(())
}

fn write_osc52_to_terminal(text: &str) -> Result<()> {
    let term = std::env::var("TERM").ok();
    let in_tmux = std::env::var_os("TMUX").is_some();
    let seq = format_osc52_checked(text, term.as_deref(), in_tmux)?;

    #[cfg(unix)]
    {
        if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
            tty.write_all(seq.as_bytes())
                .context("failed to write OSC-52 sequence to /dev/tty")?;
            tty.flush().context("failed to flush /dev/tty")?;
            return Ok(());
        }
    }

    let mut stdout = std::io::stdout().lock();
    stdout
        .write_all(seq.as_bytes())
        .context("failed to write OSC-52 sequence to stdout")?;
    stdout.flush().context("failed to flush stdout")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc52_plain_format() {
        let seq = format_osc52("hello world", false, false);
        assert_eq!(seq, "\x1b]52;c;aGVsbG8gd29ybGQ=\x07");

        let checked = format_osc52_checked("hello world", Some("xterm-256color"), false).unwrap();
        assert_eq!(checked, seq);
    }

    #[test]
    fn osc52_tmux_format_from_flag_or_term() {
        let expected = "\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\";
        assert_eq!(format_osc52("hello", true, false), expected);
        assert_eq!(
            format_osc52_checked("hello", Some("screen-256color"), true).unwrap(),
            expected
        );
        assert_eq!(
            format_osc52_checked("hello", Some("tmux-256color"), false).unwrap(),
            expected
        );
    }

    #[test]
    fn osc52_screen_short_and_chunked() {
        let short = format_osc52("hello", false, true);
        assert_eq!(short, "\x1bP\x1b]52;c;aGVsbG8=\x07\x1b\\");
        assert_eq!(
            format_osc52_checked("hello", Some("screen-256color"), false).unwrap(),
            short
        );

        // 120 bytes -> 160 base64 chars -> 3 DCS chunks (76 + 76 + 8).
        let long_text = "A".repeat(120);
        let chunked = format_osc52_checked(&long_text, Some("screen"), false).unwrap();
        assert!(chunked.starts_with("\x1bP\x1b]52;c;"));
        assert!(chunked.ends_with("\x07\x1b\\"));
        assert_eq!(chunked.matches("\x1bP").count(), 3);
        assert_eq!(chunked.matches("\x1b\\").count(), 3);

        // Stripping DCS wrappers recovers the exact plain OSC-52 sequence.
        let unwrapped = chunked.replace("\x1bP", "").replace("\x1b\\", "");
        assert_eq!(unwrapped, format_osc52(&long_text, false, false));
    }

    #[test]
    fn osc52_rejects_oversized_payload() {
        let oversized = "x".repeat(MAX_OSC52_SEQUENCE_BYTES);
        let err = format_osc52_checked(&oversized, Some("xterm-256color"), false).unwrap_err();
        assert!(err.to_string().contains("too large"));
    }

    #[cfg(unix)]
    #[test]
    fn external_clipboard_pipes_stdin_without_shell_injection() {
        let dir = tempfile::tempdir().unwrap();
        let out_file = dir.path().join("captured.txt");
        let pwn_file = dir.path().join("pwned");

        // Payload containing shell metacharacters, command substitution, and quotes.
        let payload = format!(
            "log line; touch {} && $(touch {}) `touch {}` '\"$HOME",
            pwn_file.display(),
            pwn_file.display(),
            pwn_file.display()
        );

        let mode = ClipboardMode::External {
            program: "tee".to_owned(),
            args: vec![out_file.to_string_lossy().into_owned()],
        };
        let backend = copy_to_clipboard(&payload, &mode).unwrap();
        assert_eq!(backend, "tee");

        assert!(!pwn_file.exists(), "command injection must never execute");
        let captured = std::fs::read_to_string(&out_file).unwrap();
        assert_eq!(captured, payload);
    }
}
