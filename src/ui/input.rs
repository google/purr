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

//! Pure keyboard and mouse event handling for `purr`.
//!
//! Mutates [`AppState`] deterministically and returns [`UiAction`] commands
//! for async side effects (ADB calls, clipboard, editor launch, log export, mouse capture).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::engine::{add_tag_to_query, toggle_negated_tag_in_query};
use crate::model::{
    strip_ansi_and_controls, DeviceState, ExportFormat, LogEntry, PreviewMode, StreamMode, Toast,
};
use crate::ui::state::{char_to_byte_index, ActiveModal, AppState, DEFAULT_TOAST_DURATION};

/// Side-effectful actions requested by pure input handlers, executed by the async event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiAction {
    RefreshDevices,
    SelectDevice(String),
    RunAdbCommand {
        command: String,
        req_id: u64,
    },
    FetchAdbCommandHelp {
        command: String,
        req_id: u64,
    },
    AbortAdbCommand,
    ClearLogcat,
    CopyLines(Vec<String>),
    OpenInEditor {
        lines: Vec<String>,
        line_number: Option<usize>,
    },
    CopyDeviceInfoAndBugreport,
    ExportEntries {
        entries: Vec<LogEntry>,
        format: ExportFormat,
    },
    SetMouseCapture(bool),
    SaveHistoryNow(String),
}

/// Processes a keyboard event against `state` and returns any side-effect actions.
pub fn handle_key_event(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);

    // Ctrl-C always exits cleanly (even from startup device picker).
    if ctrl && !alt && matches!(key.code, KeyCode::Char('c' | 'C')) {
        state.should_quit = true;
        return Vec::new();
    }

    // Esc closes active modal if open, otherwise exits cleanly.
    if key.code == KeyCode::Esc {
        if state.active_modal != ActiveModal::None {
            state.active_modal = ActiveModal::None;
            return Vec::new();
        }
        state.should_quit = true;
        return Vec::new();
    }

    match state.active_modal {
        ActiveModal::DevicePicker => handle_device_picker_key(state, key),
        ActiveModal::History => handle_history_modal_key(state, key),
        ActiveModal::AdbCommand => handle_adb_command_modal_key(state, key),
        ActiveModal::Help => handle_help_modal_key(state, key),
        ActiveModal::Stats => handle_stats_modal_key(state, key),
        ActiveModal::Presets => handle_presets_modal_key(state, key),
        ActiveModal::None => handle_main_key(state, key, ctrl, alt, shift),
    }
}

/// Processes mouse wheel and click-to-select events against `state`.
pub fn handle_mouse_event(state: &mut AppState, mouse: MouseEvent) {
    if !state.mouse_enabled || state.active_modal != ActiveModal::None {
        return;
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => state.move_cursor_by(-3),
        MouseEventKind::ScrollDown => state.move_cursor_by(3),
        MouseEventKind::Down(MouseButton::Left) => {
            let area = state.last_log_area.get();
            if area.width > 0
                && area.height > 0
                && mouse.column >= area.x
                && mouse.column < area.x + area.width
                && mouse.row >= area.y
                && mouse.row < area.y + area.height
            {
                let rel_row = (mouse.row - area.y) as usize;
                let target_idx = state.scroll_offset.saturating_add(rel_row);
                if target_idx < state.filtered.len() {
                    state.selected_index = target_idx;
                    state.scroll_lock = true;
                    state.preview_scroll_offset = None;
                    state.preview_jump_bottom = false;
                    state.adjust_scroll();
                }
            }
        }
        _ => {}
    }
}

fn handle_device_picker_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let devices = state.filtered_devices();
    match key.code {
        KeyCode::Up => {
            state.device_picker_index = state.device_picker_index.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down => {
            if !devices.is_empty() {
                state.device_picker_index = (state.device_picker_index + 1).min(devices.len() - 1);
            }
            Vec::new()
        }
        KeyCode::F(5) => {
            state.set_toast(Toast::info("Refreshing devices..."), DEFAULT_TOAST_DURATION);
            vec![UiAction::RefreshDevices]
        }
        KeyCode::Char('r' | 'R') if ctrl => {
            state.set_toast(Toast::info("Refreshing devices..."), DEFAULT_TOAST_DURATION);
            vec![UiAction::RefreshDevices]
        }
        KeyCode::Backspace => {
            state.device_picker_filter.pop();
            state.device_picker_index = 0;
            Vec::new()
        }
        KeyCode::Enter => {
            if let Some(dev) = devices.get(state.device_picker_index).cloned() {
                // Only allow connecting to devices in the ready `device` state.
                if dev.state != DeviceState::Device {
                    state.set_toast(
                        Toast::warning(format!(
                            "Cannot connect to {} ({})",
                            strip_ansi_and_controls(&dev.serial),
                            strip_ansi_and_controls(dev.state.as_str())
                        )),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.active_modal = ActiveModal::None;
                state.device_picker_filter.clear();
                state.current_serial = Some(dev.serial.clone());
                state.current_device = Some(dev.clone());
                state.is_offline = false;
                vec![UiAction::SelectDevice(dev.serial)]
            } else {
                Vec::new()
            }
        }
        KeyCode::Char(c) if !ctrl => {
            state.device_picker_filter.push(c);
            state.device_picker_index = 0;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_history_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    let entries = state.filtered_history_entries();
    match key.code {
        KeyCode::Up => {
            state.history_modal_index = state.history_modal_index.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down => {
            if !entries.is_empty() {
                state.history_modal_index = (state.history_modal_index + 1).min(entries.len() - 1);
            }
            Vec::new()
        }
        KeyCode::Backspace => {
            state.history_modal_filter.pop();
            state.history_modal_index = 0;
            Vec::new()
        }
        KeyCode::Enter => {
            if let Some(selected) = entries.get(state.history_modal_index).cloned() {
                state.active_modal = ActiveModal::None;
                state.history_modal_filter.clear();
                state.set_query(selected.clone(), false);
                state.last_saved_query = selected.clone();
                vec![UiAction::SaveHistoryNow(selected)]
            } else {
                state.active_modal = ActiveModal::None;
                Vec::new()
            }
        }
        KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
            state.history_modal_filter.push(c);
            state.history_modal_index = 0;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn enter_adb_command_view(state: &mut AppState, label: String) -> u64 {
    state.active_modal = ActiveModal::None;
    if state.stream_mode != StreamMode::AdbCommand {
        state.prev_stream_mode = state.stream_mode;
    }
    state.stream_mode = StreamMode::AdbCommand;
    state.preview_mode = PreviewMode::Hidden;
    state.selected_ids.clear();
    state.adb_cmd_store.clear();
    state.filtered.clear();
    state.selected_index = 0;
    state.scroll_offset = 0;
    state.scroll_lock = false;
    state.set_query(String::new(), false);
    state.adb_cmd_running = true;
    state.adb_cmd_last = Some(label);
    state.adb_cmd_req_id = state.adb_cmd_req_id.wrapping_add(1);
    state.filter_dirty = true;
    state.adb_cmd_req_id
}

fn handle_adb_command_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
        KeyCode::Enter => {
            let cmd = state.adb_cmd_input.trim().to_owned();
            if cmd.is_empty() {
                return Vec::new();
            }
            let req_id = enter_adb_command_view(state, cmd.clone());
            vec![UiAction::RunAdbCommand {
                command: cmd,
                req_id,
            }]
        }
        KeyCode::Char('h' | 'H') if ctrl => {
            let cmd = state.adb_cmd_input.trim().to_owned();
            if cmd.is_empty() {
                state.set_toast(
                    Toast::warning("Type a command first to fetch help"),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            let req_id = enter_adb_command_view(state, format!("{cmd} --help"));
            vec![UiAction::FetchAdbCommandHelp {
                command: cmd,
                req_id,
            }]
        }
        KeyCode::Backspace => {
            if state.adb_cmd_cursor > 0 {
                let end = char_to_byte_index(&state.adb_cmd_input, state.adb_cmd_cursor);
                let start = char_to_byte_index(&state.adb_cmd_input, state.adb_cmd_cursor - 1);
                state.adb_cmd_input.replace_range(start..end, "");
                state.adb_cmd_cursor -= 1;
            }
            Vec::new()
        }
        KeyCode::Delete => {
            let len = state.adb_cmd_input.chars().count();
            if state.adb_cmd_cursor < len {
                let start = char_to_byte_index(&state.adb_cmd_input, state.adb_cmd_cursor);
                let end = char_to_byte_index(&state.adb_cmd_input, state.adb_cmd_cursor + 1);
                state.adb_cmd_input.replace_range(start..end, "");
            }
            Vec::new()
        }
        KeyCode::Left => {
            state.adb_cmd_cursor = state.adb_cmd_cursor.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Right => {
            let len = state.adb_cmd_input.chars().count();
            state.adb_cmd_cursor = (state.adb_cmd_cursor + 1).min(len);
            Vec::new()
        }
        KeyCode::Home | KeyCode::Char('a') if ctrl || key.code == KeyCode::Home => {
            state.adb_cmd_cursor = 0;
            Vec::new()
        }
        KeyCode::End | KeyCode::Char('e') if ctrl || key.code == KeyCode::End => {
            state.adb_cmd_cursor = state.adb_cmd_input.chars().count();
            Vec::new()
        }
        KeyCode::Char('u') if ctrl => {
            state.adb_cmd_input.clear();
            state.adb_cmd_cursor = 0;
            Vec::new()
        }
        KeyCode::Char(c) if !ctrl => {
            let byte_idx = char_to_byte_index(&state.adb_cmd_input, state.adb_cmd_cursor);
            state.adb_cmd_input.insert(byte_idx, c);
            state.adb_cmd_cursor += 1;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_help_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    match key.code {
        KeyCode::Char('?' | 'q') | KeyCode::F(7) => {
            state.active_modal = ActiveModal::None;
            Vec::new()
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.help_scroll = state.help_scroll.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down | KeyCode::Char('j') => {
            state.help_scroll = state.help_scroll.saturating_add(1);
            Vec::new()
        }
        KeyCode::PageUp => {
            state.help_scroll = state.help_scroll.saturating_sub(10);
            Vec::new()
        }
        KeyCode::PageDown => {
            state.help_scroll = state.help_scroll.saturating_add(10);
            Vec::new()
        }
        KeyCode::Home => {
            state.help_scroll = 0;
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_stats_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    match key.code {
        KeyCode::F(8) | KeyCode::Char('q') => {
            state.active_modal = ActiveModal::None;
            Vec::new()
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.stats_modal_index = state.stats_modal_index.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !state.stats_top_tags.is_empty() {
                state.stats_modal_index =
                    (state.stats_modal_index + 1).min(state.stats_top_tags.len() - 1);
            }
            Vec::new()
        }
        KeyCode::Enter => {
            if let Some(stat) = state.stats_top_tags.get(state.stats_modal_index).cloned() {
                let updated = add_tag_to_query(&state.query, &stat.tag);
                if updated != state.query {
                    state.set_query(updated, true);
                }
                state.active_modal = ActiveModal::None;
                state.set_toast(
                    Toast::info(format!("Added tag:{}", stat.tag)),
                    DEFAULT_TOAST_DURATION,
                );
            }
            Vec::new()
        }
        KeyCode::Char('!' | 'd' | 'D') => {
            if let Some(stat) = state.stats_top_tags.get(state.stats_modal_index).cloned() {
                let updated = toggle_negated_tag_in_query(&state.query, &stat.tag);
                state.set_query(updated, true);
                state.active_modal = ActiveModal::None;
                state.set_toast(
                    Toast::info(format!("Toggled !tag:{}", stat.tag)),
                    DEFAULT_TOAST_DURATION,
                );
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_presets_modal_key(state: &mut AppState, key: KeyEvent) -> Vec<UiAction> {
    match key.code {
        KeyCode::Char('q') => {
            state.active_modal = ActiveModal::None;
            Vec::new()
        }
        KeyCode::Up | KeyCode::Char('k') => {
            state.presets_modal_index = state.presets_modal_index.saturating_sub(1);
            Vec::new()
        }
        KeyCode::Down | KeyCode::Char('j') => {
            if !state.presets.is_empty() {
                state.presets_modal_index =
                    (state.presets_modal_index + 1).min(state.presets.len() - 1);
            }
            Vec::new()
        }
        KeyCode::Enter => {
            if let Some(preset) = state.presets.get(state.presets_modal_index).cloned() {
                state.active_modal = ActiveModal::None;
                state.apply_preset(&preset);
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

fn handle_main_key(
    state: &mut AppState,
    key: KeyEvent,
    ctrl: bool,
    alt: bool,
    shift: bool,
) -> Vec<UiAction> {
    let in_adb_cmd = state.stream_mode == StreamMode::AdbCommand;

    // Function keys (F1-F10)
    match key.code {
        KeyCode::F(1) => return set_stream_mode(state, StreamMode::Error),
        KeyCode::F(2) => return set_stream_mode(state, StreamMode::Warning),
        KeyCode::F(3) => return set_stream_mode(state, StreamMode::Info),
        KeyCode::F(4) => return set_stream_mode(state, StreamMode::Verbose),
        KeyCode::F(5) => {
            state.active_modal = ActiveModal::DevicePicker;
            state.device_picker_filter.clear();
            state.device_picker_index = state
                .current_serial
                .as_ref()
                .and_then(|s| state.devices.iter().position(|d| &d.serial == s))
                .unwrap_or(0);
            return vec![UiAction::RefreshDevices];
        }
        KeyCode::F(6) => {
            state.active_modal = ActiveModal::AdbCommand;
            state.adb_cmd_cursor = state.adb_cmd_input.chars().count();
            return Vec::new();
        }
        KeyCode::F(7) => {
            state.active_modal = ActiveModal::Help;
            state.help_scroll = 0;
            return Vec::new();
        }
        KeyCode::F(8) => {
            let stats = state.active_store().stats(15);
            state.stats_top_tags = stats.top_tags;
            state.stats_modal_index = 0;
            state.active_modal = ActiveModal::Stats;
            return Vec::new();
        }
        KeyCode::F(9) => {
            state.preview_mode = PreviewMode::CurrentStreamContext;
            state.last_preview_mode = PreviewMode::CurrentStreamContext;
            state.preview_scroll_offset = None;
            state.preview_jump_bottom = false;
            state.adjust_scroll();
            return Vec::new();
        }
        KeyCode::F(10) => {
            state.preview_mode = PreviewMode::VerboseContext;
            state.last_preview_mode = PreviewMode::VerboseContext;
            state.preview_scroll_offset = None;
            state.preview_jump_bottom = false;
            state.adjust_scroll();
            return Vec::new();
        }
        _ => {}
    }

    // Ctrl + Alt chords
    if ctrl && alt {
        match key.code {
            KeyCode::Char('s' | 'S') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Tag filters unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                if let Some(tag) = state
                    .selected_entry()
                    .map(|e| e.tag.clone())
                    .filter(|t| !t.is_empty())
                {
                    let updated = add_tag_to_query(&state.query, &tag);
                    if updated != state.query {
                        state.set_query(updated, true);
                        state.set_toast(
                            Toast::info(format!("Added tag:{tag}")),
                            DEFAULT_TOAST_DURATION,
                        );
                    }
                } else {
                    state.set_toast(
                        Toast::warning("No tag on selected line"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('d' | 'D') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Tag filters unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                if let Some(tag) = state
                    .selected_entry()
                    .map(|e| e.tag.clone())
                    .filter(|t| !t.is_empty())
                {
                    let updated = toggle_negated_tag_in_query(&state.query, &tag);
                    state.set_query(updated, true);
                    state.set_toast(
                        Toast::info(format!("Toggled !tag:{tag}")),
                        DEFAULT_TOAST_DURATION,
                    );
                } else {
                    state.set_toast(
                        Toast::warning("No tag on selected line"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('t' | 'T') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Trim unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.trim_after_id = None;
                state.trim_timestamp = None;
                state.scroll_lock = false;
                state.filter_dirty = true;
                state.set_toast(Toast::info("Trim cleared"), DEFAULT_TOAST_DURATION);
                return Vec::new();
            }
            KeyCode::Char('e' | 'E') => {
                let entries = state.all_filtered_entries();
                if entries.is_empty() {
                    state.set_toast(
                        Toast::warning("No filtered logs to export"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                return vec![UiAction::ExportEntries {
                    entries,
                    format: ExportFormat::Jsonl,
                }];
            }
            _ => {}
        }
    }

    // Alt + Shift chords
    if alt && shift && !ctrl {
        match key.code {
            KeyCode::Up => {
                cycle_history(state, true);
                return Vec::new();
            }
            KeyCode::Down => {
                cycle_history(state, false);
                return Vec::new();
            }
            KeyCode::Char('e' | 'E') => {
                if !state.jump_to_next_error(false) {
                    state.set_toast(
                        Toast::info("No Error/Fatal entries in filtered view"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            _ => {}
        }
    }

    // Alt-only chords
    if alt && !ctrl {
        match key.code {
            KeyCode::Char('d' | 'D') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Level filter unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                let updated = toggle_debug_level_preserving_quotes(&state.query);
                state.set_query(updated, true);
                return Vec::new();
            }
            KeyCode::Char('e') => {
                if !state.jump_to_next_error(true) {
                    state.set_toast(
                        Toast::info("No Error/Fatal entries in filtered view"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('E') => {
                if !state.jump_to_next_error(false) {
                    state.set_toast(
                        Toast::info("No Error/Fatal entries in filtered view"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('w' | 'W') => {
                state.line_wrap = !state.line_wrap;
                let label = if state.line_wrap { "ON" } else { "OFF" };
                state.set_toast(
                    Toast::info(format!("Line wrap: {label}")),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('t' | 'T') => {
                state.relative_time = !state.relative_time;
                let label = if state.relative_time { "ON" } else { "OFF" };
                state.set_toast(
                    Toast::info(format!("Relative time delta: {label}")),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('c' | 'C') => {
                state.theme = state.theme.next();
                state.set_toast(
                    Toast::info(format!("Theme: {}", state.theme.as_str())),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('m' | 'M') => {
                state.mouse_enabled = !state.mouse_enabled;
                let label = if state.mouse_enabled { "ON" } else { "OFF" };
                state.set_toast(
                    Toast::info(format!("Mouse capture: {label}")),
                    DEFAULT_TOAST_DURATION,
                );
                return vec![UiAction::SetMouseCapture(state.mouse_enabled)];
            }
            KeyCode::Char('p' | 'P') => {
                state.presets_modal_index = 0;
                state.active_modal = ActiveModal::Presets;
                return Vec::new();
            }
            // Prev / Next bookmark: Alt-, (prev), Alt-. or Alt-] (next) — avoids Alt-[ CSI collision.
            KeyCode::Char('.' | ']') => {
                if !state.jump_to_next_bookmark(true) {
                    state.set_toast(
                        Toast::info("No bookmarked entries in filtered view"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char(',') => {
                if !state.jump_to_next_bookmark(false) {
                    state.set_toast(
                        Toast::info("No bookmarked entries in filtered view"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Backspace => {
                delete_prev_word(state);
                return Vec::new();
            }
            _ => {}
        }
    }

    // Ctrl-only chords
    if ctrl && !alt {
        match key.code {
            KeyCode::Char('p' | 'P') => {
                if state.preview_mode == PreviewMode::Hidden {
                    let next = match state.last_preview_mode {
                        PreviewMode::Hidden | PreviewMode::Instructions => {
                            PreviewMode::CurrentStreamContext
                        }
                        other => other,
                    };
                    state.preview_mode = next;
                } else {
                    state.last_preview_mode = state.preview_mode;
                    state.preview_mode = PreviewMode::Hidden;
                }
                state.adjust_scroll();
                return Vec::new();
            }
            KeyCode::Char('r' | 'R') => {
                state.active_modal = ActiveModal::History;
                state.history_modal_index = 0;
                state.history_modal_filter.clear();
                return Vec::new();
            }
            KeyCode::Char('s' | 'S') => {
                state.scroll_lock = !state.scroll_lock;
                if !state.scroll_lock && !state.filtered.is_empty() {
                    state.selected_index = state.filtered.len() - 1;
                    state.preview_scroll_offset = None;
                    state.preview_jump_bottom = false;
                    state.adjust_scroll();
                }
                let label = if state.scroll_lock { "ON" } else { "OFF" };
                state.set_toast(
                    Toast::info(format!("Scroll lock: {label}")),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('f' | 'F') => {
                let target_id = state.selected_entry_id();
                state.scroll_lock = true;
                state.preview_mode = PreviewMode::Hidden;
                state.set_query(String::new(), false);
                state.recompute_filter();
                if let Some(id) = target_id {
                    if state.jump_to_entry_id(id) {
                        state.set_toast(
                            Toast::info(format!("Jumped to line #{id} (scroll lock ON)")),
                            DEFAULT_TOAST_DURATION,
                        );
                    } else {
                        state.set_toast(
                            Toast::warning("Line no longer in view (evicted or filtered)"),
                            DEFAULT_TOAST_DURATION,
                        );
                    }
                }
                return Vec::new();
            }
            KeyCode::Char('j' | 'J') => {
                state.sort_mode = state.sort_mode.toggle();
                state.preview_scroll_offset = None;
                state.preview_jump_bottom = false;
                state.filter_dirty = true;
                state.set_toast(
                    Toast::info(format!("Sort: {}", state.sort_mode.label())),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('u' | 'U') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Unique mode unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.unique_mode = !state.unique_mode;
                state.scroll_lock = false;
                state.preview_scroll_offset = None;
                state.preview_jump_bottom = false;
                state.filter_dirty = true;
                let label = if state.unique_mode { "ON" } else { "OFF" };
                state.set_toast(
                    Toast::info(format!("Unique mode: {label}")),
                    DEFAULT_TOAST_DURATION,
                );
                return Vec::new();
            }
            KeyCode::Char('b' | 'B') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Bookmarks unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                if let Some(id) = state.selected_entry_id() {
                    if state.bookmarks.remove(&id) {
                        state.set_toast(
                            Toast::info(format!("Removed bookmark #{id}")),
                            DEFAULT_TOAST_DURATION,
                        );
                    } else {
                        state.bookmarks.insert(id);
                        state.set_toast(
                            Toast::info(format!("Bookmarked line #{id}")),
                            DEFAULT_TOAST_DURATION,
                        );
                    }
                } else {
                    state.set_toast(
                        Toast::warning("No log line selected to bookmark"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('t' | 'T') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Trim unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                if let Some(entry) = state.selected_entry().cloned() {
                    state.trim_after_id = Some(entry.id);
                    state.trim_timestamp = entry.timestamp.clone();
                    state.scroll_lock = false;
                    state.filter_dirty = true;
                    let label = entry.timestamp.unwrap_or_else(|| format!("#{}", entry.id));
                    state.set_toast(
                        Toast::info(format!("Trimmed logs to >= {label}")),
                        DEFAULT_TOAST_DURATION,
                    );
                } else {
                    state.set_toast(
                        Toast::warning("No log line selected to trim"),
                        DEFAULT_TOAST_DURATION,
                    );
                }
                return Vec::new();
            }
            KeyCode::Char('w' | 'W') => {
                if in_adb_cmd {
                    state.set_toast(
                        Toast::info("Wipe logcat unavailable in ADB Command mode"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.store.clear();
                state.filtered.clear();
                state.selected_ids.clear();
                state.bookmarks.clear();
                state.selected_index = 0;
                state.scroll_offset = 0;
                state.scroll_lock = false;
                state.trim_after_id = None;
                state.trim_timestamp = None;
                state.filter_dirty = true;
                if state.current_serial.is_some() {
                    state.set_toast(Toast::info("Clearing logcat..."), DEFAULT_TOAST_DURATION);
                } else {
                    state.set_toast(Toast::info("Buffer cleared"), DEFAULT_TOAST_DURATION);
                }
                return vec![UiAction::ClearLogcat];
            }
            KeyCode::Char('y' | 'Y') => {
                let lines = state.selected_lines_or_current();
                if lines.is_empty() {
                    state.set_toast(
                        Toast::warning("Nothing selected to copy"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.selected_ids.clear();
                return vec![UiAction::CopyLines(lines)];
            }
            KeyCode::Char('v' | 'V') => {
                let (lines, line_number) = if state.selected_ids.len() > 1 {
                    (state.selected_lines_or_current(), Some(1))
                } else {
                    let target_id = if state.selected_ids.len() == 1 {
                        state.selected_ids.iter().next().copied()
                    } else {
                        state.selected_entry_id()
                    };
                    if let Some(id) = target_id {
                        let window =
                            state
                                .active_store()
                                .context_window(id, 500, Some(state.stream_mode));
                        let line_no = window.iter().position(|e| e.id == id).map(|idx| idx + 1);
                        let raw_lines = window.into_iter().map(|e| e.raw.clone()).collect();
                        (raw_lines, line_no)
                    } else {
                        (Vec::new(), None)
                    }
                };
                if lines.is_empty() {
                    state.set_toast(
                        Toast::warning("No lines to open in editor"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                state.selected_ids.clear();
                return vec![UiAction::OpenInEditor { lines, line_number }];
            }
            // In standard Unix terminals (without Kitty keyboard protocol), Ctrl-\ sends
            // ASCII 0x1c (FS), which crossterm 0.28 decodes as Ctrl-4. Match both.
            KeyCode::Char('\\' | '4') => {
                state.selected_ids.clear();
                return vec![UiAction::CopyDeviceInfoAndBugreport];
            }
            KeyCode::Char('e' | 'E') => {
                let entries = state.all_filtered_entries();
                if entries.is_empty() {
                    state.set_toast(
                        Toast::warning("No filtered logs to export"),
                        DEFAULT_TOAST_DURATION,
                    );
                    return Vec::new();
                }
                return vec![UiAction::ExportEntries {
                    entries,
                    format: state.export_format,
                }];
            }
            KeyCode::Char('a' | 'A') => {
                state.query_cursor = 0;
                return Vec::new();
            }
            KeyCode::Char('k' | 'K') => {
                state.kill_query_to_end();
                return Vec::new();
            }
            KeyCode::Backspace => {
                delete_prev_word(state);
                return Vec::new();
            }
            _ => {}
        }
    }

    // Shift-modified navigation: preview scrolling (when open) & horizontal log scrolling
    if shift && !ctrl && !alt {
        let preview_open = state.preview_mode != PreviewMode::Hidden;
        let base_preview = state
            .preview_scroll_offset
            .unwrap_or_else(|| state.last_preview_scroll.get());
        let max_preview = state.last_preview_max_scroll.get();
        match key.code {
            KeyCode::Up if preview_open => {
                state.preview_jump_bottom = false;
                state.preview_scroll_offset = Some(base_preview.saturating_sub(1));
                return Vec::new();
            }
            KeyCode::Down if preview_open => {
                state.preview_jump_bottom = false;
                let next = base_preview.saturating_add(1);
                state.preview_scroll_offset = Some(if max_preview > 0 {
                    next.min(max_preview)
                } else {
                    next
                });
                return Vec::new();
            }
            KeyCode::PageUp if preview_open => {
                state.preview_jump_bottom = false;
                state.preview_scroll_offset = Some(base_preview.saturating_sub(10));
                return Vec::new();
            }
            KeyCode::PageDown if preview_open => {
                state.preview_jump_bottom = false;
                let next = base_preview.saturating_add(10);
                state.preview_scroll_offset = Some(if max_preview > 0 {
                    next.min(max_preview)
                } else {
                    next
                });
                return Vec::new();
            }
            KeyCode::Home if preview_open => {
                state.preview_jump_bottom = false;
                state.preview_scroll_offset = Some(0);
                return Vec::new();
            }
            KeyCode::End if preview_open => {
                state.preview_jump_bottom = true;
                state.preview_scroll_offset = None;
                return Vec::new();
            }
            KeyCode::Up
            | KeyCode::Down
            | KeyCode::PageUp
            | KeyCode::PageDown
            | KeyCode::Home
            | KeyCode::End => {
                return Vec::new();
            }
            KeyCode::Left => {
                state.horizontal_scroll = state.horizontal_scroll.saturating_sub(8);
                return Vec::new();
            }
            KeyCode::Right => {
                state.horizontal_scroll = state.horizontal_scroll.saturating_add(8);
                return Vec::new();
            }
            _ => {}
        }
    }

    // Unmodified keys (plus BackTab): navigation, Tab/Shift-Tab multi-select, ? help, query editing
    match key.code {
        KeyCode::Up => {
            state.move_cursor_by(-1);
        }
        KeyCode::Down => {
            state.move_cursor_by(1);
        }
        KeyCode::PageUp => {
            let step = state.effective_viewport_height() as isize;
            state.move_cursor_by(-step);
        }
        KeyCode::PageDown => {
            let step = state.effective_viewport_height() as isize;
            state.move_cursor_by(step);
        }
        KeyCode::Home => {
            if !state.filtered.is_empty() {
                state.selected_index = 0;
                state.scroll_lock = true;
                state.preview_scroll_offset = None;
                state.preview_jump_bottom = false;
                state.adjust_scroll();
            }
        }
        KeyCode::End => {
            if !state.filtered.is_empty() {
                state.selected_index = state.filtered.len() - 1;
                state.scroll_lock = false;
                state.preview_scroll_offset = None;
                state.preview_jump_bottom = false;
                state.adjust_scroll();
            }
        }
        KeyCode::Tab => {
            if let Some(id) = state.selected_entry_id() {
                if !state.selected_ids.remove(&id) {
                    state.selected_ids.insert(id);
                }
                if state.selected_index + 1 < state.filtered.len() {
                    state.move_cursor_by(1);
                }
            }
        }
        KeyCode::BackTab => {
            if let Some(id) = state.selected_entry_id() {
                if !state.selected_ids.remove(&id) {
                    state.selected_ids.insert(id);
                }
                if state.selected_index > 0 {
                    state.selected_index -= 1;
                    state.scroll_lock = true;
                    state.preview_scroll_offset = None;
                    state.preview_jump_bottom = false;
                    state.adjust_scroll();
                }
            }
        }
        KeyCode::Left => {
            state.query_cursor = state.query_cursor.saturating_sub(1);
        }
        KeyCode::Right => {
            let len = state.query.chars().count();
            state.query_cursor = (state.query_cursor + 1).min(len);
        }
        KeyCode::Backspace => {
            state.backspace_query();
        }
        KeyCode::Delete => {
            state.delete_query_char();
        }
        KeyCode::Char('?') if state.query.is_empty() => {
            state.active_modal = ActiveModal::Help;
            state.help_scroll = 0;
        }
        KeyCode::Char(c) if !ctrl && !alt => {
            state.insert_query_char(c);
        }
        _ => {}
    }

    Vec::new()
}

fn set_stream_mode(state: &mut AppState, mode: StreamMode) -> Vec<UiAction> {
    let leaving_adb_cmd = state.stream_mode == StreamMode::AdbCommand;
    let changed = state.stream_mode != mode;
    state.stream_mode = mode;
    state.prev_stream_mode = mode;
    state.scroll_lock = false;
    state.preview_scroll_offset = None;
    state.preview_jump_bottom = false;
    if changed {
        state.selected_ids.clear();
        state.filter_dirty = true;
        state.set_toast(
            Toast::info(format!("Stream: {}", mode.label())),
            std::time::Duration::from_secs(2),
        );
    } else if !state.filtered.is_empty() {
        // Re-pressing active F1-F4 still resets scroll lock and jumps to newest (matching v2).
        state.selected_index = state.filtered.len() - 1;
        state.adjust_scroll();
    }
    if leaving_adb_cmd {
        vec![UiAction::AbortAdbCommand]
    } else {
        Vec::new()
    }
}

/// Toggles standalone `level:debug` token in `query` without disturbing quoted phrases.
fn toggle_debug_level_preserving_quotes(query: &str) -> String {
    let mut in_quotes = false;
    let mut tokens: Vec<&str> = Vec::new();
    let mut start: Option<usize> = None;

    for (idx, ch) in query.char_indices() {
        if ch == '"' {
            if start.is_none() {
                start = Some(idx);
            }
            in_quotes = !in_quotes;
        } else if ch.is_whitespace() && !in_quotes {
            if let Some(s) = start.take() {
                tokens.push(&query[s..idx]);
            }
        } else if start.is_none() {
            start = Some(idx);
        }
    }
    if let Some(s) = start {
        tokens.push(&query[s..]);
    }

    let token = "level:debug";
    if tokens.iter().any(|t| t.eq_ignore_ascii_case(token)) {
        tokens
            .into_iter()
            .filter(|t| !t.eq_ignore_ascii_case(token))
            .collect::<Vec<_>>()
            .join(" ")
    } else if query.trim().is_empty() {
        token.to_owned()
    } else {
        format!("{} {token}", query.trim_end())
    }
}

fn cycle_history(state: &mut AppState, older: bool) {
    if state.history_entries.is_empty() {
        return;
    }
    let len = state.history_entries.len();
    // `history_entries` is newest-first (index 0 = most recent).
    if older {
        let next_idx = match state.history_cycle_index {
            None => {
                state.history_stashed_query = Some(state.query.clone());
                0
            }
            Some(i) if i + 1 < len => i + 1,
            Some(i) => i,
        };
        state.history_cycle_index = Some(next_idx);
        let q = state.history_entries[next_idx].clone();
        state.set_query(q, false);
    } else if let Some(idx) = state.history_cycle_index {
        if idx > 0 {
            let next_idx = idx - 1;
            state.history_cycle_index = Some(next_idx);
            let q = state.history_entries[next_idx].clone();
            state.set_query(q, false);
        } else {
            state.history_cycle_index = None;
            let restored = state.history_stashed_query.take().unwrap_or_default();
            state.set_query(restored, false);
        }
    }
}

fn delete_prev_word(state: &mut AppState) {
    if state.query_cursor == 0 {
        return;
    }
    let chars: Vec<char> = state.query.chars().collect();
    let mut new_cursor = state.query_cursor.min(chars.len());
    while new_cursor > 0 && chars[new_cursor - 1].is_whitespace() {
        new_cursor -= 1;
    }
    while new_cursor > 0 && !chars[new_cursor - 1].is_whitespace() {
        new_cursor -= 1;
    }
    let start_byte = char_to_byte_index(&state.query, new_cursor);
    let end_byte = char_to_byte_index(&state.query, state.query_cursor);
    state.query.replace_range(start_byte..end_byte, "");
    state.query_cursor = new_cursor;
    let q = state.query.clone();
    state.set_query(q, true);
    state.query_cursor = new_cursor;
}
