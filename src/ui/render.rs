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

use std::time::Instant;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::engine::compute_match_spans;
use crate::model::{
    ConnectionState, DeviceState, LogEntry, LogLevel, PreviewMode, StreamMode, Toast, ToastLevel,
};
use crate::ui::ansi::{apply_highlight_spans, parse_ansi_line};
use crate::ui::state::{ActiveModal, AppState};
use crate::ui::theme::ThemePalette;

/// Renders a complete TUI frame from [`AppState`].
pub fn render_frame(frame: &mut Frame<'_>, state: &AppState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let palette = ThemePalette::for_theme(state.theme);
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
        render_header(frame, chunks[0], state, &palette);
    }

    render_body(frame, chunks[1], state, &palette);

    if let Some(toast) = active_toast {
        if toast_height > 0 {
            render_toast(frame, chunks[2], &toast, &palette);
        }
    }

    if footer_height > 0 {
        render_query_bar(frame, chunks[3], state, &palette);
    }

    match state.active_modal {
        ActiveModal::None => {}
        ActiveModal::DevicePicker => render_device_picker_modal(frame, area, state, &palette),
        ActiveModal::History => render_history_modal(frame, area, state, &palette),
        ActiveModal::AdbCommand => render_adb_command_modal(frame, area, state, &palette),
        ActiveModal::Help => render_help_modal(frame, area, state, &palette),
        ActiveModal::Stats => render_stats_modal(frame, area, state, &palette),
        ActiveModal::Presets => render_presets_modal(frame, area, state, &palette),
    }
}

fn effective_toast(state: &AppState) -> Option<Toast> {
    if let Some(ref err) = state.parsed_query.error {
        return Some(Toast::error(format!("Query error: {err}")));
    }
    state.toast.clone()
}

fn render_header(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let mut spans: Vec<Span<'static>> = Vec::new();

    match &state.connection {
        ConnectionState::Connected(serial) => {
            spans.push(Span::styled(
                " => ",
                Style::default()
                    .fg(palette.level_info)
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
                    .fg(palette.header_fg)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        ConnectionState::Reconnecting {
            serial, attempt, ..
        } => {
            spans.push(Span::styled(
                " != ",
                Style::default()
                    .fg(palette.level_error)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("{serial} (reconnecting #{attempt})"),
                Style::default().fg(palette.level_warn),
            ));
        }
        ConnectionState::Disconnected(msg) => {
            spans.push(Span::styled(
                " != ",
                Style::default()
                    .fg(palette.level_error)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                msg.clone(),
                Style::default().fg(palette.level_error),
            ));
        }
        ConnectionState::Connecting => {
            spans.push(Span::styled(
                " .. ",
                Style::default()
                    .fg(palette.level_warn)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                "Connecting",
                Style::default().fg(palette.level_warn),
            ));
        }
        ConnectionState::OfflineFile(name) => {
            spans.push(Span::styled(
                " [FILE] ",
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                name.clone(),
                Style::default().fg(palette.header_fg),
            ));
        }
    }

    let sep = || Span::styled(" | ", Style::default().fg(palette.text_muted));

    spans.push(sep());
    let stream_color = match state.stream_mode {
        StreamMode::Error => palette.level_error,
        StreamMode::Warning => palette.level_warn,
        StreamMode::Info => palette.level_info,
        StreamMode::Verbose => palette.accent,
        StreamMode::AdbCommand => palette.repeat_badge_fg,
    };
    spans.push(Span::styled(
        format!("STREAM:{}", state.stream_mode.label()),
        Style::default()
            .fg(stream_color)
            .add_modifier(Modifier::BOLD),
    ));

    spans.push(sep());
    spans.push(Span::styled(
        format!("SORT:{}", state.sort_mode.label()),
        Style::default().fg(palette.header_fg),
    ));

    spans.push(sep());
    let (lock_label, lock_color) = if state.scroll_lock {
        ("LOCK:ON", palette.level_warn)
    } else {
        ("LOCK:OFF", palette.text_muted)
    };
    spans.push(Span::styled(lock_label, Style::default().fg(lock_color)));

    spans.push(sep());
    let (uniq_label, uniq_color) = if state.unique_mode {
        ("UNIQ:ON", palette.repeat_badge_fg)
    } else {
        ("UNIQ:OFF", palette.text_muted)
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

    if state.line_wrap {
        spans.push(sep());
        spans.push(Span::styled("WRAP", Style::default().fg(palette.accent)));
    }

    if state.relative_time {
        spans.push(sep());
        spans.push(Span::styled("ΔT", Style::default().fg(palette.delta_fg)));
    }

    if state.trim_after_id.is_some() {
        spans.push(sep());
        let label = match &state.trim_timestamp {
            Some(ts) => format!("TRIM:{ts}"),
            None => "TRIM:ON".to_owned(),
        };
        spans.push(Span::styled(
            label,
            Style::default()
                .fg(palette.level_warn)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if let Some(ref pkg) = state.package_name {
        spans.push(sep());
        spans.push(Span::styled(
            format!("PKG:{pkg}"),
            Style::default().fg(palette.accent),
        ));
    }

    if !state.bookmarks.is_empty() {
        spans.push(sep());
        spans.push(Span::styled(
            format!("BM:{}", state.bookmarks.len()),
            Style::default()
                .fg(palette.bookmark_fg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    if !state.selected_ids.is_empty() {
        spans.push(sep());
        spans.push(Span::styled(
            format!("SEL:{}", state.selected_ids.len()),
            Style::default()
                .fg(palette.multiselect_fg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    spans.push(sep());
    spans.push(Span::styled(
        format!("{}/{}", state.filtered.len(), state.active_store().len()),
        Style::default()
            .fg(palette.header_fg)
            .add_modifier(Modifier::BOLD),
    ));

    let header = Paragraph::new(Line::from(spans))
        .style(Style::default().bg(palette.header_bg).fg(palette.header_fg));
    frame.render_widget(header, area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    if state.preview_mode == PreviewMode::Hidden || area.width < 24 || area.height < 6 {
        render_log_viewport(frame, area, state, palette);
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

    render_log_viewport(frame, panes[0], state, palette);
    render_preview_pane(frame, panes[1], state, palette);
}

fn render_log_viewport(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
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
        .border_style(Style::default().fg(palette.border))
        .title(Span::styled(title, Style::default().fg(palette.title)));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Record exact rendered viewport geometry for accurate scrolling (bug #7) & mouse clicks (bug #15).
    state.last_log_area.set(inner);
    state
        .last_log_viewport_height
        .set((inner.height as usize).max(1));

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
            Style::default().fg(palette.text_muted),
        )));
        frame.render_widget(p, inner);
        return;
    }

    let start = state
        .scroll_offset
        .min(state.filtered.len().saturating_sub(1));
    let end = (start + visible_rows).min(state.filtered.len());

    let mut prev_ts_ms: Option<i64> = if start > 0 {
        let prev_m = state.filtered[start - 1];
        store
            .get_by_index(prev_m.store_index)
            .or_else(|| store.get_by_id(prev_m.entry_id))
            .and_then(|e| e.timestamp_ms)
    } else {
        None
    };

    let has_query = !state.parsed_query.clauses.is_empty();
    let mut lines = Vec::with_capacity(end - start);

    for (rel_idx, matched) in state.filtered[start..end].iter().enumerate() {
        let abs_idx = start + rel_idx;
        let is_cursor = abs_idx == state.selected_index;
        let is_selected = state.selected_ids.contains(&matched.entry_id);
        let is_bookmarked = state.bookmarks.contains(&matched.entry_id);

        if let Some(entry) = store
            .get_by_index(matched.store_index)
            .or_else(|| store.get_by_id(matched.entry_id))
        {
            let repeat = if state.unique_mode {
                matched.repeat_count
            } else {
                1
            };
            let delta_str = if state.relative_time {
                let delta = match (prev_ts_ms, entry.timestamp_ms) {
                    (Some(prev), Some(curr)) => Some(format_time_delta(curr - prev)),
                    (None, Some(_)) => Some("+0ms".to_owned()),
                    _ => None,
                };
                if entry.timestamp_ms.is_some() {
                    prev_ts_ms = entry.timestamp_ms;
                }
                delta
            } else {
                None
            };

            let match_spans = if has_query {
                compute_match_spans(entry, &state.parsed_query)
            } else {
                Vec::new()
            };

            let h_scroll = if state.line_wrap {
                0
            } else {
                state.horizontal_scroll
            };

            let line = format_log_line(
                entry,
                is_cursor,
                is_selected,
                is_bookmarked,
                repeat,
                delta_str.as_deref(),
                &match_spans,
                h_scroll,
                palette,
            );
            lines.push(line);
        }
    }

    let mut paragraph = Paragraph::new(lines);
    if state.line_wrap {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    frame.render_widget(paragraph, inner);
}

#[allow(clippy::too_many_arguments)]
fn format_log_line(
    entry: &LogEntry,
    is_cursor: bool,
    is_selected: bool,
    is_bookmarked: bool,
    repeat_count: u32,
    delta_str: Option<&str>,
    match_spans: &[(usize, usize)],
    h_scroll: usize,
    palette: &ThemePalette,
) -> Line<'static> {
    let row_bg = if is_cursor {
        Style::default().bg(palette.cursor_bg)
    } else {
        Style::default()
    };

    let mut spans: Vec<Span<'static>> = Vec::new();

    // Pinned gutter: cursor, multi-select, bookmark
    spans.push(Span::styled(
        if is_cursor { ">" } else { " " },
        row_bg.fg(palette.accent).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        if is_selected { "*" } else { " " },
        row_bg
            .fg(palette.multiselect_fg)
            .add_modifier(Modifier::BOLD),
    ));
    if is_bookmarked {
        spans.push(Span::styled(
            "B",
            row_bg.fg(palette.bookmark_fg).add_modifier(Modifier::BOLD),
        ));
    }

    // Unique repeat count badge
    if repeat_count > 1 {
        spans.push(Span::styled(
            format!("[×{repeat_count}] "),
            row_bg
                .fg(palette.repeat_badge_fg)
                .add_modifier(Modifier::BOLD),
        ));
    }

    // Relative time-delta column (Alt-T)
    if let Some(delta) = delta_str {
        spans.push(Span::styled(
            format!("{delta:>8} "),
            row_bg.fg(palette.delta_fg),
        ));
    }

    let muted_fg = if is_cursor {
        palette.text_primary
    } else {
        palette.text_muted
    };

    // Structured logcat line vs raw unstructured line
    if entry.timestamp.is_some() || !entry.tag.is_empty() || entry.level != LogLevel::Unknown {
        if let Some(ref ts) = entry.timestamp {
            spans.push(Span::styled(format!("{ts} "), row_bg.fg(muted_fg)));
        }

        if let (Some(pid), Some(tid)) = (entry.pid, entry.tid) {
            spans.push(Span::styled(
                format!("{pid:>5} {tid:>5} "),
                row_bg.fg(muted_fg),
            ));
        } else if let Some(pid) = entry.pid {
            spans.push(Span::styled(format!("{pid:>5} "), row_bg.fg(muted_fg)));
        }

        // Level badge (pinned)
        let level_style = palette.level_badge_style(entry.level, is_cursor);
        spans.push(Span::styled(
            format!(" {} ", entry.level.as_char()),
            level_style,
        ));
        spans.push(Span::styled(" ", row_bg));

        if entry.is_continuation {
            spans.push(Span::styled("↳ ", row_bg.fg(muted_fg)));
        } else if !entry.tag.is_empty() {
            spans.push(Span::styled(
                format!("{}: ", entry.tag),
                row_bg.fg(palette.tag_fg).add_modifier(if is_cursor {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ));
        }

        // Message body: ANSI-parsed, search-highlighted, and horizontally scrolled (bug #12: gutter stays pinned!)
        let msg_base = palette.message_base_style(entry.level, is_cursor);
        let mut msg_spans = parse_ansi_line(&entry.message, msg_base);
        if !match_spans.is_empty() {
            msg_spans = apply_highlight_spans(
                msg_spans,
                match_spans,
                palette.match_highlight_style(),
            );
        }
        if h_scroll > 0 {
            msg_spans = apply_horizontal_scroll(msg_spans, h_scroll);
        }
        spans.extend(msg_spans);
    } else {
        let base = if is_cursor {
            row_bg.fg(palette.text_primary)
        } else {
            Style::default().fg(palette.text_primary)
        };
        let mut raw_spans = parse_ansi_line(&entry.raw, base);
        if !match_spans.is_empty() {
            raw_spans = apply_highlight_spans(
                raw_spans,
                match_spans,
                palette.match_highlight_style(),
            );
        }
        if h_scroll > 0 {
            raw_spans = apply_horizontal_scroll(raw_spans, h_scroll);
        }
        spans.extend(raw_spans);
    }

    Line::from(spans).style(row_bg)
}

/// Formats a millisecond delta into a compact human-readable string (`+12ms`, `+1.4s`, `+2m05s`).
pub fn format_time_delta(delta_ms: i64) -> String {
    let sign = if delta_ms < 0 { "-" } else { "+" };
    let abs = delta_ms.unsigned_abs();
    if abs < 1_000 {
        format!("{sign}{abs}ms")
    } else if abs < 60_000 {
        format!("{sign}{:.1}s", abs as f64 / 1_000.0)
    } else {
        let total_secs = abs / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        format!("{sign}{mins}m{secs:02}s")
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

fn render_preview_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let title = match state.preview_mode {
        PreviewMode::Hidden => return,
        PreviewMode::Instructions => " Help & Query Syntax (F7 | Ctrl-P toggle) ",
        PreviewMode::CurrentStreamContext => " Stream Context (F9 | Shift-↑/↓ scroll) ",
        PreviewMode::VerboseContext => " Verbose Context (F10 | Shift-↑/↓ scroll) ",
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.border))
        .title(Span::styled(
            title,
            Style::default()
                .fg(palette.title)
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
            let lines = help_content_lines(palette);
            let max_scroll = lines.len().saturating_sub(inner.height as usize);
            let scroll = state.preview_scroll_offset.unwrap_or(0).min(max_scroll);
            state.last_preview_scroll.set(scroll);
            let p = Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .scroll((scroll as u16, 0));
            frame.render_widget(p, inner);
        }
        PreviewMode::CurrentStreamContext | PreviewMode::VerboseContext => {
            let Some(target_id) = state.selected_entry_id() else {
                let p = Paragraph::new(Line::from(Span::styled(
                    "Select a log line to inspect surrounding context.",
                    Style::default().fg(palette.text_muted),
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
                    Style::default().fg(palette.text_muted),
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
                    let is_bm = state.bookmarks.contains(&entry.id);
                    format_log_line(entry, is_target, false, is_bm, 1, None, &[], 0, palette)
                })
                .collect();

            let visible = inner.height as usize;
            let default_center = target_pos.saturating_sub(visible / 2);
            let max_scroll = lines.len().saturating_sub(visible);
            // Bug #2: explicit Option<usize> scroll offset; None auto-centers on target_pos.
            let scroll = match state.preview_scroll_offset {
                None => default_center.min(max_scroll),
                Some(explicit) => explicit.min(max_scroll),
            };
            state.last_preview_scroll.set(scroll);

            let p = Paragraph::new(lines).scroll((scroll as u16, 0));
            frame.render_widget(p, inner);
        }
    }
}

fn render_toast(frame: &mut Frame<'_>, area: Rect, toast: &Toast, palette: &ThemePalette) {
    let (prefix, color) = match toast.level {
        ToastLevel::Info => ("[INFO] ", palette.toast_info),
        ToastLevel::Success => ("[OK] ", palette.toast_success),
        ToastLevel::Warning => ("[WARN] ", palette.toast_warn),
        ToastLevel::Error => ("[ERR] ", palette.toast_error),
    };
    let line = Line::from(vec![
        Span::styled(
            prefix,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(toast.message.clone(), Style::default().fg(color)),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn render_query_bar(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let prompt = "> ";
    let hint = " ? help | F5 dev | F8 stats | Alt-P presets ";
    let prompt_width = prompt.len();
    let total_width = area.width as usize;
    let avail_for_query = total_width.saturating_sub(prompt_width).max(1);

    // Bug #14: horizontally scroll the query bar around `state.query_cursor` when query > width.
    let (visible_query, cursor_col) =
        slice_query_window(&state.query, state.query_cursor, avail_for_query);
    let visible_width = UnicodeWidthStr::width(visible_query.as_str());

    let mut spans = vec![
        Span::styled(
            prompt,
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(visible_query, Style::default().fg(palette.text_primary)),
    ];

    let used = prompt_width + visible_width;
    let hint_width = hint.len();
    if total_width > used + hint_width + 2 {
        let pad = total_width - used - hint_width;
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(hint, Style::default().fg(palette.text_muted)));
    }

    frame.render_widget(Paragraph::new(Line::from(spans)), area);

    if state.active_modal == ActiveModal::None && area.width > prompt_width as u16 {
        let cursor_x = area
            .x
            .saturating_add((prompt_width + cursor_col) as u16)
            .min(area.x + area.width.saturating_sub(1));
        frame.set_cursor_position((cursor_x, area.y));
    }
}

/// Computes the horizontally scrolled slice of `query` visible inside `max_cols` columns,
/// returning `(visible_slice, cursor_column_offset)`.
pub fn slice_query_window(query: &str, cursor_char_idx: usize, max_cols: usize) -> (String, usize) {
    let chars: Vec<char> = query.chars().collect();
    let cursor = cursor_char_idx.min(chars.len());
    let total_cols: usize = chars.iter().map(|c| c.width().unwrap_or(1)).sum();
    if total_cols < max_cols {
        let cursor_cols: usize = chars[..cursor].iter().map(|c| c.width().unwrap_or(1)).sum();
        return (query.to_owned(), cursor_cols);
    }

    // Keep cursor visible near the right edge of the window with 1-cell margin.
    let target_budget = max_cols.saturating_sub(1).max(1);
    let mut start = cursor;
    let mut cols_before = 0usize;
    while start > 0 {
        let w = chars[start - 1].width().unwrap_or(1);
        if cols_before + w > target_budget {
            break;
        }
        cols_before += w;
        start -= 1;
    }

    let mut visible = String::new();
    let mut used = 0usize;
    for &c in &chars[start..] {
        let w = c.width().unwrap_or(1);
        if used + w > max_cols {
            break;
        }
        visible.push(c);
        used += w;
    }

    (visible, cols_before)
}

fn render_device_picker_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(70, 60, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(Span::styled(
            " Select ADB Device (F5) ",
            Style::default()
                .fg(palette.title)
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
            Style::default().fg(palette.level_warn),
        )));
    } else {
        for (idx, dev) in state.devices.iter().enumerate() {
            let is_selected = idx == state.device_picker_index;
            let row_style = if is_selected {
                Style::default()
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let state_color = match dev.state {
                DeviceState::Device => palette.level_info,
                DeviceState::Offline | DeviceState::Unauthorized => palette.level_error,
                _ => palette.level_warn,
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
                    row_style.fg(palette.accent).add_modifier(Modifier::BOLD),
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
                Span::styled(active_marker, row_style.fg(palette.level_info)),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ navigate | Enter connect | r refresh | Esc close",
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_history_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(70, 60, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(Span::styled(
            " Query History (Ctrl-R) ",
            Style::default()
                .fg(palette.title)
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
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            state.history_modal_filter.clone(),
            Style::default().fg(palette.text_primary),
        ),
    ])];
    lines.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(palette.border),
    )));

    if entries.is_empty() {
        lines.push(Line::from(Span::styled(
            "No matching queries in history.",
            Style::default().fg(palette.text_muted),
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
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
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
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_adb_command_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(72, 30, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.repeat_badge_fg))
        .title(Span::styled(
            " ADB Shell Command (F6) ",
            Style::default()
                .fg(palette.repeat_badge_fg)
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
                    .fg(palette.repeat_badge_fg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                state.adb_cmd_input.clone(),
                Style::default().fg(palette.text_primary),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Enter: run command | Ctrl-H: fetch command help | Esc: cancel",
            Style::default().fg(palette.text_muted),
        )),
        Line::from(Span::styled(
            "Tip: output is searchable in the main view (F1-F4 returns to logcat). Try: Give me cat facts!",
            Style::default().fg(palette.text_muted),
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

fn render_stats_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(76, 75, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(Span::styled(
            " Live Stats & Noisy-Tag Inspector (F8) ",
            Style::default()
                .fg(palette.title)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let stats = state.active_store().stats(15);
    let pct = if stats.max_lines > 0 {
        (stats.total as f64 / stats.max_lines as f64) * 100.0
    } else {
        0.0
    };
    let rate = state.rolling_lines_per_sec(Instant::now());

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Buffer: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("{}/{} ({pct:.1}%)", stats.total, stats.max_lines),
                Style::default()
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  |  Rate: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("{rate:.1} lines/s"),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  |  Unique: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("{}", stats.unique_templates),
                Style::default()
                    .fg(palette.repeat_badge_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("Levels: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("F:{} ", stats.level_counts[LogLevel::Fatal.index()]),
                Style::default()
                    .fg(palette.level_error)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("E:{} ", stats.level_counts[LogLevel::Error.index()]),
                Style::default()
                    .fg(palette.level_error)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("W:{} ", stats.level_counts[LogLevel::Warning.index()]),
                Style::default()
                    .fg(palette.level_warn)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("I:{} ", stats.level_counts[LogLevel::Info.index()]),
                Style::default().fg(palette.level_info),
            ),
            Span::styled(
                format!("D:{} ", stats.level_counts[LogLevel::Debug.index()]),
                Style::default().fg(palette.level_debug),
            ),
            Span::styled(
                format!("V:{}", stats.level_counts[LogLevel::Verbose.index()]),
                Style::default().fg(palette.level_verbose),
            ),
        ]),
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(palette.border),
        )),
        Line::from(Span::styled(
            "Top Noisy Tags:",
            Style::default()
                .fg(palette.title)
                .add_modifier(Modifier::BOLD),
        )),
    ];

    let tags = if state.stats_top_tags.is_empty() {
        &stats.top_tags
    } else {
        &state.stats_top_tags
    };

    if tags.is_empty() {
        lines.push(Line::from(Span::styled(
            "No tagged log lines captured yet.",
            Style::default().fg(palette.text_muted),
        )));
    } else {
        let max_items = inner.height.saturating_sub(6) as usize;
        for (idx, stat) in tags.iter().take(max_items.max(1)).enumerate() {
            let is_selected = idx == state.stats_modal_index;
            let style = if is_selected {
                Style::default()
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let share = if stats.total > 0 {
                (stat.count as f64 / stats.total as f64) * 100.0
            } else {
                0.0
            };
            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "> " } else { "  " },
                    style.fg(palette.accent),
                ),
                Span::styled(format!("{:<28} ", stat.tag), style.fg(palette.tag_fg)),
                Span::styled(format!("{:>7} ({share:>5.1}%)", stat.count), style),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ select tag | Enter +tag:name | ! or d !tag:name | Esc close",
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_presets_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(76, 65, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(Span::styled(
            " Filter Presets (Alt-P) ",
            Style::default()
                .fg(palette.title)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = Vec::new();
    if state.presets.is_empty() {
        lines.push(Line::from(Span::styled(
            "No presets configured.",
            Style::default().fg(palette.text_muted),
        )));
    } else {
        for (idx, preset) in state.presets.iter().enumerate() {
            let is_selected = idx == state.presets_modal_index;
            let row_style = if is_selected {
                Style::default()
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let stream_label = preset.stream.as_deref().unwrap_or("keep");
            let desc = preset.description.as_deref().unwrap_or("");
            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "> " } else { "  " },
                    row_style.fg(palette.accent),
                ),
                Span::styled(
                    format!("{:<14} ", preset.name),
                    row_style.fg(palette.level_warn),
                ),
                Span::styled(
                    format!("[{stream_label:<7}] "),
                    row_style.fg(palette.accent),
                ),
                Span::styled(desc.to_owned(), row_style),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ navigate | Enter apply preset | Esc close",
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_help_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(80, 82, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(palette.accent))
        .title(Span::styled(
            " purr Keybindings & Query Syntax (? / Esc to close) ",
            Style::default()
                .fg(palette.title)
                .add_modifier(Modifier::BOLD),
        ));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let lines = help_content_lines(palette);
    let max_scroll = lines.len().saturating_sub(inner.height as usize);
    let scroll = state.help_scroll.min(max_scroll) as u16;

    let p = Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0));
    frame.render_widget(p, inner);
}

fn help_content_lines(palette: &ThemePalette) -> Vec<Line<'static>> {
    let title_color = palette.title;
    let key_color = palette.level_warn;
    let text_color = palette.text_primary;

    let heading = move |text: &'static str| {
        Line::from(Span::styled(
            text,
            Style::default()
                .fg(title_color)
                .add_modifier(Modifier::BOLD),
        ))
    };
    let item = move |key: &'static str, desc: &'static str| {
        Line::from(vec![
            Span::styled(
                format!("{key:<16}"),
                Style::default().fg(key_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(text_color)),
        ])
    };

    vec![
        heading("Query Syntax"),
        item("term", "Fuzzy match (nucleo-matcher)"),
        item("'exact / \"...\"", "Exact substring / phrase match"),
        item("tag:Name", "Filter by logcat tag"),
        item("pid:1234", "Filter by process ID (also tid:5678)"),
        item("level:E | >=W", "Filter by log level (V/D/I/W/E/F)"),
        item("!term", "Negate any clause (!tag:Noisy)"),
        item("/regex/i", "Regular expression match"),
        Line::from(""),
        heading("Streams, Modals & Views"),
        item("F1 / F2 / F3", "Error / Warning / Info stream"),
        item("F4 / Alt-D", "Verbose stream / Toggle level:debug"),
        item("F5", "Device serial picker modal"),
        item("F6", "ADB shell command mode (Ctrl-H help)"),
        item("F7 / ?", "Keybindings & query syntax help"),
        item("F8", "Live Stats & Noisy-Tag Inspector"),
        item("F9 / F10", "Context preview (current / verbose)"),
        item("Ctrl-P / Alt-P", "Toggle preview pane / Filter Presets"),
        Line::from(""),
        heading("Navigation, Bookmarks & Display"),
        item("Ctrl-S / Ctrl-F", "Toggle scroll lock / Jump to line"),
        item("Ctrl-J / Ctrl-U", "Toggle sort / Toggle Unique Mode"),
        item("Ctrl-B", "Toggle bookmark on current line"),
        item("Alt-[ / Alt-]", "Previous / Next bookmarked line"),
        item("Alt-E / A-S-E", "Next / Previous Error or Fatal line"),
        item("Alt-W / Alt-T", "Toggle line wrap / Relative time ΔT"),
        item("Alt-C / Alt-M", "Cycle color theme / Toggle mouse"),
        item("Shift-↑/↓/←/→", "Scroll preview / Horizontal scroll"),
        Line::from(""),
        heading("Filtering, History & Actions"),
        item("Ctrl-Alt-S / D", "Add tag / Toggle negated tag"),
        item("Ctrl-T / C-A-T", "Trim logs to timestamp / Untrim"),
        item("Ctrl-R", "Query history modal"),
        item("Alt-Shift-↑/↓", "Cycle query history inline"),
        item("Tab / Ctrl-Y", "Multi-select line / Copy to clipboard"),
        item("Ctrl-V", "Open in $EDITOR (at cursor line)"),
        item("Ctrl-E / C-A-E", "Export logs / Export JSONL"),
        item("Ctrl-W", "Wipe device logcat & clear buffer"),
        item("Ctrl-\\", "Copy device info & capture bugreport"),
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
