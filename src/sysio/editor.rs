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

//! Safe external editor launch without shell `eval` or `sh -c`.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};

use crate::config::EditorSpec;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// RAII guard for a privately-created (`0600` on Unix) temporary file that is removed on drop.
struct SecureTempFile {
    path: PathBuf,
}

impl SecureTempFile {
    fn create(prefix: &str, suffix: &str, content: &str) -> Result<Self> {
        let dir = std::env::temp_dir();
        let pid = std::process::id();

        for _ in 0..128 {
            let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let filename = format!("{prefix}{pid}-{nanos}-{seq}{suffix}");
            let path = dir.join(filename);

            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }

            match opts.open(&path) {
                Ok(mut file) => {
                    if let Err(err) = file
                        .write_all(content.as_bytes())
                        .and_then(|()| file.flush())
                    {
                        let _ = std::fs::remove_file(&path);
                        return Err(err).context("failed to write temporary editor file");
                    }
                    // Drop file handle before launching editor so editors on all OSes can open it.
                    drop(file);
                    return Ok(Self { path });
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err)
                        .with_context(|| format!("failed to create temp file {}", path.display()));
                }
            }
        }

        bail!(
            "failed to allocate unique temporary file in {}",
            dir.display()
        )
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for SecureTempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Returns `true` if the editor executable supports `+<line>` positioning before the file path.
fn supports_plus_line_arg(program: &str) -> bool {
    let base = Path::new(program)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(base, "vim" | "nvim" | "vi" | "nano" | "less")
}

/// Writes `lines` to a temporary file and opens it in `editor` directly via
/// `std::process::Command` (never via shell `eval`).
///
/// Note: The TUI caller is responsible for leaving alternate screen & disabling raw mode
/// before calling this, and restoring them afterwards.
pub fn open_in_editor(lines: &[String], editor: &EditorSpec) -> Result<()> {
    open_in_editor_at_line(lines, editor, None)
}

/// Writes `lines` to a secure temporary file and opens it in `editor`, optionally jumping to
/// 1-based `initial_line` when `editor` is `vim`, `nvim`, `vi`, `nano`, or `less`.
pub fn open_in_editor_at_line(
    lines: &[String],
    editor: &EditorSpec,
    initial_line: Option<usize>,
) -> Result<()> {
    if editor.program.trim().is_empty() {
        bail!("editor program cannot be empty");
    }

    let mut content = String::new();
    for line in lines {
        content.push_str(line);
        content.push('\n');
    }

    let temp_file = SecureTempFile::create("purr-edit-", ".log", &content)?;

    let mut cmd = Command::new(&editor.program);
    cmd.args(&editor.args);
    if let Some(line_num) = initial_line {
        if line_num >= 1 && supports_plus_line_arg(&editor.program) {
            cmd.arg(format!("+{line_num}"));
        }
    }
    cmd.arg(temp_file.path());

    let status = cmd
        .status()
        .with_context(|| format!("failed to launch editor '{}'", editor.program))?;

    if !status.success() {
        bail!("editor '{}' exited with status {status}", editor.program);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plus_line_arg_detection() {
        assert!(supports_plus_line_arg("vim"));
        assert!(supports_plus_line_arg("/usr/bin/nvim"));
        assert!(supports_plus_line_arg("nano"));
        assert!(supports_plus_line_arg("less"));
        assert!(!supports_plus_line_arg("code"));
        assert!(!supports_plus_line_arg("subl"));
    }

    #[cfg(unix)]
    #[test]
    fn open_in_editor_writes_temp_file_safely_without_shell_injection() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let copied_path = dir.path().join("editor_seen.log");
        let pwn_path = dir.path().join("pwned");

        // Use `cp <dst>`? No, `cp` takes src then dst, so use a tiny shell-free wrapper script
        // or `cp -t <dir>`? Better: write an executable script in tempdir that records args & file.
        let script = dir.path().join("fake_editor.sh");
        std::fs::write(
            &script,
            format!("#!/bin/sh\ncp \"$1\" \"{}\"\n", copied_path.display()),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();

        let lines = vec![
            format!("safe line; touch {}", pwn_path.display()),
            format!(
                "$(touch {}) `touch {}`",
                pwn_path.display(),
                pwn_path.display()
            ),
        ];

        let spec = EditorSpec {
            program: script.to_string_lossy().into_owned(),
            args: Vec::new(),
        };
        open_in_editor(&lines, &spec).unwrap();

        assert!(!pwn_path.exists(), "log content must never be executed");
        let content = std::fs::read_to_string(&copied_path).unwrap();
        assert_eq!(content, format!("{}\n{}\n", lines[0], lines[1]));
    }

    #[cfg(unix)]
    #[test]
    fn editor_spec_with_shell_metacharacters_is_not_evaled() {
        let dir = tempfile::tempdir().unwrap();
        let pwn_path = dir.path().join("pwned_editor");

        // If an implementation used `sh -c "$EDITOR $file"`, this would create `pwn_path`.
        let spec = EditorSpec {
            program: format!("true; touch {}", pwn_path.display()),
            args: Vec::new(),
        };
        let err = open_in_editor(&["hello".to_owned()], &spec);
        assert!(err.is_err(), "non-existent literal program name must fail");
        assert!(
            !pwn_path.exists(),
            "shell metacharacters in editor must not execute"
        );
    }

    #[cfg(unix)]
    #[test]
    fn secure_temp_file_has_0600_permissions_and_cleans_up() {
        use std::os::unix::fs::PermissionsExt;

        let path;
        {
            let tmp = SecureTempFile::create("purr-edit-", ".log", "secret log\n").unwrap();
            path = tmp.path().to_path_buf();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert!(!path.exists(), "temp file should be deleted on drop");
    }
}
