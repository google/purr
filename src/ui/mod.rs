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

//! Ratatui TUI application state, renderer, modals (device picker, history, ADB command mode,
//! help overlay), ANSI-aware log rendering, inline toasts, and full purr v2.0.5 hotkey parity.
//!
//! Owned by the `ui` worker.

use std::sync::Arc;

use anyhow::Result;
use ratatui::Frame;

use crate::adb::AdbClient;
use crate::cli::CliArgs;
use crate::config::AppConfig;
use crate::engine::LogStore;
use crate::model::{ConnectionState, PreviewMode, SortMode, StreamMode, Toast};

/// Active modal dialog overlay, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    DevicePicker,
    History,
    AdbCommand,
    Help,
}

/// Top-level TUI state structure, testable directly with `ratatui::backend::TestBackend`.
#[derive(Debug)]
pub struct AppState {
    pub query: String,
    pub stream_mode: StreamMode,
    pub sort_mode: SortMode,
    pub preview_mode: PreviewMode,
    pub unique_mode: bool,
    pub scroll_lock: bool,
    pub active_modal: ActiveModal,
    pub connection: ConnectionState,
    pub toast: Option<Toast>,
    pub store: LogStore,
    pub should_quit: bool,
}

impl AppState {
    pub fn new(cli: &CliArgs, config: &AppConfig) -> Self {
        let preview_mode = if cli.no_instructions {
            PreviewMode::Hidden
        } else {
            PreviewMode::Instructions
        };
        Self {
            query: cli.query.clone(),
            stream_mode: StreamMode::Verbose,
            sort_mode: SortMode::Chronological,
            preview_mode,
            unique_mode: false,
            scroll_lock: false,
            active_modal: ActiveModal::None,
            connection: ConnectionState::Connecting,
            toast: None,
            store: LogStore::new(config.max_lines),
            should_quit: false,
        }
    }
}

/// Renders a single TUI frame from [`AppState`]. Exposed for `ratatui::backend::TestBackend` tests.
#[allow(unused_variables)]
pub fn render_frame(frame: &mut Frame<'_>, state: &AppState) {
    todo!("ui worker: implement render_frame")
}

/// Main TUI entrypoint: sets up terminal raw mode / alternate screen, runs the async event loop,
/// and restores terminal state cleanly on exit.
#[allow(unused_variables)]
pub async fn run_app(cli: CliArgs, config: AppConfig, adb: Arc<dyn AdbClient>) -> Result<()> {
    todo!("ui worker: implement run_app")
}
