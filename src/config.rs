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

use std::path::PathBuf;

use directories::ProjectDirs;

use crate::cli::CliArgs;

/// Parsed editor command (executable + fixed arguments) resolved without shell `eval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl EditorSpec {
    /// Parses an editor string such as `"code --wait"` or `"/usr/bin/vim"` into program + args
    /// without invoking any shell. Returns `None` if the input is empty or whitespace-only.
    pub fn parse_no_shell(raw: &str) -> Option<Self> {
        let mut parts = raw.split_whitespace();
        let program = parts.next()?.to_owned();
        let args = parts.map(str::to_owned).collect();
        Some(Self { program, args })
    }
}

/// Strategy used when copying text to the clipboard (Ctrl-Y / Ctrl-\).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardMode {
    /// Auto-detect native clipboard (`pbcopy`, `wl-copy`, `xclip`, `xsel`), falling back to OSC-52.
    Auto,
    /// Use an explicit external command from `$COPY_PROGRAM` (parsed without shell `eval`).
    External { program: String, args: Vec<String> },
    /// Always emit OSC-52 escape sequence directly to the controlling terminal.
    Osc52Only,
}

/// Runtime application configuration derived from environment variables, XDG paths, and CLI args.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Path to the persistent query history file (created with `0600` permissions on Unix).
    pub history_path: PathBuf,
    /// Editor command used for Ctrl-V (resolved from `$EDITOR_PURR`, `$EDITOR`, `$VISUAL`, or `vim`).
    pub editor: EditorSpec,
    /// Clipboard backend configuration (honors `$COPY_PROGRAM` and `$PURR_CLIPBOARD`).
    pub clipboard_mode: ClipboardMode,
    /// Maximum number of entries retained in `LogStore`.
    pub max_lines: usize,
    /// Maximum number of entries retained in persistent query history.
    pub max_history_entries: usize,
    /// Debounce duration (ms) before persisting a stable query to history (purr v2.0.5: 3500ms).
    pub history_save_delay_ms: u64,
    /// Number of lines before and after the selected line shown in F9/F10 context previews.
    pub context_radius: usize,
    /// Directory used for bugreports and exported logs (defaults to `std::env::temp_dir()`).
    pub export_dir: PathBuf,
}

impl AppConfig {
    /// Builds an `AppConfig` from the current process environment and parsed CLI arguments.
    pub fn from_env_and_cli(cli: &CliArgs) -> Self {
        Self {
            history_path: resolve_history_path(),
            editor: resolve_editor(),
            clipboard_mode: resolve_clipboard_mode(),
            max_lines: cli.max_lines.max(1),
            max_history_entries: 500,
            history_save_delay_ms: 3_500,
            context_radius: 200,
            export_dir: std::env::temp_dir(),
        }
    }
}

/// Resolves the XDG-compliant path for `purr` query history.
///
/// Prefers `ProjectDirs::from("com", "google", "purr")` state/data directory, falling back to
/// `$HOME/.local/share/purr/history.txt` or `<temp_dir>/purr_history.txt`.
pub fn resolve_history_path() -> PathBuf {
    if let Some(proj) = ProjectDirs::from("com", "google", "purr") {
        let base = proj.state_dir().unwrap_or_else(|| proj.data_local_dir());
        return base.join("history.txt");
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("purr")
            .join("history.txt");
    }
    std::env::temp_dir().join("purr_history.txt")
}

/// Resolves the text editor without using shell `eval`.
///
/// Precedence: `$EDITOR_PURR` -> `$EDITOR` -> `$VISUAL` -> `"vim"`.
pub fn resolve_editor() -> EditorSpec {
    for var in ["EDITOR_PURR", "EDITOR", "VISUAL"] {
        if let Ok(val) = std::env::var(var) {
            if let Some(spec) = EditorSpec::parse_no_shell(&val) {
                return spec;
            }
        }
    }
    EditorSpec {
        program: "vim".to_owned(),
        args: Vec::new(),
    }
}

/// Resolves clipboard mode from `$PURR_CLIPBOARD` / `$COPY_PROGRAM` without shell `eval`.
pub fn resolve_clipboard_mode() -> ClipboardMode {
    if let Ok(val) = std::env::var("PURR_CLIPBOARD") {
        if val.eq_ignore_ascii_case("osc52") {
            return ClipboardMode::Osc52Only;
        }
    }
    if let Ok(val) = std::env::var("COPY_PROGRAM") {
        let trimmed = val.trim();
        if trimmed.eq_ignore_ascii_case("osc52") {
            return ClipboardMode::Osc52Only;
        }
        if let Some(spec) = EditorSpec::parse_no_shell(trimmed) {
            return ClipboardMode::External {
                program: spec.program,
                args: spec.args,
            };
        }
    }
    ClipboardMode::Auto
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_spec_splits_without_shell() {
        let spec = EditorSpec::parse_no_shell("code --wait -n").unwrap();
        assert_eq!(spec.program, "code");
        assert_eq!(spec.args, vec!["--wait", "-n"]);
        assert!(EditorSpec::parse_no_shell("   ").is_none());
    }

    #[test]
    fn history_path_ends_with_history_txt() {
        let path = resolve_history_path();
        assert_eq!(path.file_name().and_then(|n| n.to_str()), Some("history.txt"));
    }
}
