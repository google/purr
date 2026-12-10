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

use std::io::IsTerminal;
use std::path::PathBuf;

use clap::Parser;

use crate::model::{ExportFormat, ThemeName};

pub const DEFAULT_MAX_LINES: usize = 500_000;

/// Fast, single-binary terminal UI for viewing and searching Android logcat.
#[derive(Parser, Debug, Clone)]
#[command(
    name = "purr",
    about = "Fast, single-binary terminal UI for viewing and searching Android logcat",
    disable_version_flag = true
)]
pub struct CliArgs {
    /// Initial search query string upon launch.
    #[arg(
        short = 'q',
        long = "query",
        default_value = "",
        allow_hyphen_values = true
    )]
    pub query: String,

    /// Disable the instruction preview panel on launch.
    #[arg(short = 'i', long = "no-instructions", default_value_t = false)]
    pub no_instructions: bool,

    /// Extra arguments passed to `adb logcat` (space-delimited or repeatable).
    #[arg(short = 'a', long = "adb-args", allow_hyphen_values = true)]
    pub adb_args: Vec<String>,

    /// Path to the `adb` binary (useful for custom SDKs or mock adb in tests).
    #[arg(
        short = 'A',
        long = "adb-path",
        env = "PURR_ADB_PATH",
        default_value = "adb"
    )]
    pub adb_path: PathBuf,

    /// Target Android device serial.
    #[arg(short = 's', long = "serial", env = "ANDROID_SERIAL")]
    pub serial: Option<String>,

    /// Read logs from an offline logcat file (`.log`, `.txt`, `.gz`, or Android `bugreport-*.zip`).
    #[arg(short = 'f', long = "file", allow_hyphen_values = true)]
    pub file: Option<PathBuf>,

    /// Filter logs to a specific Android package name (resolves PIDs via `pidof`).
    #[arg(long = "package")]
    pub package: Option<String>,

    /// Maximum number of log lines retained in the in-memory ring buffer.
    #[arg(long = "max-lines", default_value_t = DEFAULT_MAX_LINES)]
    pub max_lines: usize,

    /// Color theme override (`dark`, `light`, `high-contrast`, `solarized`).
    #[arg(long = "theme", value_enum)]
    pub theme: Option<ThemeName>,

    /// Apply a named filter preset on startup (built-in or from `config.toml`).
    #[arg(long = "preset")]
    pub preset: Option<String>,

    /// Default export format for `Ctrl-E` (`plain` or `jsonl`).
    #[arg(long = "export-format", value_enum)]
    pub export_format: Option<ExportFormat>,

    /// Print purr version and exit.
    #[arg(short = 'v', long = "version", default_value_t = false)]
    pub version: bool,

    /// Print verbose version info (purr, platform, adb) and exit.
    #[arg(short = 'V', long = "version-verbose", default_value_t = false)]
    pub version_verbose: bool,
}

impl CliArgs {
    /// Expands `-a/--adb-args` values by splitting whitespace-separated tokens cleanly
    /// without invoking any shell.
    pub fn parsed_adb_args(&self) -> Vec<String> {
        self.adb_args
            .iter()
            .flat_map(|arg| arg.split_whitespace().map(str::to_owned))
            .collect()
    }
}

/// Returns `true` when stdin is piped/redirected rather than an interactive TTY.
pub fn is_stdin_piped() -> bool {
    !std::io::stdin().is_terminal()
}

/// Formats the short version string (`purr <version>`).
pub fn format_version_short() -> String {
    format!("purr {}", env!("CARGO_PKG_VERSION"))
}

/// Formats verbose version output including platform and `adb` details.
pub fn format_version_verbose(adb_path: &std::path::Path, adb_version: Option<&str>) -> String {
    let adb_line = match adb_version {
        Some(v) => v.lines().next().unwrap_or(v).trim().to_owned(),
        None => format!("not found at {}", adb_path.display()),
    };
    format!(
        "purr {}\nos/arch: {}/{}\nadb ({}): {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        adb_path.display(),
        adb_line,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_default_cli_args() {
        let args = CliArgs::parse_from(["purr"]);
        assert_eq!(args.query, "");
        assert!(!args.no_instructions);
        assert_eq!(args.adb_path, PathBuf::from("adb"));
        assert_eq!(args.max_lines, DEFAULT_MAX_LINES);
        assert!(args.file.is_none());
        assert!(args.package.is_none());
    }

    #[test]
    fn parses_all_flags() {
        let args = CliArgs::parse_from([
            "purr",
            "-q",
            "tag:ActivityManager !noisy",
            "-i",
            "-a",
            "-b main -b crash",
            "-A",
            "/custom/adb",
            "-s",
            "emulator-5554",
            "-f",
            "/tmp/log.txt",
            "--package",
            "com.example.app",
            "--max-lines",
            "100000",
        ]);
        assert_eq!(args.query, "tag:ActivityManager !noisy");
        assert!(args.no_instructions);
        assert_eq!(args.parsed_adb_args(), vec!["-b", "main", "-b", "crash"]);
        assert_eq!(args.adb_path, PathBuf::from("/custom/adb"));
        assert_eq!(args.serial.as_deref(), Some("emulator-5554"));
        assert_eq!(args.file, Some(PathBuf::from("/tmp/log.txt")));
        assert_eq!(args.package.as_deref(), Some("com.example.app"));
        assert_eq!(args.max_lines, 100_000);
    }

    #[test]
    fn allows_hyphen_value_for_legacy_fzf_file_hint() {
        let args = CliArgs::parse_from(["purr", "-f", "--reverse"]);
        assert_eq!(args.file, Some(PathBuf::from("--reverse")));
    }
}
