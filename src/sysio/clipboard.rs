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

/// Safe maximum length (in bytes) of the pre-DCS-wrapped OSC-52 escape sequence
/// (`\x1b]52;c;<base64>\x07`).
///
/// Many terminals enforce a ~100 KB limit on OSC-52 payloads; rejecting larger sequences avoids
/// partial copies or terminal parser hangs.
pub const MAX_OSC52_SEQUENCE_BYTES: usize = 100_000;

/// Fixed framing bytes in a plain OSC-52 sequence: `"\x1b]52;c;"` (7) + `"\x07"` (1).
const PLAIN_OSC52_OVERHEAD: usize = 8;

/// Chunk size (in base64 bytes) used when wrapping OSC-52 payloads in GNU `screen` DCS sequences.
/// GNU `screen` limits each DCS block to 768 bytes; 76-byte chunks match standard `osc52.sh`.
const SCREEN_DCS_CHUNK_LEN: usize = 76;

/// Returns `true` if environment variable `name` is set and non-empty.
fn env_var_non_empty(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| !v.is_empty())
}

/// Returns `true` if any standard SSH session environment variable is set and non-empty.
#[cfg(any(target_os = "macos", windows, test))]
fn is_ssh_session_from_env(
    ssh_tty: Option<&str>,
    ssh_connection: Option<&str>,
    ssh_client: Option<&str>,
) -> bool {
    ssh_tty.is_some_and(|v| !v.is_empty())
        || ssh_connection.is_some_and(|v| !v.is_empty())
        || ssh_client.is_some_and(|v| !v.is_empty())
}

/// Formats an OSC-52 escape sequence for `text`, applying DCS passthrough wrapping
/// when running inside `tmux` or GNU `screen`.
///
/// If both `in_tmux` and `in_screen` are `true`, `tmux` takes precedence.
pub fn format_osc52(text: &str, in_tmux: bool, in_screen: bool) -> String {
    let encoded = BASE64_STANDARD.encode(text.as_bytes());
    format_osc52_encoded(&encoded, in_tmux, in_screen)
}

/// Formats an OSC-52 escape sequence for `text`, detecting `tmux` or GNU `screen` from `term` and
/// `in_tmux`, and rejecting sequences whose pre-DCS-wrapped OSC-52 length exceeds
/// [`MAX_OSC52_SEQUENCE_BYTES`].
pub fn format_osc52_checked(text: &str, term: Option<&str>, in_tmux: bool) -> Result<String> {
    // Fast-path reject before allocating a large base64 buffer.
    let estimated_plain_len = text
        .len()
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(PLAIN_OSC52_OVERHEAD);
    if estimated_plain_len > MAX_OSC52_SEQUENCE_BYTES {
        bail!(
            "OSC-52 payload too large (plain sequence {estimated_plain_len} bytes exceeds limit of {MAX_OSC52_SEQUENCE_BYTES} bytes)"
        );
    }

    let is_tmux = in_tmux || term.is_some_and(|t| t.starts_with("tmux"));
    let is_screen = !is_tmux && term.is_some_and(|t| t.starts_with("screen"));

    let encoded = BASE64_STANDARD.encode(text.as_bytes());
    let plain_len = encoded.len().saturating_add(PLAIN_OSC52_OVERHEAD);
    if plain_len > MAX_OSC52_SEQUENCE_BYTES {
        bail!(
            "OSC-52 sequence too large ({plain_len} bytes exceeds limit of {MAX_OSC52_SEQUENCE_BYTES} bytes)"
        );
    }

    Ok(format_osc52_encoded(&encoded, is_tmux, is_screen))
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
            pipe_to_command(program, args, text, true).with_context(|| {
                format!("failed to copy via external clipboard command '{program}'")
            })?;
            Ok(program.clone())
        }
        ClipboardMode::Auto => copy_auto(text),
    }
}

fn copy_auto(text: &str) -> Result<String> {
    #[cfg(any(target_os = "macos", windows))]
    let is_ssh = is_ssh_session_from_env(
        std::env::var("SSH_TTY").ok().as_deref(),
        std::env::var("SSH_CONNECTION").ok().as_deref(),
        std::env::var("SSH_CLIENT").ok().as_deref(),
    );

    #[cfg(target_os = "macos")]
    {
        if !is_ssh && pipe_to_command("pbcopy", &[], text, false).is_ok() {
            return Ok("pbcopy".to_owned());
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    {
        // Allow wl-copy/xclip/xsel whenever WAYLAND_DISPLAY/DISPLAY is non-empty,
        // including over `ssh -X` / `ssh -Y` forwarding.
        if env_var_non_empty("WAYLAND_DISPLAY")
            && pipe_to_command("wl-copy", &[], text, false).is_ok()
        {
            return Ok("wl-copy".to_owned());
        }
        if env_var_non_empty("DISPLAY") {
            let xclip_args = ["-selection".to_owned(), "clipboard".to_owned()];
            if pipe_to_command("xclip", &xclip_args, text, false).is_ok() {
                return Ok("xclip".to_owned());
            }
            let xsel_args = ["--clipboard".to_owned(), "--input".to_owned()];
            if pipe_to_command("xsel", &xsel_args, text, false).is_ok() {
                return Ok("xsel".to_owned());
            }
        }
    }

    #[cfg(windows)]
    {
        if !is_ssh && pipe_to_command("clip", &[], text, false).is_ok() {
            return Ok("clip".to_owned());
        }
    }

    write_osc52_to_terminal(text)?;
    Ok("OSC-52".to_owned())
}

/// Spawns `program` directly with `args` (no shell) and writes `text` to its stdin.
///
/// Always reaps the child process with `child.wait()` even if writing to `stdin` fails (e.g.
/// `EPIPE`), preventing zombie processes. When `forward_stdout_to_tty` is `true` (for user-defined
/// `ClipboardMode::External` commands such as OSC-52 helper scripts), stdout is attached to
/// `/dev/tty` on Unix (falling back to inherited stdout).
pub(crate) fn pipe_to_command(
    program: &str,
    args: &[String],
    text: &str,
    forward_stdout_to_tty: bool,
) -> Result<()> {
    let stdout_cfg = if forward_stdout_to_tty {
        #[cfg(unix)]
        {
            OpenOptions::new()
                .write(true)
                .open("/dev/tty")
                .map(Stdio::from)
                .unwrap_or_else(|_| Stdio::inherit())
        }
        #[cfg(not(unix))]
        {
            Stdio::inherit()
        }
    } else {
        Stdio::null()
    };

    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(stdout_cfg)
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("failed to spawn clipboard command '{program}'"))?;

    let write_result = if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes())
    } else {
        Ok(())
    };

    // Always wait on the child to prevent zombie processes even if `write_all` hit EPIPE.
    let status = child
        .wait()
        .with_context(|| format!("failed to wait for clipboard command '{program}'"))?;

    if !status.success() {
        bail!("clipboard command '{program}' exited with status {status}");
    }
    write_result.with_context(|| format!("failed to write clipboard text to '{program}' stdin"))?;
    Ok(())
}

fn write_osc52_to_terminal(text: &str) -> Result<()> {
    let term = std::env::var("TERM").ok();
    let in_tmux = env_var_non_empty("TMUX");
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
    fn osc52_size_check_is_pre_dcs_wrap() {
        // Max plain OSC-52 payload: 99,992 base64 bytes + 8 framing bytes = 100,000 bytes.
        // 74,994 raw bytes -> 99,992 base64 bytes -> plain sequence is exactly 100,000 bytes.
        let exact_max = "x".repeat(74_994);
        assert!(format_osc52_checked(&exact_max, Some("xterm-256color"), false).is_ok());
        // Inside tmux or screen, DCS framing exceeds 100,000 bytes, but pre-DCS check allows it.
        let tmux_seq = format_osc52_checked(&exact_max, Some("tmux-256color"), true).unwrap();
        assert!(tmux_seq.len() > MAX_OSC52_SEQUENCE_BYTES);
        let screen_seq = format_osc52_checked(&exact_max, Some("screen-256color"), false).unwrap();
        assert!(screen_seq.len() > MAX_OSC52_SEQUENCE_BYTES);

        // One more raw byte pushes base64 to 99,996 + 8 = 100,004 > 100,000 -> rejected.
        let over_max = "x".repeat(74_995);
        let err = format_osc52_checked(&over_max, Some("xterm-256color"), false).unwrap_err();
        assert!(err.to_string().contains("too large"));
    }

    #[test]
    fn empty_ssh_and_tmux_env_values_are_treated_as_unset() {
        assert!(!is_ssh_session_from_env(Some(""), Some(""), Some("")));
        assert!(!is_ssh_session_from_env(None, None, None));
        assert!(is_ssh_session_from_env(Some("/dev/pts/0"), None, None));
        assert!(is_ssh_session_from_env(None, Some("1.2.3.4 1 2 3"), None));
        assert!(is_ssh_session_from_env(None, None, Some("1.2.3.4 1 2")));

        // Empty TERM and in_tmux=false produce plain OSC-52 (never tmux/screen).
        let seq = format_osc52_checked("hi", Some(""), false).unwrap();
        assert_eq!(seq, "\x1b]52;c;aGk=\x07");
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

    #[cfg(unix)]
    #[test]
    fn pipe_to_command_reaps_child_on_epipe() {
        // `false` exits immediately without reading stdin, triggering EPIPE on large input.
        let big = "a".repeat(256 * 1024);
        let err = pipe_to_command("false", &[], &big, false).unwrap_err();
        assert!(
            err.to_string().contains("exited with status"),
            "expected exit status after reaping child, got: {err}"
        );
    }
}
