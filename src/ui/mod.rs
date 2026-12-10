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
//! help overlay, live stats, filter presets), ANSI-aware log rendering, search match highlighting,
//! themes, inline toasts, and full purr v2.0.5 hotkey parity.

pub mod ansi;
pub mod input;
pub mod render;
pub mod state;
pub mod theme;

use std::io::{self, BufRead, Stdout, Write};
use std::sync::atomic::{AtomicBool, Ordering};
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

use crate::adb::{
    AdbClient, LogcatLineParser, LogcatStreamConfig, LogcatStreamEvent, LogcatStreamHandle,
};
use crate::cli::CliArgs;
use crate::config::AppConfig;
use crate::model::{
    AdbCommandResult, AppEvent, ConnectionState, DeviceInfo, DeviceState, LogEntry, StreamMode,
    Toast,
};
use crate::sysio::{
    copy_to_clipboard, export_logs_with_format, open_in_editor_at_line, read_logs_from_file,
    QueryHistory,
};
use crate::ui::input::{handle_key_event, handle_mouse_event, UiAction};
use crate::ui::state::DEFAULT_TOAST_DURATION;

pub use crate::ui::render::render_frame;
pub use crate::ui::state::{ActiveModal, AppState};

const CAT_FACTS: &[&str] = &[
    r"                            _                    )",
    r"                            ( \_                  |",
    r"                _,-'/'_ , ;-.               \",
    r".                  ,-'  O  ( ` .<= `.              \",
    r"`.              ,'o O o 0     o , ,'-.           ,-'",
    r#"`. `.          ,'o O 0/ 0 )___,.--','"""`--._,,--'"#,
    r"__>. \       ,: ' o O/. o/  __,`--'-.                _,-'",
    r"-._   `-``._/o 0 0(),| o/-''         `-.__      __,-'|",
    r")_.   ` / ~':o ,-.\o \                 `----'     |",
    r"    `-.-| 0 o.`.\ /o|`.|                           |",
    r"        /o . ;.'`o|'|o \                           /",
    r"        |`,,'  `._/0|\',\                         /",
    r"        |`.|`._/ \o'||o |                         |",
    r"        /,`/       )./|.'|                         /",
    r"---------|.|--------\,\`--'-------------------------\",
    r"        |O|         \``.                           |",
    r"        |o|          `._)                          \",
    r"        |(|                                         \",
    r"        |O|                                          |",
    r"hh     |)|                                          |",
    r"        /(|                                          |",
    r"        (o/                                           |",
    r"        \)                                           /",
    "",
    "Cats who can purr can't roar, and vice-versa.",
    "Cheetahs can't roar, but they can meow and purr.",
    "This is because cheetahs are the cutest kittens at heart.",
    "This has been Cat Facts with Alfred.",
];

/// RAII guard that ensures raw mode, alternate screen, and mouse capture are always restored.
struct TerminalGuard {
    terminal: Terminal<CrosstermBackend<Stdout>>,
    active: bool,
    mouse_enabled: bool,
}

impl TerminalGuard {
    fn enter(mouse_enabled: bool) -> Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        execute!(stdout, EnterAlternateScreen)?;
        if mouse_enabled {
            execute!(stdout, EnableMouseCapture)?;
        }
        let backend = CrosstermBackend::new(stdout);
        let mut terminal = Terminal::new(backend)?;
        terminal.clear()?;
        Ok(Self {
            terminal,
            active: true,
            mouse_enabled,
        })
    }

    fn set_mouse_capture(&mut self, enabled: bool) -> Result<()> {
        self.mouse_enabled = enabled;
        if self.active {
            if enabled {
                execute!(self.terminal.backend_mut(), EnableMouseCapture)?;
            } else {
                execute!(self.terminal.backend_mut(), DisableMouseCapture)?;
            }
            self.terminal.backend_mut().flush()?;
        }
        Ok(())
    }

    fn suspend(&mut self) -> Result<()> {
        if self.active {
            disable_raw_mode()?;
            if self.mouse_enabled {
                execute!(self.terminal.backend_mut(), DisableMouseCapture)?;
            }
            execute!(self.terminal.backend_mut(), LeaveAlternateScreen)?;
            self.terminal.show_cursor()?;
            self.terminal.backend_mut().flush()?;
            self.active = false;
        }
        Ok(())
    }

    fn resume(&mut self) -> Result<()> {
        if !self.active {
            enable_raw_mode()?;
            execute!(self.terminal.backend_mut(), EnterAlternateScreen)?;
            if self.mouse_enabled {
                execute!(self.terminal.backend_mut(), EnableMouseCapture)?;
            }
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
                DisableMouseCapture,
                LeaveAlternateScreen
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
    stream_gen: u64,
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
                let _ = tx_clone.send(AppEvent::PackagePidsResolved {
                    serial: serial_clone,
                    package: pkg,
                    pids,
                });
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
                        LogcatStreamEvent::Batch(entries) => AppEvent::LogBatch {
                            stream_gen,
                            entries,
                        },
                        LogcatStreamEvent::State(state) => {
                            AppEvent::ConnectionChanged { stream_gen, state }
                        }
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
            let _ = tx.send(AppEvent::ConnectionChanged {
                stream_gen,
                state: ConnectionState::Disconnected(err.to_string()),
            });
            let _ = tx.send(AppEvent::Toast(Toast::error(format!(
                "Failed to start logcat: {err}"
            ))));
            None
        }
    }
}

/// Spawns a background blocking thread that streams lines from piped `stdin` into `tx`
/// so `adb logcat | purr` renders live without blocking TUI startup.
fn spawn_stdin_stream(stream_gen: u64, tx: mpsc::UnboundedSender<AppEvent>) {
    std::thread::spawn(move || {
        let stdin = io::stdin();
        let mut reader = io::BufReader::new(stdin.lock());
        let mut parser = LogcatLineParser::new();
        let mut buf = Vec::with_capacity(512);
        let mut batch = Vec::with_capacity(64);
        let mut next_id = 1u64;
        let mut last_flush = Instant::now();

        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) => {
                    if !batch.is_empty() {
                        let _ = tx.send(AppEvent::LogBatch {
                            stream_gen,
                            entries: std::mem::take(&mut batch),
                        });
                    }
                    break;
                }
                Ok(_) => {
                    while matches!(buf.last(), Some(b'\n' | b'\r')) {
                        buf.pop();
                    }
                    let line = String::from_utf8_lossy(&buf);
                    batch.push(parser.parse_line(&line, next_id));
                    next_id += 1;

                    if batch.len() >= 128
                        || last_flush.elapsed() >= Duration::from_millis(25)
                        || reader.buffer().is_empty()
                    {
                        if tx
                            .send(AppEvent::LogBatch {
                                stream_gen,
                                entries: std::mem::take(&mut batch),
                            })
                            .is_err()
                        {
                            break;
                        }
                        last_flush = Instant::now();
                    }
                }
                Err(err) => {
                    let _ = tx.send(AppEvent::Toast(Toast::error(format!(
                        "Failed to read stdin: {err}"
                    ))));
                    break;
                }
            }
        }
    });
}

/// Persistent termination signal waiter (`SIGTERM` on Unix; pending forever elsewhere).
struct TerminateSignal {
    #[cfg(unix)]
    inner: Option<tokio::signal::unix::Signal>,
}

impl TerminateSignal {
    fn new() -> Self {
        #[cfg(unix)]
        {
            Self {
                inner: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .ok(),
            }
        }
        #[cfg(not(unix))]
        {
            Self {}
        }
    }

    async fn recv(&mut self) {
        #[cfg(unix)]
        if let Some(ref mut sig) = self.inner {
            let _ = sig.recv().await;
            return;
        }
        std::future::pending::<()>().await;
    }
}

/// Main TUI entrypoint: sets up terminal raw mode / alternate screen, runs the async event loop,
/// and restores terminal state cleanly on exit.
pub async fn run_app(cli: CliArgs, config: AppConfig, adb: Arc<dyn AdbClient>) -> Result<()> {
    let mut state = AppState::new(&cli, &config);

    // Load persistent query history (0600 XDG path)
    let mut query_history =
        match QueryHistory::load(&config.history_path, config.max_history_entries) {
            Ok(h) => {
                state.history_entries = h.entries().to_vec();
                Some(h)
            }
            Err(err) => {
                state.set_toast(
                    Toast::warning(format!("History load failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                );
                None
            }
        };

    // Offline file mode (non-`-` path); piped stdin / `-f -` streams live after TerminalGuard::enter
    let stdin_mode = cli.is_stdin_mode();
    if !stdin_mode {
        if let Some(ref path) = cli.file {
            state.is_offline = true;
            state.current_serial = None;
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
                    state.record_ingested_lines(count, Instant::now());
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
        }
    } else {
        state.is_offline = true;
        state.current_serial = None;
        state.connection = ConnectionState::OfflineFile("stdin".to_owned());
    }

    let mut term = TerminalGuard::enter(state.mouse_enabled)?;
    let size = term.terminal.size()?;
    state.viewport_height = size.height.saturating_sub(4).max(1) as usize;
    state.adjust_scroll();

    let (tx, mut rx) = mpsc::unbounded_channel::<AppEvent>();
    let mut current_stream_gen: u64 = 1;

    if stdin_mode {
        spawn_stdin_stream(current_stream_gen, tx.clone());
    }

    // Dedicated crossterm event reader thread with pause/ack handshake for clean editor launch.
    let input_stop = Arc::new(AtomicBool::new(false));
    let input_paused = Arc::new(AtomicBool::new(false));
    let input_acked = Arc::new(AtomicBool::new(false));
    {
        let tx_in = tx.clone();
        let stop_flag = Arc::clone(&input_stop);
        let pause_flag = Arc::clone(&input_paused);
        let ack_flag = Arc::clone(&input_acked);
        std::thread::spawn(move || {
            while !stop_flag.load(Ordering::Relaxed) {
                if pause_flag.load(Ordering::Acquire) {
                    ack_flag.store(true, Ordering::Release);
                    std::thread::sleep(Duration::from_millis(10));
                    continue;
                }
                ack_flag.store(false, Ordering::Release);
                match event::poll(Duration::from_millis(20)) {
                    Ok(true) => {
                        if pause_flag.load(Ordering::Acquire) {
                            continue;
                        }
                        match event::read() {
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
                        }
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
            ack_flag.store(true, Ordering::Release);
        });
    }

    let mut active_stream: Option<ActiveStream> = None;
    let mut adb_cmd_task: Option<JoinHandle<()>> = None;
    let extra_adb_args = cli.parsed_adb_args();

    // Live ADB initialization
    if !state.is_offline {
        if let Some(serial) = state.current_serial.clone() {
            state.connection = ConnectionState::Connected(serial.clone());
            active_stream = start_device_stream(
                &adb,
                serial,
                extra_adb_args.clone(),
                cli.package.clone(),
                current_stream_gen,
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

    // Create persistent SIGINT / SIGTERM listeners ONCE before the loop so signals arriving
    // during draw, filtering, or Ctrl-V editor launch are never dropped.
    let mut sigterm = TerminateSignal::new();
    let ctrl_c_fut = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c_fut);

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

            _ = &mut ctrl_c_fut => {
                state.should_quit = true;
                break;
            }

            _ = sigterm.recv() => {
                state.should_quit = true;
                break;
            }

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
                                &mut adb_cmd_task,
                                &mut current_stream_gen,
                                &mut pending_batches,
                                &mut query_history,
                                &mut term,
                                &input_paused,
                                &input_acked,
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
                        state.viewport_height = h.saturating_sub(4).max(1) as usize;
                        state.last_log_viewport_height.set(0);
                        state.adjust_scroll();
                        needs_redraw = true;
                    }
                    AppEvent::LogBatch { stream_gen, entries } => {
                        if stream_gen == current_stream_gen {
                            pending_batches.extend(entries);
                        }
                    }
                    AppEvent::ConnectionChanged { stream_gen, state: conn } => {
                        if stream_gen == current_stream_gen {
                            state.connection = conn;
                            needs_redraw = true;
                        }
                    }
                    AppEvent::DevicesLoaded(res) => {
                        match res {
                            Ok(devices) => {
                                state.devices = devices;
                                let filtered_len = state.filtered_devices().len();
                                if filtered_len == 0 {
                                    state.device_picker_index = 0;
                                } else {
                                    state.device_picker_index =
                                        state.device_picker_index.min(filtered_len - 1);
                                }
                                if !state.is_offline && state.current_serial.is_none() {
                                    let ready: Vec<&DeviceInfo> = state
                                        .devices
                                        .iter()
                                        .filter(|d| d.state == DeviceState::Device)
                                        .collect();
                                    if ready.len() == 1 && state.devices.len() == 1 {
                                        let serial = ready[0].serial.clone();
                                        state.current_serial = Some(serial.clone());
                                        state.current_device = Some(ready[0].clone());
                                        state.active_modal = ActiveModal::None;
                                        state.connection = ConnectionState::Connected(serial.clone());
                                        current_stream_gen = current_stream_gen.wrapping_add(1);
                                        active_stream = start_device_stream(
                                            &adb,
                                            serial,
                                            extra_adb_args.clone(),
                                            cli.package.clone(),
                                            current_stream_gen,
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
                                if !state.is_offline && state.current_serial.is_none() {
                                    state.connection = ConnectionState::Disconnected(err.clone());
                                }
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
                            if state.current_serial.as_deref() == Some(info.serial.as_str()) {
                                state.current_device = Some(info);
                                needs_redraw = true;
                            }
                        }
                    }
                    AppEvent::AdbCommandFinished {
                        req_id,
                        result: res,
                    } => {
                        if req_id != state.adb_cmd_req_id {
                            continue;
                        }
                        state.adb_cmd_running = false;
                        state.adb_cmd_store.clear();
                        match res {
                            Ok(output) => {
                                state.adb_cmd_last = Some(output.command.clone());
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
                    AppEvent::LogcatCleared {
                        stream_gen,
                        result: res,
                    } => {
                        if stream_gen != current_stream_gen {
                            continue;
                        }
                        // Always restart live stream on both Ok and Err so a failed logcat -c
                        // never leaves live streaming dead.
                        if let Some(serial) = state.current_serial.clone() {
                            if let Some(old) = active_stream.take() {
                                old.stop();
                            }
                            pending_batches.clear();
                            current_stream_gen = current_stream_gen.wrapping_add(1);
                            active_stream = start_device_stream(
                                &adb,
                                serial,
                                extra_adb_args.clone(),
                                cli.package.clone(),
                                current_stream_gen,
                                tx.clone(),
                            );
                        }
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
                    AppEvent::PackagePidsResolved {
                        serial,
                        package,
                        pids,
                    } => {
                        if state.current_serial.as_deref() == Some(serial.as_str())
                            && state.package_name.as_deref() == Some(package.as_str())
                        {
                            let next = Some(pids);
                            if state.package_pids != next {
                                state.package_pids = next;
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
                    let count = batch.len();
                    state.store.push_batch(batch);
                    state.prune_evicted_ids();
                    state.record_ingested_lines(count, now);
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
                            needs_redraw = true;
                        }
                    }
                }

                // Expire transient toasts
                if state.expire_toast_if_needed(now) {
                    needs_redraw = true;
                }

                // Animate braille spinner while waiting for initial logs or ADB command output
                if state.active_store().is_empty() || state.adb_cmd_running {
                    state.spinner_tick = state.spinner_tick.wrapping_add(1);
                    if state.spinner_tick.is_multiple_of(3) {
                        needs_redraw = true;
                    }
                }

                // Refresh live stats modal periodically while open
                if state.active_modal == ActiveModal::Stats {
                    let stats = state.active_store().stats(15);
                    state.stats_top_tags = stats.top_tags;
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
                                let _ = tx_clone.send(AppEvent::PackagePidsResolved {
                                    serial,
                                    package: pkg,
                                    pids,
                                });
                            }
                        });
                    }
                }
            }
        }
    }

    // Flush any pending debounced query to history on clean exit.
    flush_pending_history(&mut query_history, &mut state);

    input_stop.store(true, Ordering::Relaxed);
    if let Some(task) = adb_cmd_task {
        task.abort();
    }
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
    adb_cmd_task: &mut Option<JoinHandle<()>>,
    current_stream_gen: &mut u64,
    pending_batches: &mut Vec<LogEntry>,
    query_history: &mut Option<QueryHistory>,
    term: &mut TerminalGuard,
    input_paused: &Arc<AtomicBool>,
    input_acked: &Arc<AtomicBool>,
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
            if let Some(old_cmd) = adb_cmd_task.take() {
                old_cmd.abort();
            }
            *current_stream_gen = current_stream_gen.wrapping_add(1);
            pending_batches.clear();
            state.store.clear();
            state.adb_cmd_store.clear();
            state.adb_cmd_running = false;
            state.adb_cmd_last = None;
            state.adb_cmd_req_id = state.adb_cmd_req_id.wrapping_add(1);
            if state.stream_mode == StreamMode::AdbCommand {
                state.stream_mode = StreamMode::Verbose;
                state.prev_stream_mode = StreamMode::Verbose;
            }
            state.filtered.clear();
            state.selected_ids.clear();
            state.bookmarks.clear();
            state.selected_index = 0;
            state.scroll_offset = 0;
            state.scroll_lock = false;
            state.trim_after_id = None;
            state.trim_timestamp = None;
            state.package_pids = package.as_ref().map(|_| Vec::new());
            state.filter_dirty = true;
            state.connection = ConnectionState::Connected(serial.clone());
            *active_stream = start_device_stream(
                adb,
                serial.clone(),
                extra_adb_args.to_vec(),
                package.clone(),
                *current_stream_gen,
                tx.clone(),
            );
            state.set_toast(
                Toast::success(format!("Switched to device {serial}")),
                DEFAULT_TOAST_DURATION,
            );
        }
        UiAction::RunAdbCommand { command, req_id } => {
            if let Some(old_cmd) = adb_cmd_task.take() {
                old_cmd.abort();
            }
            if command.eq_ignore_ascii_case("give me cat facts!") {
                let result = AdbCommandResult {
                    command,
                    stdout_lines: CAT_FACTS.iter().map(|s| (*s).to_owned()).collect(),
                    stderr_lines: Vec::new(),
                    exit_code: 0,
                };
                let _ = tx.send(AppEvent::AdbCommandFinished {
                    req_id,
                    result: Ok(result),
                });
                return;
            }
            let Some(serial) = state.current_serial.clone() else {
                let _ = tx.send(AppEvent::AdbCommandFinished {
                    req_id,
                    result: Err("No device connected (press F5 to pick a device)".to_owned()),
                });
                return;
            };
            let adb_clone = Arc::clone(adb);
            let tx_clone = tx.clone();
            *adb_cmd_task = Some(tokio::spawn(async move {
                let res = adb_clone
                    .run_shell_command(&serial, &command)
                    .await
                    .map_err(|e| e.to_string());
                let _ = tx_clone.send(AppEvent::AdbCommandFinished {
                    req_id,
                    result: res,
                });
            }));
        }
        UiAction::FetchAdbCommandHelp { command, req_id } => {
            if let Some(old_cmd) = adb_cmd_task.take() {
                old_cmd.abort();
            }
            let Some(serial) = state.current_serial.clone() else {
                let _ = tx.send(AppEvent::AdbCommandFinished {
                    req_id,
                    result: Err("No device connected (press F5 to pick a device)".to_owned()),
                });
                return;
            };
            let full_cmd = command.trim().to_owned();
            let adb_clone = Arc::clone(adb);
            let tx_clone = tx.clone();
            *adb_cmd_task = Some(tokio::spawn(async move {
                let res = fetch_adb_help_sequential(&adb_clone, &serial, &full_cmd).await;
                let _ = tx_clone.send(AppEvent::AdbCommandFinished {
                    req_id,
                    result: res,
                });
            }));
        }
        UiAction::AbortAdbCommand => {
            if let Some(old_cmd) = adb_cmd_task.take() {
                old_cmd.abort();
            }
            state.adb_cmd_running = false;
            state.adb_cmd_req_id = state.adb_cmd_req_id.wrapping_add(1);
        }
        UiAction::ClearLogcat => {
            pending_batches.clear();
            if let Some(serial) = state.current_serial.clone() {
                // Stop active stream immediately so pre-wipe lines never repopulate store.
                if let Some(old) = active_stream.take() {
                    old.stop();
                }
                *current_stream_gen = current_stream_gen.wrapping_add(1);
                let clear_gen = *current_stream_gen;
                let adb_clone = Arc::clone(adb);
                let tx_clone = tx.clone();
                tokio::spawn(async move {
                    let res = adb_clone
                        .clear_logcat(&serial)
                        .await
                        .map_err(|e| e.to_string());
                    let _ = tx_clone.send(AppEvent::LogcatCleared {
                        stream_gen: clear_gen,
                        result: res,
                    });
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
        UiAction::OpenInEditor { lines, line_number } => {
            // Reset ack before pausing so we strictly wait for the reader thread to park.
            input_acked.store(false, Ordering::Release);
            input_paused.store(true, Ordering::Release);
            let deadline = Instant::now() + Duration::from_millis(150);
            while !input_acked.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            let suspend_res = term.suspend();
            let editor_res = suspend_res
                .and_then(|()| open_in_editor_at_line(&lines, &config.editor, line_number));
            let resume_res = term.resume();
            input_paused.store(false, Ordering::Release);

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
        UiAction::ExportEntries { entries, format } => {
            let count = entries.len();
            let refs: Vec<&LogEntry> = entries.iter().collect();
            match export_logs_with_format(&config.export_dir, &refs, "purr_logs", format) {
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
        UiAction::SetMouseCapture(enabled) => {
            if let Err(err) = term.set_mouse_capture(enabled) {
                state.set_toast(
                    Toast::error(format!("Mouse capture toggle failed: {err}")),
                    DEFAULT_TOAST_DURATION,
                );
            }
        }
        UiAction::SaveHistoryNow(query) => {
            save_query_to_history(query_history, state, query);
        }
    }
}

/// Tries `<cmd> --help`, `<cmd> -h`, and `<cmd> help` sequentially via `AdbClient::run_shell_command`
/// (zero host shell), stopping at the first command that exits 0 with non-empty output or returns >= 15 lines.
pub async fn fetch_adb_help_sequential(
    adb: &Arc<dyn AdbClient>,
    serial: &str,
    base_cmd: &str,
) -> std::result::Result<AdbCommandResult, String> {
    let candidates = [
        format!("{base_cmd} --help"),
        format!("{base_cmd} -h"),
        format!("{base_cmd} help"),
    ];
    let mut best_ok: Option<AdbCommandResult> = None;
    let mut last_err: Option<String> = None;

    for candidate in candidates {
        match adb.run_shell_command(serial, &candidate).await {
            Ok(out) => {
                let line_count = out.stdout_lines.len() + out.stderr_lines.len();
                if (out.exit_code == 0 && line_count > 0) || line_count >= 15 {
                    return Ok(out);
                }
                let prev_lines = best_ok
                    .as_ref()
                    .map(|b| b.stdout_lines.len() + b.stderr_lines.len())
                    .unwrap_or(0);
                if best_ok.is_none() || line_count > prev_lines {
                    best_ok = Some(out);
                }
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
    }

    if let Some(out) = best_ok {
        Ok(out)
    } else {
        Err(last_err.unwrap_or_else(|| format!("Failed to fetch help for {base_cmd}")))
    }
}

/// Flushes any pending debounced query to `QueryHistory` (called on clean exit — bug #13).
pub fn flush_pending_history(query_history: &mut Option<QueryHistory>, state: &mut AppState) {
    if state.query_dirty_since.take().is_some() {
        let q = state.query.trim().to_owned();
        if !q.is_empty() && q != state.last_saved_query {
            save_query_to_history(query_history, state, q);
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
        if let Err(err) = hist.save() {
            state.set_toast(
                Toast::warning(format!("History save failed: {err}")),
                DEFAULT_TOAST_DURATION,
            );
        }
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
    use crossterm::event::{
        KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    };
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    use tempfile::tempdir;

    use crate::model::{ExportFormat, LogLevel, PreviewMode, StreamMode, ThemeName};
    use crate::ui::render::{format_time_delta, slice_query_window};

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
        assert_eq!(state.preview_mode, PreviewMode::Hidden);
        let screen = render_to_string(&state, 120, 30);
        assert!(screen.contains('●'));
        assert!(screen.contains("emulator-5554"));
        assert!(screen.contains("F4 Verb"));
        assert!(!screen.contains("LOCK:OFF"));
        assert!(!screen.contains("UNIQ:OFF"));
        assert!(screen.contains("TIME"));
        assert!(screen.contains("TAG"));
        assert!(screen.contains("MESSAGE"));
        assert!(screen.contains("ActivityManager"));
        assert!(screen.contains("CrashHandler"));
        assert!(screen.contains('❯'));
        assert!(screen.contains("F1-F4"));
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

        // F7 opens clean 2-column Help modal
        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        handle_key_event(&mut state, key(KeyCode::F(7), KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::Help);
        let help = render_to_string(&state, 100, 28);
        assert!(help.contains("Query Syntax"));
        assert!(help.contains("tag:Name"));

        // Phase 2 modals: Stats (F8) with proportion bars and Presets (Alt-P)
        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        handle_key_event(&mut state, key(KeyCode::F(8), KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::Stats);
        let stats_screen = render_to_string(&state, 100, 28);
        assert!(stats_screen.contains("Live Stats & Noisy-Tag Inspector"));
        assert!(stats_screen.contains("CrashHandler"));
        assert!(stats_screen.contains('█'));

        handle_key_event(&mut state, key(KeyCode::Esc, KeyModifiers::NONE));
        handle_key_event(&mut state, key(KeyCode::Char('p'), KeyModifiers::ALT));
        assert_eq!(state.active_modal, ActiveModal::Presets);
        let presets_screen = render_to_string(&state, 100, 28);
        assert!(presets_screen.contains("Filter Presets"));
        assert!(presets_screen.contains("crashes"));

        // Full-width bottom context previews (F9 & F10)
        state.active_modal = ActiveModal::None;
        state.preview_mode = PreviewMode::CurrentStreamContext;
        let f9 = render_to_string(&state, 120, 30);
        assert!(f9.contains("F9 Context (Current Stream)"));

        state.preview_mode = PreviewMode::VerboseContext;
        let f10 = render_to_string(&state, 120, 30);
        assert!(f10.contains("F10 Context (Verbose)"));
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
        assert!(screen.contains("UNIQUE"));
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
        let target_id = state
            .selected_entry_id()
            .expect("should match NetworkMonitor");

        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('s'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(state.query.contains("tag:NetworkMonitor"));

        // First Ctrl-Alt-D removes existing positive tag:NetworkMonitor; second adds !tag:NetworkMonitor
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('d'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(!state.query.contains("tag:NetworkMonitor"));
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('d'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(state.query.contains("!tag:NetworkMonitor"));

        state.set_query("NetworkMonitor".into(), false);
        state.recompute_filter();
        handle_key_event(&mut state, key(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert!(state.scroll_lock);
        assert!(state.query.is_empty());
        assert_eq!(state.selected_entry_id(), Some(target_id));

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
                command: "pm list packages".into(),
                req_id: 1,
            }]
        );
    }

    #[test]
    fn bugfix_device_picker_refuses_offline_and_unauthorized() {
        let mut state = make_state_with_sample_logs();
        state.devices = vec![
            DeviceInfo::new("dev-offline", DeviceState::Offline),
            DeviceInfo::new("dev-unauth", DeviceState::Unauthorized),
            DeviceInfo::new("dev-ready", DeviceState::Device),
        ];
        state.active_modal = ActiveModal::DevicePicker;
        state.device_picker_index = 0;

        let actions = handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert_eq!(state.active_modal, ActiveModal::DevicePicker);
        assert!(state
            .toast
            .as_ref()
            .unwrap()
            .message
            .contains("Cannot connect"));

        handle_key_event(&mut state, key(KeyCode::Down, KeyModifiers::NONE));
        let actions = handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(actions.is_empty());
        assert_eq!(state.active_modal, ActiveModal::DevicePicker);

        handle_key_event(&mut state, key(KeyCode::Down, KeyModifiers::NONE));
        let actions = handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(actions, vec![UiAction::SelectDevice("dev-ready".into())]);
        assert_eq!(state.active_modal, ActiveModal::None);
    }

    #[test]
    fn bugfix_preview_scrolling_uses_option_offset() {
        let mut state = make_state_with_sample_logs();
        state.preview_mode = PreviewMode::VerboseContext;
        assert_eq!(state.preview_scroll_offset, None);
        let _ = render_to_string(&state, 120, 12);

        handle_key_event(&mut state, key(KeyCode::Down, KeyModifiers::SHIFT));
        assert!(state.preview_scroll_offset.is_some());

        handle_key_event(&mut state, key(KeyCode::Home, KeyModifiers::SHIFT));
        assert_eq!(state.preview_scroll_offset, Some(0));

        handle_key_event(&mut state, key(KeyCode::End, KeyModifiers::SHIFT));
        assert!(state.preview_jump_bottom);
        assert_eq!(state.preview_scroll_offset, None);
    }

    #[test]
    fn audit_p0_p1_p2_ui_fixes() {
        // P0-2: offline mode forces current_serial = None even if -s was supplied
        let cli = CliArgs::parse_from(["purr", "-f", "/tmp/offline.log", "-s", "emulator-5554"]);
        let cfg = AppConfig::from_env_and_cli(&cli);
        let offline_state = AppState::new(&cli, &cfg);
        assert!(offline_state.is_offline);
        assert_eq!(offline_state.current_serial, None);

        // P1-2: last_log_viewport_height starts at 0 so effective_viewport_height uses viewport_height
        assert_eq!(offline_state.last_log_viewport_height.get(), 0);
        assert_eq!(
            offline_state.effective_viewport_height(),
            offline_state.viewport_height
        );

        // P1-7: DevicePicker blocks Recovery/Sideload/Unknown (only DeviceState::Device allowed)
        let mut state = make_state_with_sample_logs();
        state.devices = vec![
            DeviceInfo::new("dev-recovery", DeviceState::Recovery),
            DeviceInfo::new("dev-sideload", DeviceState::Sideload),
        ];
        state.active_modal = ActiveModal::DevicePicker;
        state.device_picker_index = 0;
        assert!(handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE)).is_empty());
        assert_eq!(state.active_modal, ActiveModal::DevicePicker);
        // Ctrl-C exits even while DevicePicker modal is open
        handle_key_event(&mut state, key(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(state.should_quit);
        state.should_quit = false;
        state.active_modal = ActiveModal::None;

        // P1-9: Alt-, (prev) and Alt-. (next) bookmarks
        state.selected_index = 1;
        let bm_id = state.selected_entry_id().unwrap();
        handle_key_event(&mut state, key(KeyCode::Char('b'), KeyModifiers::CONTROL));
        state.selected_index = 4;
        handle_key_event(&mut state, key(KeyCode::Char(','), KeyModifiers::ALT));
        assert_eq!(state.selected_entry_id(), Some(bm_id));
        state.selected_index = 0;
        handle_key_event(&mut state, key(KeyCode::Char('.'), KeyModifiers::ALT));
        assert_eq!(state.selected_entry_id(), Some(bm_id));

        // P1-11: BackTab (Shift-Tab) toggles selection and moves cursor up while keeping scroll_lock
        state.selected_index = 3;
        let id3 = state.selected_entry_id().unwrap();
        handle_key_event(&mut state, key(KeyCode::BackTab, KeyModifiers::SHIFT));
        assert!(state.selected_ids.contains(&id3));
        assert_eq!(state.selected_index, 2);
        assert!(state.scroll_lock);

        // P1-11: selected_lines_or_current retains off-filter selections & strips ANSI
        state.set_query("VerboseTag".into(), false);
        state.recompute_filter();
        let copied = state.selected_lines_or_current();
        assert_eq!(copied.len(), 1);
        assert!(copied[0].contains("CrashHandler"));

        // P1-12: long toast is truncated with `…` instead of silently dropped
        state.set_toast(
            Toast::info("This is a very long toast notification that must truncate cleanly instead of vanishing"),
            DEFAULT_TOAST_DURATION,
        );
        let screen = render_to_string(&state, 80, 20);
        assert!(screen.contains("This is a very long"));
        assert!(screen.contains('…'));

        // P2: set_query(q, false) clears query_dirty_since
        state.set_query("dirty".into(), true);
        assert!(state.query_dirty_since.is_some());
        state.set_query("cycled".into(), false);
        assert!(state.query_dirty_since.is_none());
    }

    #[test]
    fn bugfix_package_empty_pids_keeps_zero_matches_and_viewport_tracks_render() {
        let cli = CliArgs::parse_from(["purr", "--package", "com.example.missing"]);
        let config = AppConfig::from_env_and_cli(&cli);
        let mut state = AppState::new(&cli, &config);
        assert_eq!(state.package_pids, Some(Vec::new()));
        state.store.push(LogEntry::new(
            1,
            Some("04-19 10:00:00.100".into()),
            Some(9999),
            Some(9999),
            LogLevel::Info,
            "Other".into(),
            "should not leak".into(),
            "raw".into(),
        ));
        state.recompute_filter();
        assert!(state.filtered.is_empty());

        // Bottom preview split reduces log viewport height; last_log_viewport_height must match
        state.preview_mode = PreviewMode::CurrentStreamContext;
        let _ = render_to_string(&state, 80, 20);
        assert!(state.last_log_viewport_height.get() < 15);
        assert_eq!(
            state.effective_viewport_height(),
            state.last_log_viewport_height.get()
        );
    }

    #[test]
    fn bugfix_offline_wipe_toasts_buffer_cleared_and_history_flushes_on_exit() {
        let mut state = make_state_with_sample_logs();
        state.current_serial = None;
        let _ = handle_key_event(&mut state, key(KeyCode::Char('w'), KeyModifiers::CONTROL));
        assert_eq!(
            state.toast.as_ref().map(|t| t.message.as_str()),
            Some("Buffer cleared")
        );

        let dir = tempdir().unwrap();
        let hist_path = dir.path().join("history.txt");
        let mut hist = Some(QueryHistory::load(&hist_path, 50).unwrap());
        state.set_query("tag:FlushedOnExit".into(), true);
        assert!(state.query_dirty_since.is_some());
        flush_pending_history(&mut hist, &mut state);
        assert!(state.query_dirty_since.is_none());
        let reloaded = QueryHistory::load(&hist_path, 50).unwrap();
        assert_eq!(
            reloaded.entries().first().map(String::as_str),
            Some("tag:FlushedOnExit")
        );
    }

    #[test]
    fn bugfix_long_query_window_and_pinned_gutter_hscroll() {
        let long_q = "a".repeat(60);
        let (vis, col) = slice_query_window(&long_q, 60, 20);
        assert!(vis.len() <= 20);
        assert!(col <= 20);

        let mut state = make_state_with_sample_logs();
        state.horizontal_scroll = 12;
        let screen = render_to_string(&state, 120, 20);
        // Pinned gutter elements (compact timestamp, level badge, tag) remain visible despite horizontal_scroll
        assert!(screen.contains("CrashHandler"));
        assert!(screen.contains("10:00:04.500"));
    }

    #[test]
    fn phase2_features_bookmarks_error_jump_wrap_delta_theme_mouse_stats_presets_export() {
        let mut state = make_state_with_sample_logs();

        // Alt-W line wrap
        handle_key_event(&mut state, key(KeyCode::Char('w'), KeyModifiers::ALT));
        assert!(state.line_wrap);
        let wrapped = render_to_string(&state, 120, 20);
        assert!(wrapped.contains("WRAP"));

        // Alt-T relative time delta
        handle_key_event(&mut state, key(KeyCode::Char('t'), KeyModifiers::ALT));
        assert!(state.relative_time);
        assert_eq!(format_time_delta(1500), "+1.5s");
        assert_eq!(format_time_delta(12), "+12ms");
        let delta_screen = render_to_string(&state, 120, 20);
        assert!(delta_screen.contains("ΔT"));
        assert!(delta_screen.contains("+1.1s"));

        // Alt-C cycle theme
        assert_eq!(state.theme, ThemeName::Dark);
        handle_key_event(&mut state, key(KeyCode::Char('c'), KeyModifiers::ALT));
        assert_eq!(state.theme, ThemeName::Light);

        // Ctrl-B bookmark & Alt-[ / Alt-] navigation
        state.selected_index = 1;
        let bm_id = state.selected_entry_id().unwrap();
        handle_key_event(&mut state, key(KeyCode::Char('b'), KeyModifiers::CONTROL));
        assert!(state.bookmarks.contains(&bm_id));
        state.selected_index = 4;
        handle_key_event(&mut state, key(KeyCode::Char(']'), KeyModifiers::ALT));
        assert_eq!(state.selected_entry_id(), Some(bm_id));

        // Alt-E / Alt-Shift-E jump to next/prev Error/Fatal
        state.selected_index = 0;
        handle_key_event(&mut state, key(KeyCode::Char('e'), KeyModifiers::ALT));
        assert_eq!(state.selected_entry().unwrap().level, LogLevel::Error);
        let first_err = state.selected_index;
        handle_key_event(&mut state, key(KeyCode::Char('e'), KeyModifiers::ALT));
        assert_ne!(state.selected_index, first_err);

        // Alt-M mouse toggle & click-to-select
        state.mouse_enabled = false;
        let actions = handle_key_event(&mut state, key(KeyCode::Char('m'), KeyModifiers::ALT));
        assert!(state.mouse_enabled);
        assert_eq!(actions, vec![UiAction::SetMouseCapture(true)]);
        let _ = render_to_string(&state, 120, 20);
        let log_area = state.last_log_area.get();
        handle_mouse_event(
            &mut state,
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: log_area.x + 2,
                row: log_area.y + 1,
                modifiers: KeyModifiers::NONE,
            },
        );
        assert_eq!(state.selected_index, state.scroll_offset + 1);

        // F8 Stats modal -> Enter adds top tag to query
        handle_key_event(&mut state, key(KeyCode::F(8), KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::Stats);
        handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::None);
        assert!(state.query.contains("tag:CrashHandler"));

        // Alt-P Presets modal -> Enter applies first preset ("crashes")
        handle_key_event(&mut state, key(KeyCode::Char('p'), KeyModifiers::ALT));
        assert_eq!(state.active_modal, ActiveModal::Presets);
        handle_key_event(&mut state, key(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(state.active_modal, ActiveModal::None);
        assert_eq!(state.stream_mode, StreamMode::Error);

        // Ctrl-\ (both Kitty `\` and standard Unix 0x1c -> crossterm Ctrl-4)
        assert_eq!(
            handle_key_event(&mut state, key(KeyCode::Char('\\'), KeyModifiers::CONTROL)),
            vec![UiAction::CopyDeviceInfoAndBugreport]
        );
        assert_eq!(
            handle_key_event(&mut state, key(KeyCode::Char('4'), KeyModifiers::CONTROL)),
            vec![UiAction::CopyDeviceInfoAndBugreport]
        );

        // Ctrl-Alt-E exports as JSONL
        state.stream_mode = StreamMode::Verbose;
        state.set_query(String::new(), false);
        state.recompute_filter();
        let actions = handle_key_event(
            &mut state,
            key(
                KeyCode::Char('e'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(matches!(
            actions.first(),
            Some(UiAction::ExportEntries {
                format: ExportFormat::Jsonl,
                ..
            })
        ));
    }

    #[test]
    fn v2_parity_fixes_a1_through_a6_and_a8() {
        let mut state = make_state_with_sample_logs();

        // A6: moving up locks scroll; moving back to bottom (Down / End) clears scroll_lock
        assert!(!state.scroll_lock);
        handle_key_event(&mut state, key(KeyCode::Up, KeyModifiers::NONE));
        assert!(state.scroll_lock);
        handle_key_event(&mut state, key(KeyCode::Down, KeyModifiers::NONE));
        assert!(!state.scroll_lock);

        handle_key_event(&mut state, key(KeyCode::Home, KeyModifiers::NONE));
        assert!(state.scroll_lock);
        handle_key_event(&mut state, key(KeyCode::End, KeyModifiers::NONE));
        assert!(!state.scroll_lock);

        // A1: Ctrl-V without multi-select opens ±500 context window around selected entry
        state.set_query("NetworkMonitor".into(), false);
        state.recompute_filter();
        assert_eq!(state.filtered.len(), 1);
        let actions = handle_key_event(&mut state, key(KeyCode::Char('v'), KeyModifiers::CONTROL));
        match actions.as_slice() {
            [UiAction::OpenInEditor { lines, line_number }] => {
                // Full verbose store has 5 lines around NetworkMonitor (#3), so cursor line is 3
                assert_eq!(lines.len(), 5);
                assert_eq!(*line_number, Some(3));
            }
            other => panic!("expected OpenInEditor with ±500 context, got {other:?}"),
        }

        // A3: Ctrl-F hides preview pane while jumping and clearing query
        state.preview_mode = PreviewMode::CurrentStreamContext;
        handle_key_event(&mut state, key(KeyCode::Char('f'), KeyModifiers::CONTROL));
        assert_eq!(state.preview_mode, PreviewMode::Hidden);
        assert!(state.scroll_lock);
        assert!(state.query.is_empty());

        // A2: F1-F4, Ctrl-U, Ctrl-T, Ctrl-Alt-T, Ctrl-W all reset scroll_lock = false
        handle_key_event(&mut state, key(KeyCode::F(2), KeyModifiers::NONE));
        assert!(!state.scroll_lock);
        state.scroll_lock = true;
        handle_key_event(&mut state, key(KeyCode::Char('u'), KeyModifiers::CONTROL));
        assert!(!state.scroll_lock);
        state.scroll_lock = true;
        handle_key_event(&mut state, key(KeyCode::Char('t'), KeyModifiers::CONTROL));
        assert!(!state.scroll_lock);
        state.scroll_lock = true;
        handle_key_event(
            &mut state,
            key(
                KeyCode::Char('t'),
                KeyModifiers::CONTROL | KeyModifiers::ALT,
            ),
        );
        assert!(!state.scroll_lock);

        // A4: Ctrl-Y and Ctrl-\ clear multi-selection
        state.selected_ids.insert(1);
        state.selected_ids.insert(2);
        let _ = handle_key_event(&mut state, key(KeyCode::Char('y'), KeyModifiers::CONTROL));
        assert!(state.selected_ids.is_empty());

        state.selected_ids.insert(3);
        let _ = handle_key_event(&mut state, key(KeyCode::Char('\\'), KeyModifiers::CONTROL));
        assert!(state.selected_ids.is_empty());

        // A8: classic ASCII cheetah + Alfred's Cat Facts
        assert!(CAT_FACTS
            .iter()
            .any(|l| l.contains("Cat Facts with Alfred")));
        assert!(CAT_FACTS.iter().any(|l| l.contains("Cheetahs can't roar")));
    }

    #[tokio::test]
    async fn v2_parity_a5_help_falls_back_from_double_dash_to_h_and_help() {
        use std::sync::Mutex;

        struct FallbackAdb {
            seen: Mutex<Vec<String>>,
        }

        impl AdbClient for FallbackAdb {
            fn list_devices(&self) -> crate::adb::BoxFuture<'_, Result<Vec<DeviceInfo>>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn get_device_info<'a>(
                &'a self,
                serial: &'a str,
            ) -> crate::adb::BoxFuture<'a, Result<DeviceInfo>> {
                let s = serial.to_owned();
                Box::pin(async move { Ok(DeviceInfo::new(s, DeviceState::Device)) })
            }
            fn spawn_logcat_stream(
                &self,
                _config: LogcatStreamConfig,
            ) -> Result<LogcatStreamHandle> {
                anyhow::bail!("unused")
            }
            fn run_shell_command<'a>(
                &'a self,
                _serial: &'a str,
                command: &'a str,
            ) -> crate::adb::BoxFuture<'a, Result<AdbCommandResult>> {
                let cmd = command.to_owned();
                self.seen.lock().unwrap().push(cmd.clone());
                Box::pin(async move {
                    if cmd.ends_with(" help") {
                        Ok(AdbCommandResult {
                            command: cmd,
                            stdout_lines: vec!["Package manager (pm) usage:".into()],
                            stderr_lines: Vec::new(),
                            exit_code: 0,
                        })
                    } else {
                        Ok(AdbCommandResult {
                            command: cmd,
                            stdout_lines: Vec::new(),
                            stderr_lines: vec!["Unknown option".into()],
                            exit_code: 1,
                        })
                    }
                })
            }
            fn clear_logcat<'a>(
                &'a self,
                _serial: &'a str,
            ) -> crate::adb::BoxFuture<'a, Result<()>> {
                Box::pin(async { Ok(()) })
            }
            fn capture_bugreport<'a>(
                &'a self,
                _serial: &'a str,
                _output_dir: &'a std::path::Path,
            ) -> crate::adb::BoxFuture<'a, Result<std::path::PathBuf>> {
                Box::pin(async { anyhow::bail!("unused") })
            }
            fn resolve_package_pids<'a>(
                &'a self,
                _serial: &'a str,
                _package: &'a str,
            ) -> crate::adb::BoxFuture<'a, Result<Vec<u32>>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn version(&self) -> crate::adb::BoxFuture<'_, Result<String>> {
                Box::pin(async { Ok("mock".into()) })
            }
        }

        let adb_impl = Arc::new(FallbackAdb {
            seen: Mutex::new(Vec::new()),
        });
        let adb: Arc<dyn AdbClient> = adb_impl.clone();
        let res = fetch_adb_help_sequential(&adb, "emu", "pm").await.unwrap();
        assert_eq!(res.command, "pm help");
        assert_eq!(
            *adb_impl.seen.lock().unwrap(),
            vec!["pm --help", "pm -h", "pm help"]
        );
    }
}
