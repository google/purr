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

//! High-density, flicker-free `ratatui` renderer for `purr`.

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::UnicodeWidthStr;

use crate::model::{
    ConnectionState, DeviceState, LogEntry, LogLevel, PreviewMode, StreamMode, Toast, ToastLevel,
};
use crate::ui::ansi::parse_ansi_line;
use crate::ui::state::{ActiveModal, AppState};

/// Renders a complete TUI frame from [`AppState`].
pub fn render_frame(frame: &mut Frame<'_>, state: &AppState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let active_toast = effective_toast(state);
    let has_toast = active_toast.is_some() && area.height >= 5;
    let header_height = if area.height >= 4 { 1 } else { 0 };
    let toast_height = if has_toast { 1 } else { 0 };
    let footer_height = if area.height >= 3 { 1 } else { 0 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(1),
            Constraint::Length(toast_height),
            Constraint::Length(footer_height),
        ])
        .split(area);

    if header_height > 0 {
        render_header(frame, chunks[0], state);
    }

    render_body(frame, chunks[1], state);

    if let Some(toast) = active_toast {
        if toast_height > 0 {
            render_toast(frame, chunks[2], &toast);
        }
    }

    if footer_height > 0 {
        render_query_bar(frame, chunks[3], state);
    }

    match state.active_modal {
        ActiveModal::None => {}
        ActiveModal::DevicePicker => render_device_picker_modal(frame, area, state),
        ActiveModal::History => render_history_modal(frame, area, state),
        ActiveModal::AdbCommand => render_adb_command_modal(frame, area, state),
        ActiveModal::Help => render_help_modal(frame, area, state),
    }
}

fn effective_toast(state: &AppState) -> Option<Toast> {
    if let Some(ref err) = state.parsed_query.error {
        return Some(Toast::error(format!("Query error: {err}")));
    }
    state.toast.clone()
}

fn render_header(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let mut spans: Vec<Span<'static>> = Vec::new();

    // Connection indicator + device serial / offline file badge
    match &state.connection {
        ConnectionState::Connected(serial) => {
            spans.push(Span::styled(
                " => ",
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ));
            let label = if let Some(model) = state
                .current_device
                .as_ref()
                .and_then(|d| d.model.as_deref())
            {
                format!("{serial} ({model})")
            } else {
                serial.clone()
            };
            spans.push(Span::styled(
                label,
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        ConnectionState::Reconnecting {
            serial, attempt, ..
        } => {
            spans.push(Span::styled(
                " != ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{serial} (reconnecting #{attempt})"),
                Style::default().fg(Color::Yellow),
            ));
        }
        ConnectionState::Disconnected(msg) => {
            spans.push(Span::styled(
                " != ",
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                msg.clone(),
                Style::default().fg(Color::Red),
            ));
        }
        ConnectionState::Connecting => {
            spans.push(Span::styled(
                " .. ",
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                "Connecting",
                Style::default().fg(Color::Yellow),
            ));
        }
        ConnectionState::OfflineFile(name) => {
            spans.push(Span::styled(
                " [FILE] ",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                name.clone(),
                Style::default().fg(Color::White),
            ));
        }
    }

    spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));

    // Stream level badge
    let stream_color = match state.stream_mode {
        StreamMode::Error => Color::Red,
        StreamMode::Warning => Color::Yellow,
        StreamMode::Info => Color::Green,
        StreamMode::Verbose => Color::Cyan,
        StreamMode::AdbCommand => Color::Magenta,
    };
    spans.push(Span::styled(
        format!("STREAM:{}", state.stream_mode.label()),
        Style::default()
            .fg(stream_color)
            .add_modifier(Modifier::BOLD),
    ));

    // Sort badge
    spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
    spans.push(Span::styled(
        format!("SORT:{}", state.sort_mode.label()),
        Style::default().fg(Color::White),
    ));

    // Scroll Lock badge
    spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
    let (lock_label, lock_color) = if state.scroll_lock {
        ("LOCK:ON", Color::Yellow)
    } else {
        ("LOCK:OFF", Color::DarkGray)
    };
    spans.push(Span::styled(lock_label, Style::default().fg(lock_color)));

    // Unique Mode badge
    spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
    let (uniq_label, uniq_color) = if state.unique_mode {
        ("UNIQ:ON", Color::Magenta)
    } else {
        ("UNIQ:OFF", Color::DarkGray)
    };
    spans.push(Span::styled(
        uniq_label,
        Style::default()
            .fg(uniq_color)
            .add_modifier(if state.unique_mode {
                Modifier::BOLD
            } else {
                Modifier::empty()
            }),
    ));

    // Trim badge
    if state.trim_after_id.is_some() {
        spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
        let label = match &state.trim_timestamp {
            Some(ts) => format!("TRIM:{ts}"),
            None => "TRIM:ON".to_owned(),
        };
        spans.push(Span::styled(
            label,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Package filter badge
    if let Some(ref pkg) = state.package_name {
        spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(
            format!("PKG:{pkg}"),
            Style::default().fg(Color::Cyan),
        ));
    }

    // Multi-select count badge
    if !state.selected_ids.is_empty() {
        spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(
            format!("SEL:{}", state.selected_ids.len()),
            Style::default()
                .fg(Color::LightYellow)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Matched / total line counts
    spans.push(Span::styled(" | ", Style::default().fg(Color::DarkGray)));
    spans.push(Span::styled(
        format!("{}/{}", state.filtered.len(), state.active_store().len()),
        Style::default()
            .fg(Color::White)
            .add_modifier(Modifier::BOLD),
    ));

    let header = Paragraph::new(Line::from(spans))
        .style(Style::default().bg(Color::Black).fg(Color::White));
    frame.render_widget(header, area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    if state.preview_mode == PreviewMode::Hidden || area.width < 24 || area.height < 6 {
        render_log_viewport(frame, area, state);
        return;
    }

    let direction = if area.width >= 100 {
        Direction::Horizontal
    } else {
        Direction::Vertical
    };

    let panes = Layout::default()
        .direction(direction)
        .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
        .split(area);

    render_log_viewport(frame, panes[0], state);
    render_preview_pane(frame, panes[1], state);
}

fn render_log_viewport(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let title = if state.stream_mode == StreamMode::AdbCommand {
        match &state.adb_cmd_last {
            Some(cmd) if state.adb_cmd_running => format!(" ADB Command: {cmd} (running...) "),
            Some(cmd) => format!(" ADB Command: {cmd} "),
            None => " ADB Command ".to_owned(),
        }
    } else {
        " Logs ".to_owned()
    };

    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(title, Style::default().fg(Color::Cyan)));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let store = state.active_store();
    let visible_rows = inner.height as usize;

    if state.filtered.is_empty() {
        let empty_msg = if store.is_empty() {
            if state.adb_cmd_running {
                "Running ADB command..."
            } else {
                "Waiting for logs..."
            }
        } else {
            "No log lines match the current filter."
        };
        let p = Paragraph::new(Line::from(Span::styled(
            empty_msg,
            Style::default().fg(Color::DarkGray),
        )));
        frame.render_widget(p, inner);
        return;
    }

    let start = state
        .scroll_offset
        .min(state.filtered.len().saturating_sub(1));
    let end = (start + visible_rows).min(state.filtered.len());

    let mut lines = Vec::with_capacity(end - start);
    for (rel_idx, matched) in state.filtered[start..end].iter().enumerate() {
        let abs_idx = start + rel_idx;
        let is_cursor = abs_idx == state.selected_index;
        let is_selected = state.selected_ids.contains(&matched.entry_id);

        if let Some(entry) = store
            .get_by_index(matched.store_index)
            .or_else(|| store.get_by_id(matched.entry_id))
        {
            let repeat = if state.unique_mode {
                matched.repeat_count
            } else {
                1
            };
            let line = format_log_line(
                entry,
                is_cursor,
                is_selected,
                repeat,
                state.horizontal_scroll,
            );
            lines.push(line);
        }
    }

    let paragraph = Paragraph::new(lines);
    frame.render_widget(paragraph, inner);
}

fn format_log_line(
    entry: &LogEntry,
    is_cursor: bool,
    is_selected: bool,
    repeat_count: u32,
    h_scroll: usize,
) -> Line<'static> {
    let row_bg = if is_cursor {
        Style::default().bg(Color::DarkGray)
    } else {
        Style::default()
    };

    let mut spans: Vec<Span<'static>> = Vec::new();

    // Cursor marker
    spans.push(Span::styled(
        if is_cursor { ">" } else { " " },
        row_bg.fg(Color::Cyan).add_modifier(Modifier::BOLD),
    ));

    // Multi-select marker
    spans.push(Span::styled(
        if is_selected { "*" } else { " " },
        row_bg.fg(Color::LightYellow).add_modifier(Modifier::BOLD),
    ));

    // Unique repeat count badge
    if repeat_count > 1 {
        spans.push(Span::styled(
            format!("[×{repeat_count}] "),
            row_bg.fg(Color::Magenta).add_modifier(Modifier::BOLD),
        ));
    }

    // Structured logcat line vs raw unstructured line
    if entry.timestamp.is_some() || !entry.tag.is_empty() || entry.level != LogLevel::Unknown {
        if let Some(ref ts) = entry.timestamp {
            spans.push(Span::styled(
                format!("{ts} "),
                row_bg.fg(if is_cursor {
                    Color::Gray
                } else {
                    Color::DarkGray
                }),
            ));
        }

        if let (Some(pid), Some(tid)) = (entry.pid, entry.tid) {
            spans.push(Span::styled(
                format!("{pid:>5} {tid:>5} "),
                row_bg.fg(if is_cursor {
                    Color::Gray
                } else {
                    Color::DarkGray
                }),
            ));
        } else if let Some(pid) = entry.pid {
            spans.push(Span::styled(
                format!("{pid:>5} "),
                row_bg.fg(if is_cursor {
                    Color::Gray
                } else {
                    Color::DarkGray
                }),
            ));
        }

        // Level badge
        let level_style = level_badge_style(entry.level, is_cursor);
        spans.push(Span::styled(
            format!(" {} ", entry.level.as_char()),
            level_style,
        ));
        spans.push(Span::styled(" ", row_bg));

        if !entry.tag.is_empty() {
            spans.push(Span::styled(
                format!("{}: ", entry.tag),
                row_bg.fg(Color::Cyan).add_modifier(if is_cursor {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ));
        }

        let msg_base = message_base_style(entry.level, is_cursor);
        let msg_spans = parse_ansi_line(&entry.message, msg_base);
        spans.extend(msg_spans);
    } else {
        let base = if is_cursor {
            row_bg.fg(Color::White)
        } else {
            Style::default().fg(Color::White)
        };
        spans.extend(parse_ansi_line(&entry.raw, base));
    }

    if h_scroll > 0 {
        spans = apply_horizontal_scroll(spans, h_scroll);
    }

    Line::from(spans).style(row_bg)
}

fn level_badge_style(level: LogLevel, is_cursor: bool) -> Style {
    let base = if is_cursor {
        Style::default().bg(Color::DarkGray)
    } else {
        Style::default()
    };
    match level {
        LogLevel::Error | LogLevel::Fatal => base.fg(Color::Red).add_modifier(Modifier::BOLD),
        LogLevel::Warning => base.fg(Color::Yellow).add_modifier(Modifier::BOLD),
        LogLevel::Info => base.fg(Color::Green),
        LogLevel::Debug => base.fg(Color::Cyan),
        LogLevel::Verbose | LogLevel::Unknown => base.fg(if is_cursor {
            Color::Gray
        } else {
            Color::DarkGray
        }),
    }
}

fn message_base_style(level: LogLevel, is_cursor: bool) -> Style {
    let base = if is_cursor {
        Style::default().bg(Color::DarkGray)
    } else {
        Style::default()
    };
    match level {
        LogLevel::Error | LogLevel::Fatal => base.fg(Color::LightRed),
        LogLevel::Warning => base.fg(Color::LightYellow),
        LogLevel::Verbose => base.fg(if is_cursor {
            Color::White
        } else {
            Color::Gray
        }),
        _ => base.fg(Color::White),
    }
}

fn apply_horizontal_scroll(spans: Vec<Span<'static>>, mut skip_chars: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for span in spans {
        if skip_chars == 0 {
            out.push(span);
            continue;
        }
        let char_count = span.content.chars().count();
        if skip_chars >= char_count {
            skip_chars -= char_count;
        } else {
            let trimmed: String = span.content.chars().skip(skip_chars).collect();
            skip_chars = 0;
            out.push(Span::styled(trimmed, span.style));
        }
    }
    out
}

fn render_preview_pane(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let title = match state.preview_mode {
        PreviewMode::Hidden => return,
        PreviewMode::Instructions => " Help & Query Syntax (F7 | Ctrl-P toggle) ",
        PreviewMode::CurrentStreamContext => " Stream Context (F9 | Shift-↑/↓ scroll) ",
        PreviewMode::VerboseContext => " Verbose Context (F10 | Shift-↑/↓ scroll) ",
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(Span::styled(
            title,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    match state.preview_mode {
        PreviewMode::Hidden => {}
        PreviewMode::Instructions => {
            let lines = help_content_lines();
            let max_scroll = lines.len().saturating_sub(inner.height as usize);
            let scroll = state.preview_scroll.min(max_scroll) as u16;
            let p = Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0));
            frame.render_widget(p, inner);
        }
        PreviewMode::CurrentStreamContext | PreviewMode::VerboseContext => {
            let Some(target_id) = state.selected_entry_id() else {
                let p = Paragraph::new(Line::from(Span::styled(
                    "Select a log line to inspect surrounding context.",
                    Style::default().fg(Color::DarkGray),
                )));
                frame.render_widget(p, inner);
                return;
            };

            let stream_filter = if state.preview_mode == PreviewMode::CurrentStreamContext {
                Some(state.stream_mode)
            } else {
                None
            };

            let window =
                state
                    .active_store()
                    .context_window(target_id, state.context_radius, stream_filter);

            if window.is_empty() {
                let p = Paragraph::new(Line::from(Span::styled(
                    "No context available for selected entry.",
                    Style::default().fg(Color::DarkGray),
                )));
                frame.render_widget(p, inner);
                return;
            }

            let target_pos = window
                .iter()
                .position(|e| e.id == target_id)
                .unwrap_or(0);
            let lines: Vec<Line<'static>> = window
                .iter()
                .map(|entry| {
                    let is_target = entry.id == target_id;
                    format_log_line(entry, is_target, false, 1, 0)
                })
                .collect();

            let visible = inner.height as usize;
            let default_center = target_pos.saturating_sub(visible / 2);
            let max_scroll = lines.len().saturating_sub(visible);
            let scroll = if state.preview_scroll == 0 {
                default_center.min(max_scroll)
            } else {
                state.preview_scroll.min(max_scroll)
            } as u16;

            let p = Paragraph::new(lines).scroll((scroll, 0));
            frame.render_widget(p, inner);
        }
    }
}

fn render_toast(frame: &mut Frame<'_>, area: Rect, toast: &Toast) {
    let (prefix, color) = match toast.level {
        ToastLevel::Info => ("[INFO] ", Color::Cyan),
        ToastLevel::Success => ("[OK] ", Color::Green),
        ToastLevel::Warning => ("[WARN] ", Color::Yellow),
        ToastLevel::Error => ("[ERR] ", Color::Red),
    };
    let line = Line::from(vec![
        Span::styled(
            prefix,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(toast.message.clone(), Style::default().fg(color)),
    ]);
    let p = Paragraph::new(line);
    frame.render_widget(p, area);
}

fn render_query_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let prompt = "> ";
    let hint = " ? help | F5 device | F6 adb | Ctrl-P preview ";
    let query_display_width = UnicodeWidthStr::width(state.query.as_str());
    let prompt_width = prompt.len();
    let hint_width = hint.len();

    let mut spans = vec![
        Span::styled(
            prompt,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(state.query.clone(), Style::default().fg(Color::White)),
    ];

    let used = prompt_width + query_display_width;
    let total_width = area.width as usize;
    if total_width > used + hint_width + 2 {
        let pad = total_width - used - hint_width;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(hint, Style::default().fg(Color::DarkGray)));
    }

    let p = Paragraph::new(Line::from(spans));
    frame.render_widget(p, area);

    if state.active_modal == ActiveModal::None && area.width > prompt_width as u16 {
        let prefix_before_cursor: String = state.query.chars().take(state.query_cursor).collect();
        let cursor_offset = UnicodeWidthStr::width(prefix_before_cursor.as_str());
        let cursor_x = area
            .x
            .saturating_add((prompt_width + cursor_offset) as u16)
            .min(area.x + area.width.saturating_sub(1));
        frame.set_cursor_position((cursor_x, area.y));
    }
}

fn render_device_picker_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let popup = centered_rect(70, 60, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Select ADB Device (F5) ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    if state.devices.is_empty() {
        lines.push(Line::from(Span::styled(
            "No ADB devices found. Press 'r' to refresh or Esc to close.",
            Style::default().fg(Color::Yellow),
        )));
    } else {
        for (idx, dev) in state.devices.iter().enumerate() {
            let is_selected = idx == state.device_picker_index;
            let row_style = if is_selected {
                Style::default().bg(Color::DarkGray).fg(Color::White)
            } else {
                Style::default().fg(Color::White)
            };
            let state_color = match dev.state {
                DeviceState::Device => Color::Green,
                DeviceState::Offline | DeviceState::Unauthorized => Color::Red,
                _ => Color::Yellow,
            };
            let model = dev.model.as_deref().unwrap_or("-");
            let sdk = dev.sdk.as_deref().unwrap_or("-");
            let active_marker = if state.current_serial.as_deref() == Some(dev.serial.as_str()) {
                " [active]"
            } else {
                ""
            };

            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "> " } else { "  " },
                    row_style.fg(Color::Cyan).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<22} ", dev.serial),
                    row_style.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<12} ", dev.state.as_str()),
                    row_style.fg(state_color),
                ),
                Span::styled(format!("model:{model:<16} sdk:{sdk}"), row_style),
                Span::styled(active_marker, row_style.fg(Color::Green)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ navigate | Enter connect | r refresh | Esc close",
        Style::default().fg(Color::DarkGray),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_history_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let popup = centered_rect(70, 60, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " Query History (Ctrl-R) ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let entries = state.filtered_history_entries();
    let mut lines: Vec<Line<'static>> = vec![Line::from(vec![
        Span::styled(
            "Filter: ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            state.history_modal_filter.clone(),
            Style::default().fg(Color::White),
        ),
    ])];
    lines.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(Color::DarkGray),
    )));

    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "No matching queries in history.",
            Style::default().fg(Color::DarkGray),
        )));
    } else {
        let max_items = inner.height.saturating_sub(4) as usize;
        let start = state
            .history_modal_index
            .saturating_sub(max_items.saturating_sub(1));
        for (offset, item) in entries.iter().skip(start).take(max_items.max(1)).enumerate() {
            let idx = start + offset;
            let is_selected = idx == state.history_modal_index;
            let style = if is_selected {
                Style::default()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::White)
            };
            lines.push(Line::from(Span::styled(
                format!("{} {item}", if is_selected { ">" } else { " " }),
                style,
            )));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Type to filter | ↑/↓ navigate | Enter load | Esc close",
        Style::default().fg(Color::DarkGray),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_adb_command_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let popup = centered_rect(72, 30, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Magenta))
        .title(Span::styled(
            " ADB Shell Command (F6) ",
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let prompt = "adb shell> ";
    let lines = vec![
        Line::from(vec![
            Span::styled(
                prompt,
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                state.adb_cmd_input.clone(),
                Style::default().fg(Color::White),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Enter: run command | Ctrl-H: fetch command help | Esc: cancel",
            Style::default().fg(Color::DarkGray),
        )),
        Line::from(Span::styled(
            "Tip: output is searchable in the main view (F1-F4 returns to logcat). Try: Give me cat facts!",
            Style::default().fg(Color::DarkGray),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);

    if inner.width > prompt.len() as u16 {
        let prefix: String = state
            .adb_cmd_input
            .chars()
            .take(state.adb_cmd_cursor)
            .collect();
        let x = inner
            .x
            .saturating_add((prompt.len() + UnicodeWidthStr::width(prefix.as_str())) as u16)
            .min(inner.x + inner.width.saturating_sub(1));
        frame.set_cursor_position((x, inner.y));
    }
}

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState) {
    let popup = centered_rect(80, 80, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(
            " purr Keybindings & Query Syntax (? / Esc to close) ",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let lines = help_content_lines();
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let scroll = state.help_scroll.min(max_scroll) as u16;

    let p = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    frame.render_widget(p, inner);
}

fn help_content_lines() -> Vec<Line<'static>> {
    let heading = |text: &'static str| {
        Line::from(Span::styled(
            text,
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ))
    };
    let item = |key: &'static str, desc: &'static str| {
        Line::from(vec![
            Span::styled(
                format!("{key:<16}"),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(Color::White)),
        ])
    };

    vec![
        heading("Query Syntax"),
        item("term", "Fuzzy match (nucleo-matcher)"),
        item("'exact / \"...\"", "Exact substring / phrase match"),
        item("tag:Name", "Filter by logcat tag"),
        item("pid:1234", "Filter by process ID"),
        item("level:E|warn", "Filter by log level (V/D/I/W/E/F)"),
        item("!term", "Negate any clause (!tag:Noisy)"),
        item("/regex/", "Regular expression match"),
        Line::from(""),
        heading("Streams & Views"),
        item("F1 / F2 / F3", "Error / Warning / Info stream"),
        item("F4 / Alt-D", "Verbose stream / Toggle level:debug"),
        item("F5", "Device serial picker modal"),
        item("F6", "ADB shell command mode (Ctrl-H help)"),
        item("F7 / ?", "Keybindings & query syntax help"),
        item("F9 / F10", "Context preview (current / verbose)"),
        item("Ctrl-P", "Toggle preview pane"),
        Line::from(""),
        heading("Navigation, Filtering & Actions"),
        item("Ctrl-S / Ctrl-F", "Toggle scroll lock / Jump to line"),
        item("Ctrl-J / Ctrl-U", "Toggle sort / Toggle Unique Mode"),
        item("Ctrl-Alt-S / D", "Add tag / Toggle negated tag"),
        item("Ctrl-T / C-A-T", "Trim logs to timestamp / Untrim"),
        item("Ctrl-R", "Query history modal"),
        item("Alt-Shift-↑/↓", "Cycle query history inline"),
        item("Tab / Ctrl-Y", "Multi-select line / Copy to clipboard"),
        item("Ctrl-V / Ctrl-E", "Open in $EDITOR / Export filtered logs"),
        item("Ctrl-W", "Wipe device logcat & clear buffer"),
        item("Ctrl-\\", "Copy device info & capture bugreport"),
        item("Shift-↑/↓/←/→", "Scroll preview / Horizontal scroll"),
        item("Esc / Ctrl-C", "Close modal or quit"),
    ]
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);

    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vert[1])[1]
}
