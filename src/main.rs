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

use std::io::Write;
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
    let cli = CliArgs::parse();

    if cli.version {
        println!("{}", format_version_short());
        return Ok(());
    }

    if cli.version_verbose {
        let adb = RealAdbClient::new(&cli.adb_path);
        let adb_ver = adb.version().await.ok();
        println!(
            "{}",
            format_version_verbose(&cli.adb_path, adb_ver.as_deref())
        );
        return Ok(());
    }

    if let Some(ref path) = cli.file {
        if !path.exists() && path.to_str().is_some_and(|s| s.starts_with('-')) {
            anyhow::bail!(
                "failed to open log file {}: No such file or directory\nnote: in purr v3, -f/--file opens a log file (.log/.gz/.zip); fzf is no longer used",
                path.display()
            );
        }
    }

    install_panic_hook();

    let config = AppConfig::from_env_and_cli(&cli);
    let adb: Arc<dyn AdbClient> = Arc::new(RealAdbClient::new(&cli.adb_path));

    purr::ui::run_app(cli, config, adb).await
}
