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

pub mod ansi;
pub mod input;
pub mod render;
pub mod state;

use std::io::{self, Stdout, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::adb::{AdbClient, LogcatStreamConfig, LogcatStreamEvent, LogcatStreamHandle};
use crate::cli::{is_stdin_piped, CliArgs};
use crate::config::AppConfig;
use crate::model::{
    AdbCommandResult, AppEvent, ConnectionState, DeviceInfo, DeviceState, LogEntry, Toast,
};
use crate::sysio::{
    copy_to_clipboard, export_logs, open_in_editor, read_logs_from_file, read_logs_from_reader,
    QueryHistory,
};
use crate::ui::input::{handle_key_event, handle_mouse_event, UiAction};
use crate::ui::state::DEFAULT_TOAST_DURATION;

pub use crate::ui::render::render_frame;
pub use crate::ui::state::{ActiveModal, AppState};

const CAT_FACTS: &[&str] = &[
    "Cat Fact #1: Cats spend roughly 70% of their lives sleeping.",
    "Cat Fact #2: A group of cats is called a clowder.",
    "Cat Fact #3: Cats have over 20 muscles that control their ears.",
    "Cat Fact #4: A cat's purr vibrates at 25-150 Hz, a frequency that can promote tissue healing.",
    "Cat Fact #5: Cats cannot taste sweetness due to a mutation in their sweet taste receptor.",
    "Cat Fact #6: Each cat's nose print is as unique as a human fingerprint.",
    "Cat Fact #7: purr v3.0 is written in Rust — zero subshells, zero flicker, pure purrformance!",
];

/// RAII guard that ensures raw mode and alternate screen are always restored on drop.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        Ok(Self {
            terminal,
            active: true,
        })
    }

    fn suspend(&mut self) -> Result<()> {
        if self.active {
            disable_raw_mode()?;
            execute!(
                self.terminal.backend_mut(),
                LeaveAlternateScreen,
                DisableMouseCapture
            )?;
            self.terminal.show_cursor()?;
            self.terminal.backend_mut().flush()?;
            self.active = false;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if !self.active {
            enable_raw_mode()?;
            execute!(
                self.terminal.backend_mut(),
                EnterAlternateScreen,
                EnableMouseCapture
            )?;
            self.terminal.clear()?;
            self.active = true;
        }
        Ok(())
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            let _ = execute!(
                self.terminal.backend_mut(),
                LeaveAlternateScreen,
                DisableMouseCapture
            );
            let _ = self.terminal.show_cursor();
            let _ = self.terminal.backend_mut().flush();
            self.active = false;
        }
    }
}

/// Manages the active logcat stream handle and its forwarding task.
struct ActiveStream {
    handle: LogcatStreamHandle,
    forwarder: JoinHandle<()>,
}

impl ActiveStream {
    fn stop(self) {
        self.handle.abort();
        self.forwarder.abort();
    }
}

fn start_device_stream(
    adb: &Arc<dyn AdbClient>,
    serial: String,
    extra_args: Vec<String>,
    package: Option<String>,
    tx: mpsc::UnboundedSender<AppEvent>,
) -> Option<ActiveStream> {
    let config = LogcatStreamConfig {
        serial: serial.clone(),
        extra_args,
        since_timestamp: None,
    };

    // Fetch device metadata asynchronously
    {
        let adb_clone = Arc::clone(adb);
        let serial_clone = serial.clone();
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            let res = adb_clone
                .get_device_info(&serial_clone)
                .await
                .map_err(|e| e.to_string());
            let _ = tx_clone.send(AppEvent::DeviceInfoLoaded(res));
        });
    }

    // Resolve --package PIDs asynchronously if configured
    if let Some(pkg) = package {
        let adb_clone = Arc::clone(adb);
        let serial_clone = serial.clone();
        let tx_clone = tx.clone();
        tokio::spawn(async move {
            if let Ok(pids) = adb_clone.resolve_package_pids(&serial_clone, &pkg).await {
                let _ = tx_clone.send(AppEvent::PackagePidsResolved { package: pkg, pids });
            }
        });
    }

    match adb.spawn_logcat_stream(config) {
        Ok(mut handle) => {
            let (dummy_tx, dummy_rx) = mpsc::channel(1);
            let mut rx = std::mem::replace(&mut handle.rx, dummy_rx);
            drop(dummy_tx);

            let forwarder = tokio::spawn(async move {
                while let Some(ev) = rx.recv().await {
                    let app_ev = match ev {
                        LogcatStreamEvent::Batch(entries) => AppEvent::LogBatch(entries),
                        LogcatStreamEvent::State(conn) => AppEvent::ConnectionChanged(conn),
                        LogcatStreamEvent::Error(err) => AppEvent::Toast(Toast::error(err)),
                    };
                    if tx.send(app_ev).is_err() {
                        break;
                    }
                }
            });

            Some(ActiveStream { handle, forwarder })
        }
        Err(err) => {
            let _ = tx.send(AppEvent::ConnectionChanged(ConnectionState::Disconnected(
                err.to_string(),
            )));
            let _ = tx.send(AppEvent::Toast(Toast::error(format!(
                "Failed to start logcat: {err}"
            ))));
            None
        }
    }
}

/// Main TUI entrypoint: sets up terminal raw mode / alternate screen, runs the async event loop,
/// and restores terminal state cleanly on exit.
pub async fn run_app(cli: CliArgs, config: AppConfig, adb: Arc<dyn AdbClient>) -> Result<()> {
    let mut state = AppState::new(&cli, &config);

    // Load persistent query history (0600 XDG path)
    let mut query_history = match QueryHistory::load(&config.history_path, config.max_history_entries)
    {
        Ok(h) => {
            state.history_entries = h.entries().to_vec();
            Some(h)
        }
        Err(_) => None,
    };

    // Offline file or piped stdin mode
    let piped_stdin = cli.file.is_none() && is_stdin_piped();
    if let Some(ref path) = cli.file {
        state.is_offline = true;
        let label = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
            .to_owned();
        state.connection = ConnectionState::OfflineFile(label);
        match read_logs_from_file(path) {
            Ok(entries) => {
                let count = entries.len();
                state.store.push_batch(entries);
                state.recompute_filter();
                state.set_toast(
                    Toast::success(format!("Loaded {count} lines from {}", path.display())),
                    DEFAULT_TOAST_DURATION,
                );
            }
            Err(err) => {
                state.set_toast(
                    Toast::error(format!("Failed to read {}: {err}", path.display())),
                    Duration::from_secs(8),
                );
            }
        }
    } else if piped_stdin {
        state.is_offline = true;
        state.connection = ConnectionState::OfflineFile("stdin".to_owned());
        let stdin = io::stdin();
        match read_logs_from_reader(stdin.lock()) {
            Ok(entries) => {
                let count = entries.len();
                state.store.push_batch(entries);
                state.recompute_filter();
                state.set_toast(
                    Toast::success(format!("Loaded {count} lines from stdin")),
                    DEFAULT_TOAST_DURATION,
                );
            }
            Err(err) => {
                state.set_toast(
                    Toast::error(format!("Failed to read stdin: {err}")),
                    Duration::from_secs(8),
                );
            }
        }
    }

    let mut term = TerminalGuard::enter()?;
    let size = term.terminal.size()?;
    state.viewport_height = size.height.saturating_sub(5).max(1) as usize;

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();

    // Spawn dedicated crossterm event reader thread so terminal input is never starved.
    let input_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let input_paused = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let tx_in = tx.clone();
        let stop_flag = Arc::clone(&input_stop);
        let pause_flag = Arc::clone(&input_paused);
        std::thread::spawn(move || {
            while !stop_flag.load(std::sync::atomic::Ordering::Relaxed) {
                if pause_flag.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(25));
                    continue;
                }
                match event::poll(Duration::from_millis(25)) {
                    Ok(true) => match event::read() {
                        Ok(Event::Key(k)) => {
                            if tx_in.send(AppEvent::Key(k)).is_err() {
                                break;
                            }
                        }
                        Ok(Event::Mouse(m)) => {
                            if tx_in.send(AppEvent::Mouse(m)).is_err() {
                                break;
                            }
                        }
                        Ok(Event::Resize(w, h)) => {
                            if tx_in.send(AppEvent::Resize(w, h)).is_err() {
                                break;
                            }
                        }
                        Ok(_) => {}
                        Err(_) => break,
                    },
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
    }

    let mut active_stream: Option<ActiveStream> = None;
    let extra_adb_args = cli.parsed_adb_args();

    // Live ADB initialization
    if !state.is_offline {
        if let Some(serial) = cli.serial.clone() {
            state.connection = ConnectionState::Connected(serial.clone());
            active_stream = start_device_stream(
                &adb,
                serial,
                extra_adb_args.clone(),
                cli.package.clone(),
                tx.clone(),
            );
        } else {
            let adb_clone = Arc::clone(&adb);
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let res = adb_clone.list_devices().await.map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::DevicesLoaded(res));
            });
        }
    }

    let mut pending_batches: Vec<LogEntry> = Vec::new();
    let mut needs_redraw = true;
    let mut frame_tick = tokio::time::interval(Duration::from_millis(33));
    frame_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let history_delay = Duration::from_millis(config.history_save_delay_ms);
    let mut last_pid_poll = Instant::now();

    loop {
        if needs_redraw {
            if state.filter_dirty {
                state.recompute_filter();
            }
            term.terminal.draw(|f| render_frame(f, &state))?;
            needs_redraw = false;
        }

        if state.should_quit {
            break;
        }

        tokio::select! {
            biased;

            maybe_ev = rx.recv() => {
                let Some(ev) = maybe_ev else {
                    break;
                };
                match ev {
                    AppEvent::Key(key) => {
                        let actions = handle_key_event(&mut state, key);
                        for action in actions {
                            execute_ui_action(
                                action,
                                &mut state,
                                &config,
                                &adb,
                                &extra_adb_args,
                                &cli.package,
                                &mut active_stream,
                                &mut query_history,
                                &mut term,
                                &input_paused,
                                &tx,
                            );
                        }
                        needs_redraw = true;
                    }
                    AppEvent::Mouse(mouse) => {
                        handle_mouse_event(&mut state, mouse);
                        needs_redraw = true;
                    }
                    AppEvent::Resize(_w, h) => {
                        state.viewport_height = h.saturating_sub(5).max(1) as usize;
                        state.adjust_scroll();
                        needs_redraw = true;
                    }
                    AppEvent::LogBatch(entries) => {
                        pending_batches.extend(entries);
                    }
                    AppEvent::ConnectionChanged(conn) => {
                        state.connection = conn;
                        needs_redraw = true;
                    }
                    AppEvent::DevicesLoaded(res) => {
                        match res {
                            Ok(devices) => {
                                state.devices = devices;
                                if state.current_serial.is_none() {
                                    let ready: Vec<&DeviceInfo> = state
                                        .devices
                                        .iter()
                                        .filter(|d| d.state == DeviceState::Device)
                                        .collect();
                                    if ready.len() == 1 && state.devices.len() == 1 {
                                        let serial = ready[0].serial.clone();
                                        state.current_serial = Some(serial.clone());
                                        state.current_device = Some(ready[0].clone());
                                        state.connection = ConnectionState::Connected(serial.clone());
                                        active_stream = start_device_stream(
                                            &adb,
                                            serial,
                                            extra_adb_args.clone(),
                                            cli.package.clone(),
                                            tx.clone(),
                                        );
                                    } else if state.devices.is_empty() {
                                        state.connection = ConnectionState::Disconnected(
                                            "No devices found".to_owned(),
                                        );
                                        state.active_modal = ActiveModal::DevicePicker;
                                        state.set_toast(
                                            Toast::warning("No ADB devices connected (press r to refresh)"),
                                            DEFAULT_TOAST_DURATION,
                                        );
                                    } else {
                                        state.active_modal = ActiveModal::DevicePicker;
                                        state.device_picker_index = 0;
                                    }
                                }
                            }
                            Err(err) => {
                                state.connection = ConnectionState::Disconnected(err.clone());
                                state.set_toast(
                                    Toast::error(format!("adb devices failed: {err}")),
                                    DEFAULT_TOAST_DURATION,
                                );
                            }
                        }
                        needs_redraw = true;
                    }
                    AppEvent::DeviceInfoLoaded(res) => {
                        if let Ok(info) = res {
                            state.current_device = Some(info);
                            needs_redraw = true;
                        }
                    }
                    AppEvent::AdbCommandFinished(res) => {
                        state.adb_cmd_running = false;
                        state.adb_cmd_store.clear();
                        match res {
                            Ok(output) => {
                                let mut entries = Vec::new();
                                let mut id = 1u64;
                                for line in output.stdout_lines {
                                    entries.push(LogEntry::raw_line(id, line));
                                    id += 1;
                                }
                                for line in output.stderr_lines {
                                    entries.push(LogEntry::raw_line(id, format!("[stderr] {line}")));
                                    id += 1;
                                }
                                let count = entries.len();
                                state.adb_cmd_store.push_batch(entries);
                                state.filter_dirty = true;
                                state.set_toast(
                                    Toast::success(format!(
                                        "Command exited {} ({count} lines)",
                                        output.exit_code
                                    )),
                                    DEFAULT_TOAST_DURATION,
                                );
                            }
                            Err(err) => {
                                state.adb_cmd_store.push(LogEntry::raw_line(1, format!("Error: {err}")));
                                state.filter_dirty = true;
                                state.set_toast(
                                    Toast::error(format!("ADB command failed: {err}")),
                                    DEFAULT_TOAST_DURATION,
                                );
                            }
                        }
                        needs_redraw = true;
                    }
                    AppEvent::BugreportFinished(res) => {
                        match res {
                            Ok(path) => state.set_toast(
                                Toast::success(format!("Bugreport saved: {}", path.display())),
                                Duration::from_secs(6),
                            ),
                            Err(err) => state.set_toast(
                                Toast::error(format!("Bugreport failed: {err}")),
                                Duration::from_secs(6),
                            ),
                        }
                        needs_redraw = true;
                    }
                    AppEvent::LogcatCleared(res) => {
                        match res {
                            Ok(()) => state.set_toast(
                                Toast::success("Device logcat cleared"),
                                DEFAULT_TOAST_DURATION,
                            ),
                            Err(err) => state.set_toast(
                                Toast::error(format!("Failed to clear logcat: {err}")),
                                DEFAULT_TOAST_DURATION,
                            ),
                        }
                        needs_redraw = true;
                    }
                    AppEvent::PackagePidsResolved { package, pids } => {
                        if state.package_name.as_deref() == Some(package.as_str()) {
                            let changed = state.package_pids.as_ref() != Some(&pids);
                            if changed {
                                state.package_pids = if pids.is_empty() { None } else { Some(pids) };
                                state.filter_dirty = true;
                                needs_redraw = true;
                            }
                        }
                    }
                    AppEvent::Toast(toast) => {
                        state.set_toast(toast, DEFAULT_TOAST_DURATION);
                        needs_redraw = true;
                    }
                    AppEvent::Tick => {}
                }
            }

            _ = frame_tick.tick() => {
                let now = Instant::now();

                // Flush batched logcat lines (smooth 30-60fps rendering without starving input)
                if !pending_batches.is_empty() {
                    let batch = std::mem::take(&mut pending_batches);
                    state.store.push_batch(batch);
                    state.filter_dirty = true;
                    needs_redraw = true;
                }

                // In-process 3.5s query history debounce (zero subshells)
                if let Some(dirty_since) = state.query_dirty_since {
                    if now.duration_since(dirty_since) >= history_delay {
                        state.query_dirty_since = None;
                        let q = state.query.trim().to_owned();
                        if !q.is_empty() && q != state.last_saved_query {
                            save_query_to_history(&mut query_history, &mut state, q);
                        }
                    }
                }

                // Expire transient toasts
                if state.expire_toast_if_needed(now) {
                    needs_redraw = true;
                }

                // Periodically refresh --package PIDs if running in live mode
                if !state.is_offline && now.duration_since(last_pid_poll) >= Duration::from_secs(5) {
                    last_pid_poll = now;
                    if let (Some(serial), Some(pkg)) =
                        (state.current_serial.clone(), state.package_name.clone())
                    {
                        let adb_clone = Arc::clone(&adb);
                        let tx_clone = tx.clone();
                        tokio::spawn(async move {
                            if let Ok(pids) = adb_clone.resolve_package_pids(&serial, &pkg).await {
                                let _ = tx_clone
                                    .send(AppEvent::PackagePidsResolved { package: pkg, pids });
                            }
                        });
                    }
                }
            }
        }
    }

    input_stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(stream) = active_stream {
        stream.stop();
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute_ui_action(
    action: UiAction,
    state: &mut AppState,
    config: &AppConfig,
    adb: &Arc<dyn AdbClient>,
    extra_adb_args: &[String],
    package: &Option<String>,
    active_stream: &mut Option<ActiveStream>,
    query_history: &mut Option<QueryHistory>,
    term: &mut TerminalGuard,
    input_paused: &Arc<std::sync::atomic::AtomicBool>,
    tx: &mpsc::UnboundedSender<AppEvent>,
) {
    match action {
        UiAction::RefreshDevices => {
            let adb_clone = Arc::clone(adb);
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let res = adb_clone.list_devices().await.map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::DevicesLoaded(res));
            });
        }
        UiAction::SelectDevice(serial) => {
            if let Some(old) = active_stream.take() {
                old.stop();
            }
            state.store.clear();
            state.filtered.clear();
            state.selected_ids.clear();
            state.trim_after_id = None;
            state.trim_timestamp = None;
            state.connection = ConnectionState::Connected(serial.clone());
            *active_stream = start_device_stream(
                adb,
                serial.clone(),
                extra_adb_args.to_vec(),
                package.clone(),
                tx.clone(),
            );
            state.set_toast(
                Toast::success(format!("Switched to device {serial}")),
                DEFAULT_TOAST_DURATION,
            );
        }
        UiAction::RunAdbCommand { command } => {
            if command.eq_ignore_ascii_case("give me cat facts!") {
                let result = AdbCommandResult {
                    command,
                    stdout_lines: CAT_FACTS.iter().map(|s| (*s).to_owned()).collect(),
                    stderr_lines: Vec::new(),
                    exit_code: 0,
                };
                let _ = tx.send(AppEvent::AdbCommandFinished(Ok(result)));
                return;
            }
            let Some(serial) = state.current_serial.clone() else {
                let _ = tx.send(AppEvent::AdbCommandFinished(Err(
                    "No device connected (press F5 to pick a device)".to_owned(),
                )));
                return;
            };
            let adb_clone = Arc::clone(adb);
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let res = adb_clone
                    .run_shell_command(&serial, &command)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::AdbCommandFinished(res));
            });
        }
        UiAction::FetchAdbCommandHelp { command } => {
            let Some(serial) = state.current_serial.clone() else {
                let _ = tx.send(AppEvent::AdbCommandFinished(Err(
                    "No device connected (press F5 to pick a device)".to_owned(),
                )));
                return;
            };
            let base_cmd = command.split_whitespace().next().unwrap_or(&command).to_owned();
            let help_cmd = format!("{base_cmd} --help");
            let adb_clone = Arc::clone(adb);
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let res = adb_clone
                    .run_shell_command(&serial, &help_cmd)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::AdbCommandFinished(res));
            });
        }
        UiAction::ClearLogcat => {
            if let Some(serial) = state.current_serial.clone() {
                let adb_clone = Arc::clone(adb);
                let tx_clone = tx.clone();
                tokio::spawn(async move {
                    let res = adb_clone
                        .clear_logcat(&serial)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx_clone.send(AppEvent::LogcatCleared(res));
                });
            }
        }
        UiAction::CopyLines(lines) => {
            let count = lines.len();
            let joined = lines.join("\n");
            match copy_to_clipboard(&joined, &config.clipboard_mode) {
                Ok(backend) => state.set_toast(
                    Toast::success(format!("Copied {count} line(s) via {backend}")),
                    DEFAULT_TOAST_DURATION,
                ),
                Err(err) => state.set_toast(
                    Toast::error(format!("Clipboard copy failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                ),
            }
        }
        UiAction::OpenInEditor(lines) => {
            input_paused.store(true, std::sync::atomic::Ordering::SeqCst);
            let suspend_res = term.suspend();
            let editor_res = suspend_res.and_then(|()| open_in_editor(&lines, &config.editor));
            let resume_res = term.resume();
            input_paused.store(false, std::sync::atomic::Ordering::SeqCst);

            match (editor_res, resume_res) {
                (Ok(()), Ok(())) => state.set_toast(
                    Toast::info(format!("Returned from {}", config.editor.program)),
                    DEFAULT_TOAST_DURATION,
                ),
                (Err(err), _) => state.set_toast(
                    Toast::error(format!("Editor failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                ),
                (_, Err(err)) => state.set_toast(
                    Toast::error(format!("Terminal resume failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                ),
            }
        }
        UiAction::CopyDeviceInfoAndBugreport => {
            let Some(serial) = state.current_serial.clone() else {
                state.set_toast(
                    Toast::warning("No connected device for bugreport"),
                    DEFAULT_TOAST_DURATION,
                );
                return;
            };
            let info = state
                .current_device
                .clone()
                .unwrap_or_else(|| DeviceInfo::new(serial.clone(), DeviceState::Device));
            let summary = info.format_clipboard_summary();
            let copy_msg = match copy_to_clipboard(&summary, &config.clipboard_mode) {
                Ok(backend) => format!("Copied device info ({backend}); capturing bugreport..."),
                Err(err) => format!("Copy failed ({err}); capturing bugreport..."),
            };
            state.set_toast(Toast::info(copy_msg), Duration::from_secs(6));

            let adb_clone = Arc::clone(adb);
            let out_dir = config.export_dir.clone();
            let tx_clone = tx.clone();
            tokio::spawn(async move {
                let res = adb_clone
                    .capture_bugreport(&serial, &out_dir)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::BugreportFinished(res));
            });
        }
        UiAction::ExportLogs(lines) => {
            let count = lines.len();
            match export_logs(&lines, &config.export_dir, "purr_logs") {
                Ok(path) => state.set_toast(
                    Toast::success(format!("Exported {count} lines to {}", path.display())),
                    Duration::from_secs(6),
                ),
                Err(err) => state.set_toast(
                    Toast::error(format!("Export failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                ),
            }
        }
        UiAction::SaveHistoryNow(query) => {
            save_query_to_history(query_history, state, query);
        }
    }
}

fn save_query_to_history(
    query_history: &mut Option<QueryHistory>,
    state: &mut AppState,
    query: String,
) {
    state.last_saved_query = query.clone();
    if let Some(hist) = query_history.as_mut() {
        hist.push(query);
        let _ = hist.save();
        state.history_entries = hist.entries().to_vec();
    } else {
        state.history_entries.retain(|q| q != &query);
        state.history_entries.insert(0, query);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    use crate::model::{LogLevel, PreviewMode, StreamMode};

    fn make_state_with_sample_logs() -> AppState {
        let cli = CliArgs::parse_from(["purr"]);
        let config = AppConfig::from_env_and_cli(&cli);
        let mut state = AppState::new(&cli, &config);
        state.connection = ConnectionState::Connected("emulator-5554".into());
        state.current_serial = Some("emulator-5554".into());
        let mut dev = DeviceInfo::new("emulator-5554", DeviceState::Device);
        dev.model = Some("Pixel_9".into());
        dev.sdk = Some("35".into());
        state.current_device = Some(dev.clone());
        state.devices = vec![dev];

        state.store.push(LogEntry::new(
            1,
            Some("04-19 10:00:00.100".into()),
            Some(1000),
            Some(1001),
            LogLevel::Verbose,
            "VerboseTag".into(),
            "verbose startup message".into(),
            "04-19 10:00:00.100  1000  1001 V VerboseTag: verbose startup message".into(),
        ));
        state.store.push(LogEntry::new(
            2,
            Some("04-19 10:00:01.200".into()),
            Some(1000),
            Some(1002),
            LogLevel::Info,
            "ActivityManager".into(),
            "Displayed com.example.app/.MainActivity".into(),
            "04-19 10:00:01.200  1000  1002 I ActivityManager: Displayed com.example.app/.MainActivity"
                .into(),
        ));
        state.store.push(LogEntry::new(
            3,
            Some("04-19 10:00:02.300".into()),
            Some(2000),
            Some(2001),
            LogLevel::Warning,
            "NetworkMonitor".into(),
            "Slow response detected".into(),
            "04-19 10:00:02.300  2000  2001 W NetworkMonitor: Slow response detected".into(),
        ));
        state.store.push(LogEntry::new(
            4,
            Some("04-19 10:00:03.400".into()),
            Some(2000),
            Some(2002),
            LogLevel::Error,
            "CrashHandler".into(),
            "NullPointerException in worker".into(),
            "04-19 10:00:03.400  2000  2002 E CrashHandler: NullPointerException in worker".into(),
        ));
        state.store.push(LogEntry::new(
            5,
            Some("04-19 10:00:04.500".into()),
            Some(2000),
            Some(2002),
            LogLevel::Error,
            "CrashHandler".into(),
            "NullPointerException in worker".into(),
            "04-19 10:00:04.500  2000  2002 E CrashHandler: NullPointerException in worker".into(),
        ));
        state.recompute_filter();
        state
    }

    fn render_to_string(state: &AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render_frame(f, state)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    fn key(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn renders_default_view_and_header_badges() {
        let state = make_state_with_sample_logs();
        let screen = render_to_string(&state, 120, 30);
        assert!(screen.contains("=>"));
        assert!(screen.contains("emulator-5554"));
        assert!(screen.contains("STREAM:VERBOSE"));
        assert!(screen.contains("SORT:CHRONO"));
        assert!(screen.contains("LOCK:OFF"));
        assert!(screen.contains("UNIQ:OFF"));
        assert!(screen.contains("ActivityManager"));
        assert!(screen.contains("CrashHandler"));
        assert!(screen.contains("Help & Query Syntax"));
    }

    #[test]
    fn renders_all_modals_and_preview_modes() {
        let mut state = make_state_with_sample_logs();
        state.history_entries = vec!["tag:CrashHandler".into(), "level:E".into()];

        state.active_modal = ActiveModal::DevicePicker;
        let dp = render_to_string(&state, 100, 28);
        assert!(dp.contains("Select ADB Device"));
        assert!(dp.contains("emulator-5554"));
        assert!(dp.contains("Pixel_9"));

        state.active_modal = ActiveModal::History;
        let hist = render_to_string(&state, 100, 28);
        assert!(hist.contains("Query History"));
        assert!(hist.contains("tag:CrashHandler"));

        state.active_modal = ActiveModal::AdbCommand;
        state.adb_cmd_input = "dumpsys battery".into();
        let adb = render_to_string(&state, 100, 28);
        assert!(adb.contains("ADB Shell Command"));
        assert!(adb.contains("dumpsys battery"));

        state.active_modal = ActiveModal::Help;
        let help = render_to_string(&state, 100, 28);
        assert!(help.contains("Query Syntax"));
        assert!(help.contains("tag:Name"));

        // Preview modes F9 & F10
        state.active_modal = ActiveModal::None;
        state.preview_mode = PreviewMode::CurrentStreamContext;
        let f9 = render_to_string(&state, 120, 30);
        assert!(f9.contains("Stream Context"));

        state.preview_mode = PreviewMode::VerboseContext;
        let f10 = render_to_string(&state, 120, 30);
        assert!(f10.contains("Verbose Context"));
    }

    #[test]
    fn renders_multi_select_and_unique_mode_badge() {
        let mut state = make_state_with_sample_logs();
        state.unique_mode = true;
        state.recompute_filter();
        if let Some(id) = state.selected_entry_id() {
            state.selected_ids.insert(id);
        }
        let screen = render_to_string(&state, 120, 30);
        assert!(screen.contains("UNIQ:ON"));
        assert!(screen.contains("SEL:1"));
        assert!(screen.contains("[×2]"));
        assert!(screen.contains('*'));
    }

    #[test]
    fn renders_narrow_and_tiny_terminals_without_panicking() {
        let state = make_state_with_sample_logs();
        let _ = render_to_string(&state, 20, 6);
        let _ = render_to_string(&state, 10, 3);
        let _ = render_to_string(&state, 1, 1);
    }

    #[test]
    fn keybindings_stream_sort_unique_scroll_lock_and_esc() {
        let mut state = make_state_with_sample_logs();

        handle_key_event(&mut state, key(KeyCode::F(1), KeyModifiers::NONE));
        assert_eq!(state.stream_mode, StreamMode::Error);
        handle_key_event(&mut state, key(KeyCode::F(2), KeyModifiers::NONE));
        assert_eq!(state.stream_mode, StreamMode::Warning);
        handle_key_event(&mut state, key(KeyCode::F(3), KeyModifiers::NONE));
        assert_eq!(state.stream_mode, StreamMode::Info);
        handle_key_event(&mut state, key(KeyCode::F(4), KeyModifiers::NONE));
        assert_eq!(state.stream_mode, StreamMode::Verbose);

        handle_key_event(&mut state, key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(state.unique_mode);

        handle_key_event(&mut state, key(KeyCode::Char('j'), KeyModifiers::CONTROL));
        assert_eq!(state.sort_mode, crate::model::SortMode::Relevance);

        handle_key_event(&mut state, key(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(state.scroll_lock);

        // Esc closes modal first, then quits when no modal is open
        state.active_modal = ActiveModal::Help;
        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::None);
        assert!(!state.should_quit);

        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        assert!(state.should_quit);
    }

    #[test]
    fn keybindings_jump_trim_tags_and_tab_multiselect() {
        let mut state = make_state_with_sample_logs();
        state.set_query("NetworkMonitor".into(), false);
        state.recompute_filter();
        let target_id = state.selected_entry_id().expect("should match NetworkMonitor");

        // Ctrl-Alt-S adds tag:NetworkMonitor
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(state.query.contains("tag:NetworkMonitor"));

        // Ctrl-Alt-D toggles !tag:NetworkMonitor
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('d'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(state.query.contains("!tag:NetworkMonitor"));

        // Re-select target line and test Ctrl-F (Jump)
        state.set_query("NetworkMonitor".into(), false);
        state.recompute_filter();
        handle_key_event(&mut state, key(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(state.scroll_lock);
        assert!(state.query.is_empty());
        assert_eq!(state.selected_entry_id(), Some(target_id));

        // Ctrl-T trims to selected entry, Ctrl-Alt-T untrims
        handle_key_event(&mut state, key(KeyCode::Char('t'), KeyModifiers::CONTROL));
        assert_eq!(state.trim_after_id, Some(target_id));
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('t'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert_eq!(state.trim_after_id, None);

        // Tab toggles multi-select
        let before_id = state.selected_entry_id().unwrap();
        handle_key_event(&mut state, key(KeyCode::Tab, KeyModifiers::NONE));
        assert!(state.selected_ids.contains(&before_id));
    }

    #[test]
    fn keybindings_actions_and_adb_command_modal() {
        let mut state = make_state_with_sample_logs();

        let actions = handle_key_event(&mut state, key(KeyCode::F(5), KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::DevicePicker);
        assert_eq!(actions, vec![UiAction::RefreshDevices]);
        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));

        handle_key_event(&mut state, key(KeyCode::F(6), KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::AdbCommand);
        for c in "pm list packages".chars() {
            handle_key_event(&mut state, key(KeyCode::Char(c), KeyModifiers::NONE));
        }
        let actions = handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::None);
        assert_eq!(state.stream_mode, StreamMode::AdbCommand);
        assert_eq!(
            actions,
            vec![UiAction::RunAdbCommand {
                command: "pm list packages".into()
            }]
        );
    }
}
