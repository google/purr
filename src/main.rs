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

use std::io::{IsTerminal, Write};
use std::sync::Arc;

use anyhow::Result;
use clap::Parser;
use crossterm::cursor::Show;
use crossterm::event::DisableMouseCapture;
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, LeaveAlternateScreen};

use purr::adb::{AdbClient, RealAdbClient};
use purr::cli::{format_version_short, format_version_verbose, CliArgs};
use purr::config::AppConfig;

/// Exit code used when `adb` cannot be executed in live mode (matching purr v2).
const EXIT_ADB_UNAVAILABLE: i32 = 52;

fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let _ = disable_raw_mode();
        let mut stdout = std::io::stdout();
        let _ = execute!(stdout, DisableMouseCapture, LeaveAlternateScreen, Show);
        let _ = stdout.flush();
        default_hook(panic_info);
    }));
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = CliArgs::parse().normalized();
    let adb_path = cli.adb_path_buf();

    if cli.version {
        println!("{}", format_version_short());
        return Ok(());
    }

    if cli.version_verbose {
        let adb = RealAdbClient::new(&adb_path);
        let adb_ver = adb.version().await.ok();
        println!("{}", format_version_verbose(&adb_path, adb_ver.as_deref()));
        return Ok(());
    }

    if cli.is_explicit_stdin_file() && std::io::stdin().is_terminal() {
        anyhow::bail!(
            "cannot read from stdin (`-f -`) when stdin is an interactive terminal; pipe logs into purr instead (e.g. `adb logcat -d | purr -f -`)"
        );
    }

    if let Some(ref path) = cli.file {
        if !cli.is_explicit_stdin_file() {
            match std::fs::metadata(path) {
                Ok(meta) if meta.is_dir() => {
                    anyhow::bail!("cannot open log file {}: Is a directory", path.display());
                }
                Ok(_) => {}
                Err(err) => {
                    if err.kind() == std::io::ErrorKind::NotFound
                        && path.to_str().is_some_and(|s| s.starts_with('-'))
                    {
                        anyhow::bail!(
                            "failed to open log file {}: {err}\nnote: in purr v3, -f/--file opens a log file (.log/.gz/.zip); fzf is no longer used",
                            path.display()
                        );
                    }
                    anyhow::bail!("failed to open log file {}: {err}", path.display());
                }
            }
        }
    }

    let adb_client = RealAdbClient::new(&adb_path);

    // In live ADB mode (not `-f` file and not stdin), fail fast if `adb` cannot be executed.
    if cli.file.is_none() && !cli.is_stdin_mode() {
        if let Err(err) = adb_client.version().await {
            eprintln!(
                "Error: failed to execute adb at '{}': {err:#}\nInstall Android Platform Tools or pass -A/--adb-path <path>.",
                adb_path.display()
            );
            std::process::exit(EXIT_ADB_UNAVAILABLE);
        }
    }

    install_panic_hook();

    let config = AppConfig::from_env_and_cli(&cli);
    let adb: Arc<dyn AdbClient> = Arc::new(adb_client);

    purr::ui::run_app(cli, config, adb).await
}
