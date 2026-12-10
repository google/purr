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

//! Core TUI application state and pure state-management helpers.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use crate::cli::CliArgs;
use crate::config::AppConfig;
use crate::engine::{parse_query, FilterOptions, LogStore, MatchedEntry, ParsedQuery};
use crate::model::{
    strip_ansi_and_controls, ConnectionState, DeviceInfo, ExportFormat, FilterPreset, LogEntry,
    LogLevel, PreviewMode, SortMode, StreamMode, TagStat, ThemeName, Toast,
};

/// Default toast visibility duration.
pub const DEFAULT_TOAST_DURATION: Duration = Duration::from_secs(4);

/// Rolling window duration for live lines/sec ingestion rate in `F8` Stats.
const INGESTION_WINDOW: Duration = Duration::from_secs(5);

/// Active modal dialog overlay, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    DevicePicker,
    History,
    AdbCommand,
    Help,
    Stats,
    Presets,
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

    // Query editing & history
    pub query_cursor: usize,
    pub parsed_query: ParsedQuery,
    pub query_dirty_since: Option<Instant>,
    pub last_saved_query: String,
    pub history_entries: Vec<String>,
    pub history_cycle_index: Option<usize>,
    pub history_stashed_query: Option<String>,
    pub history_modal_index: usize,
    pub history_modal_filter: String,

    // Filtered view, cursor & selection
    pub filtered: Vec<MatchedEntry>,
    pub filter_dirty: bool,
    pub selected_index: usize,
    pub scroll_offset: usize,
    pub horizontal_scroll: usize,
    pub viewport_height: usize,
    pub last_log_area: Cell<Rect>,
    pub last_log_viewport_height: Cell<usize>,
    pub selected_ids: HashSet<u64>,
    pub bookmarks: HashSet<u64>,

    // In-memory trim (Ctrl-T / Ctrl-Alt-T) & --package PID filter
    pub trim_after_id: Option<u64>,
    pub trim_timestamp: Option<String>,
    pub package_name: Option<String>,
    pub package_pids: Option<Vec<u32>>,

    // Device picker & connected device metadata
    pub current_serial: Option<String>,
    pub current_device: Option<DeviceInfo>,
    pub devices: Vec<DeviceInfo>,
    pub device_picker_index: usize,
    pub device_picker_filter: String,
    pub is_offline: bool,

    // ADB Command Mode (F6)
    pub adb_cmd_input: String,
    pub adb_cmd_cursor: usize,
    pub adb_cmd_running: bool,
    pub adb_cmd_last: Option<String>,
    pub adb_cmd_store: LogStore,
    pub adb_cmd_req_id: u64,
    pub prev_stream_mode: StreamMode,

    // Preview & Help scrolling
    pub last_preview_mode: PreviewMode,
    /// Explicit preview scroll line offset; `None` means auto-center on the target line.
    pub preview_scroll_offset: Option<usize>,
    /// When true, next render resolves scroll to the exact bottom (`max_scroll`).
    pub preview_jump_bottom: bool,
    /// Actual scroll offset rendered in the most recent frame (baseline for Shift-Up/Down).
    pub last_preview_scroll: Cell<usize>,
    /// Maximum scroll offset of the most recent preview render (clamps Shift-Down/PageDown).
    pub last_preview_max_scroll: Cell<usize>,
    pub help_scroll: usize,
    pub context_radius: usize,

    // Power features: theme, wrap, relative time, mouse, presets, stats, export
    pub theme: ThemeName,
    pub line_wrap: bool,
    pub relative_time: bool,
    pub mouse_enabled: bool,
    pub export_format: ExportFormat,
    pub presets: Vec<FilterPreset>,
    pub presets_modal_index: usize,
    pub stats_modal_index: usize,
    pub stats_top_tags: Vec<TagStat>,
    pub ingestion_samples: VecDeque<(Instant, usize)>,

    // Toast expiration & spinner animation
    pub toast_expires_at: Option<Instant>,
    pub spinner_tick: usize,
}

impl AppState {
    pub fn new(cli: &CliArgs, config: &AppConfig) -> Self {
        let _ = cli.no_instructions;
        let preview_mode = PreviewMode::Hidden;
        let last_preview_mode = PreviewMode::CurrentStreamContext;
        let is_offline = cli.file.is_some() || cli.is_stdin_mode();

        // When --package is specified, start with Some(vec![]) (0 matches) until pidof resolves,
        // never None (which would leak unrelated processes).
        let package_pids = cli.package.as_ref().map(|_| Vec::new());

        let mut state = Self {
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

            query_cursor: cli.query.chars().count(),
            parsed_query: if cli.query.is_empty() {
                ParsedQuery::default()
            } else {
                parse_query(&cli.query)
            },
            query_dirty_since: None,
            last_saved_query: cli.query.clone(),
            history_entries: Vec::new(),
            history_cycle_index: None,
            history_stashed_query: None,
            history_modal_index: 0,
            history_modal_filter: String::new(),

            filtered: Vec::new(),
            filter_dirty: true,
            selected_index: 0,
            scroll_offset: 0,
            horizontal_scroll: 0,
            viewport_height: 20,
            last_log_area: Cell::new(Rect::default()),
            last_log_viewport_height: Cell::new(0),
            selected_ids: HashSet::new(),
            bookmarks: HashSet::new(),

            trim_after_id: None,
            trim_timestamp: None,
            package_name: cli.package.clone(),
            package_pids,

            // Force current_serial = None in offline mode so Ctrl-W / F6 / Ctrl-\ never hit live ADB.
            current_serial: if is_offline { None } else { cli.serial.clone() },
            current_device: None,
            devices: Vec::new(),
            device_picker_index: 0,
            device_picker_filter: String::new(),
            is_offline,

            adb_cmd_input: String::new(),
            adb_cmd_cursor: 0,
            adb_cmd_running: false,
            adb_cmd_last: None,
            adb_cmd_store: LogStore::new(50_000),
            adb_cmd_req_id: 0,
            prev_stream_mode: StreamMode::Verbose,

            last_preview_mode,
            preview_scroll_offset: None,
            preview_jump_bottom: false,
            last_preview_scroll: Cell::new(0),
            last_preview_max_scroll: Cell::new(0),
            help_scroll: 0,
            context_radius: config.context_radius,

            theme: config.theme,
            line_wrap: config.line_wrap,
            relative_time: config.relative_time,
            mouse_enabled: config.mouse_enabled,
            export_format: config.export_format,
            presets: config.presets.clone(),
            presets_modal_index: 0,
            stats_modal_index: 0,
            stats_top_tags: Vec::new(),
            ingestion_samples: VecDeque::new(),

            toast_expires_at: None,
            spinner_tick: 0,
        };

        if let Some(ref warn) = config.config_warning {
            state.set_toast(Toast::warning(warn.clone()), Duration::from_secs(6));
        }

        if let Some(ref preset_name) = cli.preset {
            if let Some(preset) = config.find_preset(preset_name).cloned() {
                state.apply_preset(&preset);
            } else {
                state.set_toast(
                    Toast::warning(format!("Unknown preset '{preset_name}'")),
                    DEFAULT_TOAST_DURATION,
                );
            }
        }

        state
    }

    /// Returns the actual rendered log viewport height (falling back to `viewport_height`).
    pub fn effective_viewport_height(&self) -> usize {
        let rendered = self.last_log_viewport_height.get();
        if rendered > 0 {
            rendered
        } else {
            self.viewport_height.max(1)
        }
    }

    /// Prunes evicted entry IDs from `selected_ids` (against `active_store`) and `bookmarks`
    /// (against the logcat `store`).
    pub fn prune_evicted_ids(&mut self) {
        if !self.selected_ids.is_empty() {
            let active = if self.stream_mode == StreamMode::AdbCommand {
                &self.adb_cmd_store
            } else {
                &self.store
            };
            self.selected_ids
                .retain(|&id| active.get_by_id(id).is_some());
        }
        if !self.bookmarks.is_empty() {
            let store = &self.store;
            self.bookmarks.retain(|&id| store.get_by_id(id).is_some());
        }
    }

    /// Applies a [`FilterPreset`] (updating query and optional stream mode).
    pub fn apply_preset(&mut self, preset: &FilterPreset) {
        if let Some(ref stream_str) = preset.stream {
            if let Some(mode) = StreamMode::from_config_str(stream_str) {
                self.stream_mode = mode;
                self.prev_stream_mode = mode;
            }
        }
        self.selected_ids.clear();
        self.scroll_lock = false;
        self.set_query(preset.query.clone(), true);
        self.set_toast(
            Toast::info(format!("Applied preset '{}'", preset.name)),
            DEFAULT_TOAST_DURATION,
        );
    }

    /// Returns the currently active `LogStore` (ADB command output in F6 mode, else logcat).
    pub fn active_store(&self) -> &LogStore {
        if self.stream_mode == StreamMode::AdbCommand {
            &self.adb_cmd_store
        } else {
            &self.store
        }
    }

    /// Builds `FilterOptions` from the current TUI state.
    pub fn filter_options(&self) -> FilterOptions {
        let is_adb_cmd = self.stream_mode == StreamMode::AdbCommand;
        FilterOptions {
            stream_mode: self.stream_mode,
            unique_mode: if is_adb_cmd { false } else { self.unique_mode },
            sort_mode: self.sort_mode,
            package_pids: if is_adb_cmd {
                None
            } else {
                self.package_pids.clone()
            },
            trim_after_id: if is_adb_cmd { None } else { self.trim_after_id },
        }
    }

    /// Recomputes `self.filtered` from the active `LogStore` and updates cursor/scroll.
    pub fn recompute_filter(&mut self) {
        let prev_selected_id = self.selected_entry_id();
        let options = self.filter_options();
        let matches = self.active_store().filter(&self.parsed_query, &options);
        self.filtered = matches;
        self.filter_dirty = false;

        if self.filtered.is_empty() {
            self.selected_index = 0;
            self.scroll_offset = 0;
            self.preview_scroll_offset = None;
            self.preview_jump_bottom = false;
            return;
        }

        if self.scroll_lock {
            if let Some(id) = prev_selected_id {
                if let Some(pos) = self.filtered.iter().position(|m| m.entry_id == id) {
                    self.selected_index = pos;
                } else {
                    self.selected_index = self.selected_index.min(self.filtered.len() - 1);
                }
            } else {
                self.selected_index = self.selected_index.min(self.filtered.len() - 1);
            }
        } else {
            self.selected_index = self.filtered.len() - 1;
        }

        if self.selected_entry_id() != prev_selected_id {
            self.preview_scroll_offset = None;
            self.preview_jump_bottom = false;
        }

        self.adjust_scroll();
    }

    /// Updates the query text, re-parses it, marks filter dirty, and arms or clears history debounce.
    pub fn set_query(&mut self, query: String, record_history: bool) {
        self.query_cursor = query.chars().count();
        self.parsed_query = if query.is_empty() {
            ParsedQuery::default()
        } else {
            parse_query(&query)
        };
        self.query = query;
        self.filter_dirty = true;
        self.preview_scroll_offset = None;
        self.preview_jump_bottom = false;
        if record_history && !self.query.trim().is_empty() {
            self.query_dirty_since = Some(Instant::now());
        } else {
            self.query_dirty_since = None;
        }
    }

    /// Returns the currently highlighted `MatchedEntry`, if any.
    pub fn selected_match(&self) -> Option<MatchedEntry> {
        self.filtered.get(self.selected_index).copied()
    }

    /// Returns the monotonic ID of the currently highlighted entry, if any.
    pub fn selected_entry_id(&self) -> Option<u64> {
        self.selected_match().map(|m| m.entry_id)
    }

    /// Returns a reference to the currently highlighted `LogEntry`, if any.
    pub fn selected_entry(&self) -> Option<&LogEntry> {
        let matched = self.selected_match()?;
        self.active_store()
            .get_by_index(matched.store_index)
            .or_else(|| self.active_store().get_by_id(matched.entry_id))
    }

    /// Returns the ANSI-stripped raw lines of all multi-selected entries (including any currently
    /// off-filter entries still in `active_store`, ordered chronologically by entry ID), or the
    /// currently highlighted line if none are multi-selected.
    pub fn selected_lines_or_current(&self) -> Vec<String> {
        let store = self.active_store();
        if !self.selected_ids.is_empty() {
            let mut ids: Vec<u64> = self.selected_ids.iter().copied().collect();
            ids.sort_unstable();
            let lines: Vec<String> = ids
                .into_iter()
                .filter_map(|id| store.get_by_id(id))
                .map(|e| strip_ansi_and_controls(&e.raw))
                .collect();
            if !lines.is_empty() {
                return lines;
            }
        }

        if let Some(entry) = self.selected_entry() {
            vec![strip_ansi_and_controls(&entry.raw)]
        } else {
            Vec::new()
        }
    }

    /// Returns all currently filtered raw lines.
    pub fn all_filtered_lines(&self) -> Vec<String> {
        let store = self.active_store();
        self.filtered
            .iter()
            .filter_map(|m| {
                store
                    .get_by_index(m.store_index)
                    .or_else(|| store.get_by_id(m.entry_id))
                    .map(|e| e.raw.clone())
            })
            .collect()
    }

    /// Returns all currently filtered `LogEntry` items (used by `Ctrl-E` / `Ctrl-Alt-E` export).
    pub fn all_filtered_entries(&self) -> Vec<LogEntry> {
        let store = self.active_store();
        self.filtered
            .iter()
            .filter_map(|m| {
                store
                    .get_by_index(m.store_index)
                    .or_else(|| store.get_by_id(m.entry_id))
                    .cloned()
            })
            .collect()
    }

    /// Moves the cursor by `delta` rows, clamping to bounds and updating scroll offset.
    pub fn move_cursor_by(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            self.selected_index = 0;
            self.scroll_offset = 0;
            return;
        }
        let max_idx = self.filtered.len() - 1;
        let next = if delta < 0 {
            self.selected_index.saturating_sub(delta.unsigned_abs())
        } else {
            self.selected_index
                .saturating_add(delta as usize)
                .min(max_idx)
        };
        if next != self.selected_index {
            self.selected_index = next;
            self.preview_scroll_offset = None;
            self.preview_jump_bottom = false;
            self.scroll_lock = next < max_idx;
        } else if next == max_idx {
            self.scroll_lock = false;
        }
        self.adjust_scroll();
    }

    /// Positions the cursor on a specific `entry_id` inside `self.filtered`, if present.
    pub fn jump_to_entry_id(&mut self, entry_id: u64) -> bool {
        if let Some(pos) = self.filtered.iter().position(|m| m.entry_id == entry_id) {
            self.selected_index = pos;
            self.preview_scroll_offset = None;
            self.preview_jump_bottom = false;
            self.adjust_scroll();
            true
        } else {
            false
        }
    }

    /// Jumps to the next (`forward == true`) or previous bookmarked entry in `self.filtered`.
    pub fn jump_to_next_bookmark(&mut self, forward: bool) -> bool {
        if self.stream_mode == StreamMode::AdbCommand
            || self.filtered.is_empty()
            || self.bookmarks.is_empty()
        {
            return false;
        }
        let len = self.filtered.len();
        for step in 1..=len {
            let idx = if forward {
                (self.selected_index + step) % len
            } else {
                (self.selected_index + len - step) % len
            };
            if self.bookmarks.contains(&self.filtered[idx].entry_id) {
                self.selected_index = idx;
                self.scroll_lock = true;
                self.preview_scroll_offset = None;
                self.preview_jump_bottom = false;
                self.adjust_scroll();
                return true;
            }
        }
        false
    }

    /// Jumps to the next (`forward == true`) or previous non-continuation `Error`/`Fatal` entry.
    pub fn jump_to_next_error(&mut self, forward: bool) -> bool {
        if self.filtered.is_empty() {
            return false;
        }
        let len = self.filtered.len();
        let store = self.active_store();
        let found = (1..=len).find_map(|step| {
            let idx = if forward {
                (self.selected_index + step) % len
            } else {
                (self.selected_index + len - step) % len
            };
            let m = self.filtered[idx];
            let entry = store
                .get_by_index(m.store_index)
                .or_else(|| store.get_by_id(m.entry_id))?;
            (!entry.is_continuation && matches!(entry.level, LogLevel::Error | LogLevel::Fatal))
                .then_some(idx)
        });
        if let Some(idx) = found {
            self.selected_index = idx;
            self.scroll_lock = true;
            self.preview_scroll_offset = None;
            self.preview_jump_bottom = false;
            self.adjust_scroll();
            true
        } else {
            false
        }
    }

    /// Ensures `selected_index` is visible inside `[scroll_offset, scroll_offset + height)`.
    pub fn adjust_scroll(&mut self) {
        let height = self.effective_viewport_height();
        if self.filtered.is_empty() {
            self.scroll_offset = 0;
            return;
        }
        if self.selected_index < self.scroll_offset {
            self.scroll_offset = self.selected_index;
        } else if self.selected_index >= self.scroll_offset + height {
            self.scroll_offset = self.selected_index + 1 - height;
        }
        let max_offset = self.filtered.len().saturating_sub(height);
        if self.scroll_offset > max_offset {
            self.scroll_offset = max_offset;
        }
    }

    /// Records a batch of ingested lines for rolling lines/sec calculation in `F8` Stats.
    pub fn record_ingested_lines(&mut self, count: usize, now: Instant) {
        if count > 0 {
            self.ingestion_samples.push_back((now, count));
        }
        while let Some(&(ts, _)) = self.ingestion_samples.front() {
            if now.duration_since(ts) > INGESTION_WINDOW {
                self.ingestion_samples.pop_front();
            } else {
                break;
            }
        }
    }

    /// Computes rolling ingestion rate (lines/sec) over the recent window.
    pub fn rolling_lines_per_sec(&self, now: Instant) -> f64 {
        let total: usize = self
            .ingestion_samples
            .iter()
            .filter(|&&(ts, _)| now.duration_since(ts) <= INGESTION_WINDOW)
            .map(|&(_, c)| c)
            .sum();
        if total == 0 {
            return 0.0;
        }
        let oldest = self
            .ingestion_samples
            .iter()
            .find(|&&(ts, _)| now.duration_since(ts) <= INGESTION_WINDOW)
            .map(|&(ts, _)| ts)
            .unwrap_or(now);
        let secs = now.duration_since(oldest).as_secs_f64().max(1.0);
        total as f64 / secs
    }

    /// Sets a transient toast notification with an expiration duration.
    pub fn set_toast(&mut self, toast: Toast, duration: Duration) {
        self.toast = Some(toast);
        self.toast_expires_at = Some(Instant::now() + duration);
    }

    /// Clears the active toast if its expiration time has passed.
    pub fn expire_toast_if_needed(&mut self, now: Instant) -> bool {
        if let Some(expires) = self.toast_expires_at {
            if now >= expires {
                self.toast = None;
                self.toast_expires_at = None;
                return true;
            }
        }
        false
    }

    /// Returns query history entries matching `history_modal_filter` (most recent first).
    pub fn filtered_history_entries(&self) -> Vec<String> {
        let filter_lower = self.history_modal_filter.to_ascii_lowercase();
        self.history_entries
            .iter()
            .filter(|entry| {
                filter_lower.is_empty() || entry.to_ascii_lowercase().contains(&filter_lower)
            })
            .cloned()
            .collect()
    }

    /// Returns devices matching `device_picker_filter`.
    pub fn filtered_devices(&self) -> Vec<DeviceInfo> {
        let f = self.device_picker_filter.to_ascii_lowercase();
        self.devices
            .iter()
            .filter(|d| {
                f.is_empty()
                    || d.serial.to_ascii_lowercase().contains(&f)
                    || d.model
                        .as_deref()
                        .is_some_and(|m| m.to_ascii_lowercase().contains(&f))
                    || d.state.as_str().to_ascii_lowercase().contains(&f)
            })
            .cloned()
            .collect()
    }

    /// Inserts a character at the current `query_cursor` position.
    pub fn insert_query_char(&mut self, c: char) {
        let byte_idx = char_to_byte_index(&self.query, self.query_cursor);
        self.query.insert(byte_idx, c);
        self.query_cursor += 1;
        self.on_query_edited();
    }

    /// Deletes the character before `query_cursor`.
    pub fn backspace_query(&mut self) {
        if self.query_cursor == 0 {
            return;
        }
        let end_byte = char_to_byte_index(&self.query, self.query_cursor);
        let start_byte = char_to_byte_index(&self.query, self.query_cursor - 1);
        self.query.replace_range(start_byte..end_byte, "");
        self.query_cursor -= 1;
        self.on_query_edited();
    }

    /// Deletes the character at `query_cursor`.
    pub fn delete_query_char(&mut self) {
        let len = self.query.chars().count();
        if self.query_cursor >= len {
            return;
        }
        let start_byte = char_to_byte_index(&self.query, self.query_cursor);
        let end_byte = char_to_byte_index(&self.query, self.query_cursor + 1);
        self.query.replace_range(start_byte..end_byte, "");
        self.on_query_edited();
    }

    /// Kills text from `query_cursor` to the end of the query (`Ctrl-K`).
    pub fn kill_query_to_end(&mut self) {
        let byte_idx = char_to_byte_index(&self.query, self.query_cursor);
        if byte_idx < self.query.len() {
            self.query.truncate(byte_idx);
            self.on_query_edited();
        }
    }

    fn on_query_edited(&mut self) {
        self.history_cycle_index = None;
        self.history_stashed_query = None;
        self.preview_scroll_offset = None;
        self.preview_jump_bottom = false;
        self.parsed_query = if self.query.is_empty() {
            ParsedQuery::default()
        } else {
            parse_query(&self.query)
        };
        self.filter_dirty = true;
        if self.query.trim().is_empty() {
            self.query_dirty_since = None;
        } else {
            self.query_dirty_since = Some(Instant::now());
        }
    }
}

/// Converts a character index to a UTF-8 byte offset in `s`.
pub fn char_to_byte_index(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(byte_idx, _)| byte_idx)
        .unwrap_or(s.len())
}
