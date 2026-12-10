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

use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::Deserialize;

use crate::cli::{split_args_no_shell, CliArgs, DEFAULT_MAX_LINES};
use crate::model::{ExportFormat, FilterPreset, ThemeName};

/// Parsed editor command (executable + fixed arguments) resolved without shell `eval`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditorSpec {
    pub program: String,
    pub args: Vec<String>,
}

impl EditorSpec {
    /// Parses an editor string such as `"code --wait"`, `'vim -c "set nowrap"'`, or
    /// `'"/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code" --wait'`
    /// into program + args without invoking any shell. Returns `None` if empty.
    pub fn parse_no_shell(raw: &str) -> Option<Self> {
        let mut parts = split_args_no_shell(raw).into_iter();
        let program = parts.next()?;
        if program.is_empty() {
            return None;
        }
        let args = parts.collect();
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

/// Optional user configuration file schema (`~/.config/purr/config.toml` or `$PURR_CONFIG`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileConfig {
    pub theme: Option<ThemeName>,
    pub max_lines: Option<usize>,
    pub line_wrap: Option<bool>,
    pub relative_time: Option<bool>,
    pub mouse_enabled: Option<bool>,
    pub export_format: Option<ExportFormat>,
    pub context_radius: Option<usize>,
    pub history_save_delay_ms: Option<u64>,
    #[serde(default)]
    pub presets: Vec<FilterPreset>,
}

/// Runtime application configuration derived from `config.toml`, env vars, XDG paths, and CLI args.
#[derive(Debug, Clone)]
pub struct AppConfig {
    /// Path to the persistent query history file (created with `0600` permissions on Unix).
    pub history_path: PathBuf,
    /// Path to the optional TOML config file (`~/.config/purr/config.toml` or `$PURR_CONFIG`).
    pub config_path: PathBuf,
    /// Editor command used for Ctrl-V (resolved from `$EDITOR_PURR`, `$EDITOR`, `$VISUAL`, or `vim`).
    pub editor: EditorSpec,
    /// Clipboard backend configuration (honors `$COPY_PROGRAM` and `$PURR_CLIPBOARD`).
    pub clipboard_mode: ClipboardMode,
    /// Active UI color theme.
    pub theme: ThemeName,
    /// Whether long log lines wrap by default (`Alt-W` toggles at runtime).
    pub line_wrap: bool,
    /// Whether the relative time-delta column (`+12ms`) is shown by default (`Alt-T` toggles).
    pub relative_time: bool,
    /// Whether mouse capture is enabled by default (`Alt-M` toggles at runtime).
    pub mouse_enabled: bool,
    /// Default export format (`Ctrl-E`).
    pub export_format: ExportFormat,
    /// Built-in + user-configured filter presets (`Alt-P`).
    pub presets: Vec<FilterPreset>,
    /// Non-fatal diagnostic if `config.toml` existed but could not be read/parsed.
    pub config_warning: Option<String>,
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
    /// Builds an `AppConfig` from `config.toml`, the current process environment, and CLI args.
    pub fn from_env_and_cli(cli: &CliArgs) -> Self {
        let config_path = resolve_config_path();
        Self::from_config_file_and_cli(&config_path, cli)
    }

    /// Loads configuration from a specific `config_path` (testable without mutating global env).
    pub fn from_config_file_and_cli(config_path: &Path, cli: &CliArgs) -> Self {
        let (file_cfg, config_warning) = load_file_config(config_path);

        let max_lines = cli
            .max_lines
            .or(file_cfg.max_lines)
            .unwrap_or(DEFAULT_MAX_LINES)
            .max(1);

        let presets = merge_presets(default_presets(), file_cfg.presets);

        Self {
            history_path: resolve_history_path(),
            config_path: config_path.to_path_buf(),
            editor: resolve_editor(),
            clipboard_mode: resolve_clipboard_mode(),
            theme: cli.theme.or(file_cfg.theme).unwrap_or_default(),
            line_wrap: file_cfg.line_wrap.unwrap_or(false),
            relative_time: file_cfg.relative_time.unwrap_or(false),
            mouse_enabled: file_cfg.mouse_enabled.unwrap_or(false),
            export_format: cli
                .export_format
                .or(file_cfg.export_format)
                .unwrap_or_default(),
            presets,
            config_warning,
            max_lines,
            max_history_entries: 500,
            history_save_delay_ms: file_cfg.history_save_delay_ms.unwrap_or(3_500),
            context_radius: file_cfg.context_radius.unwrap_or(200).clamp(1, 5_000),
            export_dir: std::env::temp_dir(),
        }
    }

    /// Finds a preset by name (case-insensitive).
    pub fn find_preset(&self, name: &str) -> Option<&FilterPreset> {
        self.presets
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(name))
    }
}

/// Built-in Android debugging filter presets available out of the box via `Alt-P` / `--preset`.
pub fn default_presets() -> Vec<FilterPreset> {
    vec![
        FilterPreset {
            name: "crashes".to_owned(),
            description: Some("Fatal exceptions, AndroidRuntime, and native tombstones".to_owned()),
            query: "/FATAL\\s+EXCEPTION|AndroidRuntime|SIGSEGV|SIGABRT|tombstone/i".to_owned(),
            stream: Some("error".to_owned()),
        },
        FilterPreset {
            name: "anr".to_owned(),
            description: Some("Application Not Responding diagnostics".to_owned()),
            query:
                "/ANR\\s+in|Application\\s+Not\\s+Responding|Input\\s+dispatching\\s+timed\\s+out/i"
                    .to_owned(),
            stream: Some("warn".to_owned()),
        },
        FilterPreset {
            name: "gc".to_owned(),
            description: Some("ART garbage collection and heap pauses".to_owned()),
            query: "/GC_CONCURRENT|GC_FOR_ALLOC|Background\\s+concurrent|Freed\\s+[0-9]+/i"
                .to_owned(),
            stream: Some("info".to_owned()),
        },
        FilterPreset {
            name: "oom".to_owned(),
            description: Some("OutOfMemoryError and lowmemorykiller events".to_owned()),
            query: "/OutOfMemoryError|lowmemorykiller|lmkd/i".to_owned(),
            stream: Some("warn".to_owned()),
        },
        FilterPreset {
            name: "strictmode".to_owned(),
            description: Some("StrictMode disk/network policy violations".to_owned()),
            query: "tag:StrictMode".to_owned(),
            stream: Some("verbose".to_owned()),
        },
    ]
}

fn merge_presets(
    mut builtins: Vec<FilterPreset>,
    user_presets: Vec<FilterPreset>,
) -> Vec<FilterPreset> {
    for preset in user_presets {
        if let Some(existing) = builtins
            .iter_mut()
            .find(|b| b.name.eq_ignore_ascii_case(&preset.name))
        {
            *existing = preset;
        } else {
            builtins.push(preset);
        }
    }
    builtins
}

/// Loads `FileConfig` from `path` if it exists; returns default + non-fatal warning on errors.
pub fn load_file_config(path: &Path) -> (FileConfig, Option<String>) {
    match std::fs::read_to_string(path) {
        Ok(contents) => match toml::from_str::<FileConfig>(&contents) {
            Ok(cfg) => (cfg, None),
            Err(err) => (
                FileConfig::default(),
                Some(format!("Invalid config {}: {}", path.display(), err)),
            ),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => (FileConfig::default(), None),
        Err(err) => (
            FileConfig::default(),
            Some(format!("Failed to read {}: {}", path.display(), err)),
        ),
    }
}

/// Resolves the path to `purr`'s TOML config file.
///
/// Honors `$PURR_CONFIG`, then `$XDG_CONFIG_HOME/purr/config.toml` / `$HOME/.config/purr/config.toml`,
/// falling back to `ProjectDirs::from("com", "google", "purr")` or a dedicated `purr_state`
/// subdirectory inside `temp_dir()` (never `temp_dir()` directly).
pub fn resolve_config_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("PURR_CONFIG") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("purr").join("config.toml");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(".config")
                .join("purr")
                .join("config.toml");
        }
    }
    if let Some(proj) = ProjectDirs::from("com", "google", "purr") {
        return proj.config_dir().join("config.toml");
    }
    std::env::temp_dir().join("purr_state").join("config.toml")
}

/// Resolves the XDG-compliant path for `purr` query history.
///
/// Honors explicit `$XDG_STATE_HOME` / `$XDG_DATA_HOME` across all Unix platforms (including
/// macOS), then `ProjectDirs::from("com", "google", "purr")`, then `$HOME/.local/share/purr`,
/// falling back to `<temp_dir>/purr_state/history.txt` (never `<temp_dir>/` directly so
/// `chmod 0700` never touches `/tmp`).
pub fn resolve_history_path() -> PathBuf {
    for var in ["XDG_STATE_HOME", "XDG_DATA_HOME"] {
        if let Ok(xdg) = std::env::var(var) {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("purr").join("history.txt");
            }
        }
    }
    if let Some(proj) = ProjectDirs::from("com", "google", "purr") {
        let base = proj.state_dir().unwrap_or_else(|| proj.data_local_dir());
        return base.join("history.txt");
    }
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed)
                .join(".local")
                .join("share")
                .join("purr")
                .join("history.txt");
        }
    }
    std::env::temp_dir().join("purr_state").join("history.txt")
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

/// Parses a `$COPY_PROGRAM` / `$PURR_CLIPBOARD` value into a [`ClipboardMode`] without shell `eval`.
pub fn parse_clipboard_program(val: &str) -> Option<ClipboardMode> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("osc52") || trimmed.eq_ignore_ascii_case("osc52_copy") {
        return Some(ClipboardMode::Osc52Only);
    }
    EditorSpec::parse_no_shell(trimmed).map(|spec| ClipboardMode::External {
        program: spec.program,
        args: spec.args,
    })
}

/// Resolves clipboard mode from `$PURR_CLIPBOARD` / `$COPY_PROGRAM` without shell `eval`.
pub fn resolve_clipboard_mode() -> ClipboardMode {
    if let Ok(val) = std::env::var("PURR_CLIPBOARD") {
        let trimmed = val.trim();
        if trimmed.eq_ignore_ascii_case("osc52") || trimmed.eq_ignore_ascii_case("osc52_copy") {
            return ClipboardMode::Osc52Only;
        }
    }
    if let Ok(val) = std::env::var("COPY_PROGRAM") {
        if let Some(mode) = parse_clipboard_program(&val) {
            return mode;
        }
    }
    ClipboardMode::Auto
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use tempfile::tempdir;

    #[test]
    fn editor_spec_splits_quote_aware_without_shell() {
        let spec = EditorSpec::parse_no_shell("code --wait -n").unwrap();
        assert_eq!(spec.program, "code");
        assert_eq!(spec.args, vec!["--wait", "-n"]);

        let quoted = EditorSpec::parse_no_shell(r#"vim -c "set nowrap" -c 'set nu'"#).unwrap();
        assert_eq!(quoted.program, "vim");
        assert_eq!(quoted.args, vec!["-c", "set nowrap", "-c", "set nu"]);

        let spaced_bin =
            EditorSpec::parse_no_shell(r#""/Applications/My Editor/bin/ed" --wait"#).unwrap();
        assert_eq!(spaced_bin.program, "/Applications/My Editor/bin/ed");
        assert_eq!(spaced_bin.args, vec!["--wait"]);

        assert!(EditorSpec::parse_no_shell("   ").is_none());
    }

    #[test]
    fn clipboard_mode_aliases_osc52_copy_and_parses_quotes() {
        assert_eq!(
            parse_clipboard_program("osc52"),
            Some(ClipboardMode::Osc52Only)
        );
        assert_eq!(
            parse_clipboard_program("osc52_copy"),
            Some(ClipboardMode::Osc52Only)
        );
        assert_eq!(
            parse_clipboard_program(r#"xclip -selection "clipboard""#),
            Some(ClipboardMode::External {
                program: "xclip".to_owned(),
                args: vec!["-selection".to_owned(), "clipboard".to_owned()],
            })
        );
    }

    #[test]
    fn history_path_ends_with_history_txt() {
        let path = resolve_history_path();
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("history.txt")
        );
        assert_ne!(path.parent(), Some(std::env::temp_dir().as_path()));
    }

    #[test]
    fn loads_toml_config_and_merges_presets() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(
            &cfg_path,
            r#"
theme = "solarized"
max_lines = 250000
line_wrap = true
relative_time = true
mouse_enabled = true
export_format = "jsonl"

[[presets]]
name = "crashes"
description = "Custom crash filter"
query = "tag:MyCrash"
stream = "error"

[[presets]]
name = "network"
description = "HTTP calls"
query = "tag:OkHttp"
"#,
        )
        .unwrap();

        let cli = CliArgs::parse_from(["purr"]);
        let cfg = AppConfig::from_config_file_and_cli(&cfg_path, &cli);
        assert!(cfg.config_warning.is_none());
        assert_eq!(cfg.theme, ThemeName::Solarized);
        assert_eq!(cfg.max_lines, 250_000);
        assert!(cfg.line_wrap);
        assert!(cfg.relative_time);
        assert!(cfg.mouse_enabled);
        assert_eq!(cfg.export_format, ExportFormat::Jsonl);
        assert_eq!(cfg.find_preset("crashes").unwrap().query, "tag:MyCrash");
        assert_eq!(cfg.find_preset("network").unwrap().query, "tag:OkHttp");
        assert!(cfg.find_preset("anr").is_some());

        // Explicit --max-lines on CLI must override config.toml even when equal to DEFAULT_MAX_LINES.
        let cli_override = CliArgs::parse_from(["purr", "--max-lines", "500000"]);
        let cfg_override = AppConfig::from_config_file_and_cli(&cfg_path, &cli_override);
        assert_eq!(cfg_override.max_lines, 500_000);
    }

    #[test]
    fn invalid_toml_produces_non_fatal_warning() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "theme = [broken").unwrap();

        let cli = CliArgs::parse_from(["purr"]);
        let cfg = AppConfig::from_config_file_and_cli(&cfg_path, &cli);
        assert!(cfg.config_warning.is_some());
        assert_eq!(cfg.theme, ThemeName::Dark);
        assert!(!cfg.mouse_enabled);
    }

    #[test]
    fn default_presets_parse_without_errors_and_context_radius_is_clamped() {
        for preset in default_presets() {
            let parsed = crate::engine::parse_query(&preset.query);
            assert!(
                parsed.error.is_none(),
                "preset '{}' failed to parse: {:?}",
                preset.name,
                parsed.error
            );
            assert!(
                !parsed.clauses.is_empty(),
                "preset '{}' produced empty clauses",
                preset.name
            );
        }

        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        std::fs::write(&cfg_path, "context_radius = 9000000000000000000\n").unwrap();
        let cli = CliArgs::parse_from(["purr"]);
        let cfg = AppConfig::from_config_file_and_cli(&cfg_path, &cli);
        assert_eq!(cfg.context_radius, 5_000);
    }
}
