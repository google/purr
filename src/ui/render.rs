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

//! Modern, calm, high-density `ratatui` renderer for `purr`:
//! - Full-width aligned log viewport with `pidcat`-style hash-colored fixed-width tags
//! - Crisp colored level pills (`E`/`F`/`W`/`I`/`D`/`V`), compact `HH:MM:SS.mmm` timestamps,
//!   and structured `│ ` multiline stack-trace indentation
//! - Full-width bottom context preview (`F9`/`F10`) with `BorderType::Rounded` and `Scrollbar`
//! - Calm 1-line top bar with segmented level tabs & active-only mode pills
//! - Styled search bar with placeholder + inline toast, plus dedicated 1-line key-hint footer
//! - Rounded, padded modals (`F5`, `F6`, `F8` Stats with proportion bars, `Ctrl-R`, `Alt-P`, `?`/`F7` 2-col Help)

use std::time::Instant;

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, Padding, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use ratatui::Frame;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::engine::compute_match_spans;
use crate::model::{
    strip_ansi_single_line, ConnectionState, DeviceState, LogEntry, LogLevel, PreviewMode,
    SortMode, StreamMode, Toast, ToastLevel,
};
use crate::ui::ansi::{apply_highlight_spans, parse_ansi_line, remap_match_spans_for_display};
use crate::ui::state::{ActiveModal, AppState};
use crate::ui::theme::ThemePalette;

const TAG_COL_WIDTH: usize = 20;
const STATS_TAG_WIDTH: usize = 26;
const BRAILLE_SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Renders a complete TUI frame from [`AppState`].
pub fn render_frame(frame: &mut Frame<'_>, state: &AppState) {
    let area = frame.area();
    if area.width == 0 || area.height == 0 {
        return;
    }

    let palette = ThemePalette::for_theme(state.theme);
    let header_height = if area.height >= 3 { 1 } else { 0 };
    let search_height = if area.height >= 2 { 1 } else { 0 };
    let footer_height = if area.height >= 5 { 1 } else { 0 };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(header_height),
            Constraint::Min(1),
            Constraint::Length(search_height),
            Constraint::Length(footer_height),
        ])
        .split(area);

    if header_height > 0 {
        render_top_bar(frame, chunks[0], state, &palette);
    }

    render_body(frame, chunks[1], state, &palette);

    if search_height > 0 {
        render_search_bar(frame, chunks[2], state, &palette);
    }

    if footer_height > 0 {
        render_footer_hints(frame, chunks[3], &palette);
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
    if let Some(ref toast) = state.toast {
        return Some(toast.clone());
    }
    if let Some(ref err) = state.parsed_query.error {
        return Some(Toast::error(format!("Query error: {err}")));
    }
    None
}

fn render_top_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let bg = Style::default().bg(palette.surface_bg);
    let mut left: Vec<Span<'static>> = Vec::new();

    // Connection dot + device serial / offline file badge (all strings sanitized)
    match &state.connection {
        ConnectionState::Connected(serial) => {
            left.push(Span::styled(" ● ", bg.fg(palette.level_info)));
            left.push(Span::styled(
                strip_ansi_single_line(serial),
                bg.fg(palette.header_fg).add_modifier(Modifier::BOLD),
            ));
        }
        ConnectionState::Reconnecting {
            serial,
            attempt,
            last_error,
        } => {
            left.push(Span::styled(" ● ", bg.fg(palette.level_warn)));
            let clean_serial = strip_ansi_single_line(serial);
            let label = match last_error {
                Some(err) if !err.is_empty() => format!(
                    "{clean_serial} (retry #{attempt}: {})",
                    truncate_with_ellipsis(&strip_ansi_single_line(err), 24)
                ),
                _ => format!("{clean_serial} (retry #{attempt})"),
            };
            left.push(Span::styled(label, bg.fg(palette.level_warn)));
        }
        ConnectionState::Disconnected(msg) => {
            left.push(Span::styled(" ● ", bg.fg(palette.level_error)));
            left.push(Span::styled(
                strip_ansi_single_line(msg),
                bg.fg(palette.level_error),
            ));
        }
        ConnectionState::Connecting => {
            left.push(Span::styled(" ● ", bg.fg(palette.level_warn)));
            left.push(Span::styled("Connecting", bg.fg(palette.level_warn)));
        }
        ConnectionState::OfflineFile(name) => {
            left.push(Span::styled(
                " [FILE] ",
                bg.fg(palette.accent).add_modifier(Modifier::BOLD),
            ));
            left.push(Span::styled(
                strip_ansi_single_line(name),
                bg.fg(palette.header_fg).add_modifier(Modifier::BOLD),
            ));
        }
    }

    left.push(Span::styled("  ", bg));

    // Segmented level tabs (only active tab highlighted)
    if state.stream_mode == StreamMode::AdbCommand {
        left.push(Span::styled(
            " F6 ADB ",
            Style::default()
                .bg(palette.repeat_badge_fg)
                .fg(palette.tab_active_fg)
                .add_modifier(Modifier::BOLD),
        ));
    } else {
        let tabs = [
            (StreamMode::Error, "F1 Err"),
            (StreamMode::Warning, "F2 Warn"),
            (StreamMode::Info, "F3 Info"),
            (StreamMode::Verbose, "F4 Verb"),
        ];
        for (mode, label) in tabs {
            if state.stream_mode == mode {
                left.push(Span::styled(
                    format!(" {label} "),
                    Style::default()
                        .bg(palette.tab_active_bg)
                        .fg(palette.tab_active_fg)
                        .add_modifier(Modifier::BOLD),
                ));
            } else {
                left.push(Span::styled(
                    format!(" {label} "),
                    bg.fg(palette.text_muted),
                ));
            }
        }
    }

    // Compact colored pills ONLY for active modes (zero KEY:OFF clutter!)
    let mut push_pill = |text: String, fg: ratatui::style::Color| {
        left.push(Span::styled(" ", bg));
        left.push(Span::styled(
            format!(" {text} "),
            Style::default()
                .bg(palette.pill_bg)
                .fg(fg)
                .add_modifier(Modifier::BOLD),
        ));
    };

    if state.unique_mode {
        push_pill("UNIQUE".to_owned(), palette.repeat_badge_fg);
    }
    if state.sort_mode == SortMode::Relevance {
        push_pill("RELEVANCE".to_owned(), palette.accent);
    }
    if state.scroll_lock {
        push_pill("LOCK".to_owned(), palette.level_warn);
    }
    if state.line_wrap {
        push_pill("WRAP".to_owned(), palette.accent);
    }
    if state.relative_time {
        push_pill("ΔT".to_owned(), palette.delta_fg);
    }
    if state.trim_after_id.is_some() {
        push_pill("TRIM".to_owned(), palette.level_warn);
    }
    if let Some(ref pkg) = state.package_name {
        push_pill(
            format!("PKG:{}", strip_ansi_single_line(pkg)),
            palette.accent,
        );
    }
    if !state.bookmarks.is_empty() {
        push_pill(format!("BM:{}", state.bookmarks.len()), palette.bookmark_fg);
    }
    if !state.selected_ids.is_empty() {
        push_pill(
            format!("SEL:{}", state.selected_ids.len()),
            palette.multiselect_fg,
        );
    }
    if state.mouse_enabled {
        push_pill("MOUSE".to_owned(), palette.text_secondary);
    }

    // Right-aligned matched/total count + live ingestion rate
    let rate = state.rolling_lines_per_sec(Instant::now());
    let right_text = if rate >= 1.0 && !state.is_offline {
        format!(
            " {} / {} · {:.0}/s ",
            state.filtered.len(),
            state.active_store().len(),
            rate
        )
    } else {
        format!(
            " {} / {} ",
            state.filtered.len(),
            state.active_store().len()
        )
    };

    let left_width: usize = left.iter().map(|s| s.content.width()).sum();
    let right_width = right_text.width();
    let total_width = area.width as usize;

    if total_width > left_width + right_width {
        let pad = total_width - left_width - right_width;
        left.push(Span::styled(" ".repeat(pad), bg));
        left.push(Span::styled(
            right_text,
            bg.fg(palette.text_secondary).add_modifier(Modifier::BOLD),
        ));
    }

    frame.render_widget(Paragraph::new(Line::from(left)).style(bg), area);
}

fn render_body(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let show_preview = matches!(
        state.preview_mode,
        PreviewMode::CurrentStreamContext | PreviewMode::VerboseContext
    ) && area.height >= 10;

    if !show_preview {
        render_log_viewport(frame, area, state, palette);
        return;
    }

    // Full-width bottom split (60% logs / 40% context preview) so full messages stay readable!
    let panes = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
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
    if area.width == 0 || area.height == 0 {
        return;
    }

    // 1-line muted column header + log rows below it
    let header_rows = if area.height >= 3 { 1 } else { 0 };
    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_rows), Constraint::Min(1)])
        .split(area);

    if header_rows > 0 {
        render_column_header(frame, vchunks[0], state, palette);
    }

    let list_area = vchunks[1];
    // Reserve 1 right-edge column for Scrollbar when wide enough
    let has_scrollbar = list_area.width >= 20 && state.filtered.len() > list_area.height as usize;
    let content_area = if has_scrollbar {
        Rect {
            width: list_area.width.saturating_sub(1),
            ..list_area
        }
    } else {
        list_area
    };

    // Record exact rendered log-rows geometry for scrolling (bug #7) & mouse clicks (bug #15).
    state.last_log_area.set(content_area);
    state
        .last_log_viewport_height
        .set((content_area.height as usize).max(1));

    if content_area.width == 0 || content_area.height == 0 {
        return;
    }

    let store = state.active_store();
    let visible_rows = content_area.height as usize;

    if state.filtered.is_empty() {
        let empty_line = if store.is_empty() {
            let spin = BRAILLE_SPINNER[state.spinner_tick % BRAILLE_SPINNER.len()];
            let msg = if state.adb_cmd_running {
                match &state.adb_cmd_last {
                    Some(cmd) => format!(
                        " {spin} Running `adb shell {}`…",
                        strip_ansi_single_line(cmd)
                    ),
                    None => format!(" {spin} Running ADB command…"),
                }
            } else if let Some(ref serial) = state.current_serial {
                format!(
                    " {spin} Waiting for logs from {}…",
                    strip_ansi_single_line(serial)
                )
            } else {
                format!(" {spin} Waiting for logs…")
            };
            Line::from(Span::styled(msg, Style::default().fg(palette.accent)))
        } else {
            Line::from(Span::styled(
                "  No log lines match the current filter.",
                Style::default().fg(palette.text_muted),
            ))
        };
        frame.render_widget(
            Paragraph::new(empty_line).style(Style::default().bg(palette.panel_bg)),
            content_area,
        );
        return;
    }

    let (render_start, render_end) = if state.line_wrap {
        compute_wrapped_window(state, store, content_area.width as usize, visible_rows)
    } else {
        // Clamp start directly around selected_index & actual visible_rows so cursor is
        // guaranteed visible on the very first frame after F9/F10/Ctrl-P/resize.
        let max_start = state.filtered.len().saturating_sub(visible_rows);
        let mut clamped = state.scroll_offset.min(max_start);
        if state.selected_index < clamped {
            clamped = state.selected_index;
        } else if state.selected_index >= clamped + visible_rows {
            clamped = (state.selected_index + 1).saturating_sub(visible_rows);
        }
        clamped = clamped.min(max_start);
        (clamped, (clamped + visible_rows).min(state.filtered.len()))
    };
    let any_bookmarks = state.stream_mode != StreamMode::AdbCommand && !state.bookmarks.is_empty();
    let show_unique_col = state.unique_mode && state.stream_mode != StreamMode::AdbCommand;

    let mut prev_ts_ms: Option<i64> = if render_start > 0 {
        let prev_m = state.filtered[render_start - 1];
        store
            .get_by_index(prev_m.store_index)
            .or_else(|| store.get_by_id(prev_m.entry_id))
            .and_then(|e| e.timestamp_ms)
    } else {
        None
    };

    let has_query = !state.parsed_query.clauses.is_empty();
    let row_width = content_area.width as usize;
    let mut lines = Vec::with_capacity(render_end.saturating_sub(render_start));

    for (rel_idx, matched) in state.filtered[render_start..render_end].iter().enumerate() {
        let abs_idx = render_start + rel_idx;
        let is_cursor = abs_idx == state.selected_index;
        let is_selected = state.selected_ids.contains(&matched.entry_id);
        let is_bookmarked = any_bookmarks && state.bookmarks.contains(&matched.entry_id);

        if let Some(entry) = store
            .get_by_index(matched.store_index)
            .or_else(|| store.get_by_id(matched.entry_id))
        {
            let repeat = if show_unique_col {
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
                any_bookmarks,
                show_unique_col,
                repeat,
                delta_str.as_deref(),
                &match_spans,
                h_scroll,
                false,
                if state.line_wrap {
                    None
                } else {
                    Some(row_width)
                },
                palette,
            );
            lines.push(line);
        }
    }

    let mut paragraph = Paragraph::new(lines).style(Style::default().bg(palette.panel_bg));
    if state.line_wrap {
        paragraph = paragraph.wrap(Wrap { trim: false });
    }
    frame.render_widget(paragraph, content_area);

    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(state.filtered.len()).position(state.selected_index);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .thumb_symbol("┃")
            .track_style(Style::default().fg(palette.border))
            .thumb_style(Style::default().fg(palette.accent));
        frame.render_stateful_widget(scrollbar, list_area, &mut sb_state);
    }
}

/// Computes a `(start, end)` entry range for `Alt-W` wrapped mode that guarantees
/// `state.selected_index` is visible inside `visible_rows` visual lines.
fn compute_wrapped_window(
    state: &AppState,
    store: &crate::engine::LogStore,
    width: usize,
    visible_rows: usize,
) -> (usize, usize) {
    let total = state.filtered.len();
    if total == 0 || width == 0 || visible_rows == 0 {
        return (0, 0);
    }
    let cursor = state.selected_index.min(total - 1);
    let prefix_cols = 2
        + usize::from(!state.bookmarks.is_empty())
        + if state.unique_mode && state.stream_mode != StreamMode::AdbCommand {
            8
        } else {
            0
        }
        + if state.relative_time { 9 } else { 0 }
        + 46;

    let visual_height = |idx: usize| -> usize {
        let m = state.filtered[idx];
        let text_w = store
            .get_by_index(m.store_index)
            .or_else(|| store.get_by_id(m.entry_id))
            .map(|e| {
                let body = if e.timestamp.is_some() || !e.tag.is_empty() {
                    e.message.width() + prefix_cols
                } else {
                    e.raw.width() + 2
                };
                body
            })
            .unwrap_or(1);
        text_w.max(1).div_ceil(width).max(1)
    };

    // Walk backward from `cursor` to fill `visible_rows`, ensuring `cursor` stays on-screen.
    let mut used = visual_height(cursor);
    let mut start = cursor;
    while start > 0 && used < visible_rows {
        let h = visual_height(start - 1);
        if used + h > visible_rows {
            break;
        }
        used += h;
        start -= 1;
    }

    // Fill any remaining space below `cursor`.
    let mut end = cursor + 1;
    while end < total && used < visible_rows {
        let h = visual_height(end);
        used += h;
        end += 1;
    }

    (start, end)
}

fn render_column_header(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let style = Style::default()
        .bg(palette.panel_bg)
        .fg(palette.text_muted)
        .add_modifier(Modifier::BOLD);

    let text = if state.stream_mode == StreamMode::AdbCommand {
        match &state.adb_cmd_last {
            Some(cmd) if state.adb_cmd_running => format!(
                "   ADB SHELL OUTPUT — {} (running…)",
                strip_ansi_single_line(cmd)
            ),
            Some(cmd) => format!("   ADB SHELL OUTPUT — {}", strip_ansi_single_line(cmd)),
            None => "   ADB SHELL OUTPUT".to_owned(),
        }
    } else {
        let bm_pad = if state.bookmarks.is_empty() { "" } else { " " };
        let uniq_col = if state.unique_mode { "COUNT   " } else { "" };
        let delta_col = if state.relative_time { "   DELTA " } else { "" };
        // Exact alignment with data rows: gutter(2) + bm + uniq + delta + TIME(12) + " " + PID(5) + " " + LVL(3) + "  " + TAG(20) + "  " + MESSAGE
        format!(
            "  {bm_pad}{uniq_col}{delta_col}{:<12} {:>5} LVL  {:<width$}  MESSAGE",
            "TIME",
            "PID",
            "TAG",
            width = TAG_COL_WIDTH
        )
    };

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(text, style))).style(style),
        area,
    );
}

#[allow(clippy::too_many_arguments)]
fn format_log_line(
    entry: &LogEntry,
    is_cursor: bool,
    is_selected: bool,
    is_bookmarked: bool,
    any_bookmarks: bool,
    show_unique_col: bool,
    repeat_count: u32,
    delta_str: Option<&str>,
    match_spans: &[(usize, usize)],
    h_scroll: usize,
    show_tid: bool,
    max_width: Option<usize>,
    palette: &ThemePalette,
) -> Line<'static> {
    let row_bg = if is_cursor {
        Style::default().bg(palette.cursor_bg)
    } else {
        Style::default().bg(palette.panel_bg)
    };

    let mut spans: Vec<Span<'static>> = Vec::new();

    // Pinned left accent bar + multi-select + optional bookmark slot
    spans.push(Span::styled(
        if is_cursor { "▎" } else { " " },
        row_bg.fg(palette.accent).add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        if is_selected { "*" } else { " " },
        row_bg
            .fg(palette.multiselect_fg)
            .add_modifier(Modifier::BOLD),
    ));
    if any_bookmarks {
        spans.push(Span::styled(
            if is_bookmarked { "B" } else { " " },
            row_bg.fg(palette.bookmark_fg).add_modifier(Modifier::BOLD),
        ));
    }

    // Fixed-width Unique Mode repeat count column so all columns stay aligned
    if show_unique_col {
        if repeat_count > 1 {
            let badge = format!("[×{repeat_count}]");
            spans.push(Span::styled(
                format!("{badge:<7} "),
                row_bg
                    .fg(palette.repeat_badge_fg)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled("        ", row_bg));
        }
    }

    let muted_fg = if is_cursor {
        palette.text_secondary
    } else {
        palette.text_muted
    };

    // Structured logcat line vs raw unstructured line
    if entry.timestamp.is_some() || !entry.tag.is_empty() || entry.level != LogLevel::Unknown {
        if entry.is_continuation && !show_tid {
            // Structured stack-trace continuation: indent cleanly right under MESSAGE column!
            let delta_pad = if delta_str.is_some() { 9 } else { 0 };
            // TIME(12) + " "(1) + PID(5) + " "(1) + LVL(3) + "  "(2) + TAG(20) = 44
            let indent_cols = delta_pad + 12 + 1 + 5 + 1 + 3 + 2 + TAG_COL_WIDTH;
            spans.push(Span::styled(" ".repeat(indent_cols), row_bg));
            spans.push(Span::styled("│ ", row_bg.fg(palette.border)));
        } else {
            if let Some(delta) = delta_str {
                spans.push(Span::styled(
                    format!("{delta:>8} "),
                    row_bg.fg(palette.delta_fg),
                ));
            }

            // Compact HH:MM:SS.mmm timestamp (strip redundant MM-DD prefix on main rows)
            if let Some(ref ts) = entry.timestamp {
                let display_ts = if show_tid {
                    ts.as_str()
                } else {
                    compact_timestamp(ts)
                };
                spans.push(Span::styled(
                    format!("{display_ts:<12} "),
                    row_bg.fg(muted_fg),
                ));
            } else {
                spans.push(Span::styled("             ", row_bg));
            }

            if show_tid {
                match (entry.pid, entry.tid) {
                    (Some(pid), Some(tid)) => {
                        spans.push(Span::styled(
                            format!("{pid:>5} {tid:>5} "),
                            row_bg.fg(muted_fg),
                        ));
                    }
                    (Some(pid), None) => {
                        spans.push(Span::styled(
                            format!("{pid:>5}       "),
                            row_bg.fg(muted_fg),
                        ));
                    }
                    _ => {
                        spans.push(Span::styled("            ", row_bg));
                    }
                }
            } else if let Some(pid) = entry.pid {
                spans.push(Span::styled(format!("{pid:>5} "), row_bg.fg(muted_fg)));
            } else {
                spans.push(Span::styled("      ", row_bg));
            }

            // Colored Level Pill (` E `, ` W `, ` I `, ` D `, ` V `)
            let level_style = palette.level_badge_style(entry.level, is_cursor);
            spans.push(Span::styled(
                format!(" {} ", entry.level.as_char()),
                level_style,
            ));
            spans.push(Span::styled("  ", row_bg));

            // Fixed-width 20-char deterministic hash-colored Tag column (pidcat-style)
            let tag_display = pad_or_truncate_tag(&entry.tag, TAG_COL_WIDTH);
            let tag_fg = if entry.tag.is_empty() {
                muted_fg
            } else {
                palette.tag_color(&entry.tag)
            };
            spans.push(Span::styled(
                tag_display,
                row_bg.fg(tag_fg).add_modifier(if is_cursor {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
            ));
            spans.push(Span::styled("  ", row_bg));
        }

        // Message body: ANSI-parsed, tab-aware search-highlighted, horizontally scrolled
        let msg_base = palette.message_base_style(entry.level, is_cursor);
        let mut msg_spans = parse_ansi_line(&entry.message, msg_base);
        if !match_spans.is_empty() {
            let remapped = remap_match_spans_for_display(&entry.message, match_spans);
            msg_spans =
                apply_highlight_spans(msg_spans, &remapped, palette.match_highlight_style());
        }
        if h_scroll > 0 {
            msg_spans = apply_horizontal_scroll(msg_spans, h_scroll);
        }
        spans.extend(msg_spans);
    } else {
        let base = if is_cursor {
            row_bg.fg(palette.text_primary)
        } else {
            Style::default()
                .bg(palette.panel_bg)
                .fg(palette.text_primary)
        };
        let mut raw_spans = parse_ansi_line(&entry.raw, base);
        if !match_spans.is_empty() {
            let remapped = remap_match_spans_for_display(&entry.raw, match_spans);
            raw_spans =
                apply_highlight_spans(raw_spans, &remapped, palette.match_highlight_style());
        }
        if h_scroll > 0 {
            raw_spans = apply_horizontal_scroll(raw_spans, h_scroll);
        }
        spans.extend(raw_spans);
    }

    // Clean `…` clipping + full-width cursor background fill when non-wrapped
    if let Some(width) = max_width {
        spans = clip_spans_with_ellipsis(spans, width, row_bg.fg(palette.text_muted));
        if is_cursor {
            let used: usize = spans.iter().map(|s| s.content.width()).sum();
            if used < width {
                spans.push(Span::styled(" ".repeat(width - used), row_bg));
            }
        }
    }

    Line::from(spans).style(row_bg)
}

/// Strips redundant `MM-DD ` or `YYYY-MM-DD ` date prefix, returning compact `HH:MM:SS.mmm`.
pub fn compact_timestamp(ts: &str) -> &str {
    ts.rsplit_once(' ').map(|(_, time)| time).unwrap_or(ts)
}

/// Truncates `s` to `max_cols` display columns with a trailing `…`, or right-pads with spaces.
pub fn pad_or_truncate_tag(s: &str, max_cols: usize) -> String {
    let truncated = truncate_with_ellipsis(s, max_cols);
    let w = truncated.width();
    if w < max_cols {
        format!("{truncated}{}", " ".repeat(max_cols - w))
    } else {
        truncated
    }
}

/// Truncates `s` to at most `max_cols` display columns, appending `…` if clipped.
pub fn truncate_with_ellipsis(s: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }
    if s.width() <= max_cols {
        return s.to_owned();
    }
    if max_cols == 1 {
        return "…".to_owned();
    }
    let budget = max_cols - 1;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in s.chars() {
        let w = ch.width().unwrap_or(1);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push('…');
    out
}

fn clip_spans_with_ellipsis(
    spans: Vec<Span<'static>>,
    max_cols: usize,
    ellipsis_style: Style,
) -> Vec<Span<'static>> {
    if max_cols == 0 {
        return Vec::new();
    }
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= max_cols {
        return spans;
    }
    let budget = max_cols.saturating_sub(1);
    let mut out = Vec::new();
    let mut used = 0usize;
    'outer: for span in spans {
        if used >= budget {
            break;
        }
        let mut piece = String::new();
        for ch in span.content.chars() {
            let w = ch.width().unwrap_or(1);
            if used + w > budget {
                if !piece.is_empty() {
                    out.push(Span::styled(piece, span.style));
                }
                break 'outer;
            }
            piece.push(ch);
            used += w;
        }
        if !piece.is_empty() {
            out.push(Span::styled(piece, span.style));
        }
    }
    out.push(Span::styled("…", ellipsis_style));
    out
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
        PreviewMode::Hidden | PreviewMode::Instructions => return,
        PreviewMode::CurrentStreamContext => {
            " F9 Context (Current Stream) — Shift-↑/↓ scroll · Ctrl-P close "
        }
        PreviewMode::VerboseContext => " F10 Context (Verbose) — Shift-↑/↓ scroll · Ctrl-P close ",
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette.border_focus))
        .style(Style::default().bg(palette.panel_bg))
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

    let Some(target_id) = state.selected_entry_id() else {
        let p = Paragraph::new(Line::from(Span::styled(
            "  Select a log line to inspect surrounding context.",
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
            "  No context available for selected entry.",
            Style::default().fg(palette.text_muted),
        )));
        frame.render_widget(p, inner);
        return;
    }

    let has_scrollbar = inner.width >= 20 && window.len() > inner.height as usize;
    let content_area = if has_scrollbar {
        Rect {
            width: inner.width.saturating_sub(1),
            ..inner
        }
    } else {
        inner
    };

    let target_pos = window.iter().position(|e| e.id == target_id).unwrap_or(0);
    let any_bookmarks = state.stream_mode != StreamMode::AdbCommand && !state.bookmarks.is_empty();
    let lines: Vec<Line<'static>> = window
        .iter()
        .map(|entry| {
            let is_target = entry.id == target_id;
            let is_bm = any_bookmarks && state.bookmarks.contains(&entry.id);
            format_log_line(
                entry,
                is_target,
                false,
                is_bm,
                any_bookmarks,
                false,
                1,
                None,
                &[],
                0,
                true,
                if state.line_wrap {
                    None
                } else {
                    Some(content_area.width as usize)
                },
                palette,
            )
        })
        .collect();

    let visible = content_area.height as usize;
    let (target_visual_row, total_visual_rows) = if state.line_wrap {
        let w = (content_area.width as usize).max(1);
        let mut total = 0usize;
        let mut target_row = 0usize;
        for (idx, line) in lines.iter().enumerate() {
            if idx == target_pos {
                target_row = total;
            }
            let line_w: usize = line.spans.iter().map(|s| s.content.width()).sum();
            total += line_w.max(1).div_ceil(w);
        }
        (target_row, total)
    } else {
        (target_pos, lines.len())
    };
    let default_center = target_visual_row.saturating_sub(visible / 2);
    let max_scroll = total_visual_rows.saturating_sub(visible);
    state.last_preview_max_scroll.set(max_scroll);
    let scroll = if state.preview_jump_bottom {
        max_scroll
    } else {
        match state.preview_scroll_offset {
            None => default_center.min(max_scroll),
            Some(explicit) => explicit.min(max_scroll),
        }
    };
    state.last_preview_scroll.set(scroll);

    let mut preview_p = Paragraph::new(lines)
        .style(Style::default().bg(palette.panel_bg))
        .scroll((scroll as u16, 0));
    if state.line_wrap {
        preview_p = preview_p.wrap(Wrap { trim: false });
    }
    frame.render_widget(preview_p, content_area);

    if has_scrollbar {
        let mut sb_state = ScrollbarState::new(window.len()).position(scroll);
        let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .thumb_symbol("┃")
            .track_style(Style::default().fg(palette.border))
            .thumb_style(Style::default().fg(palette.accent));
        frame.render_stateful_widget(scrollbar, inner, &mut sb_state);
    }
}

fn render_search_bar(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let bg = Style::default().bg(palette.surface_bg);
    let prompt = " ❯ ";
    let prompt_width = prompt.width();
    let total_width = area.width as usize;

    let toast_opt = effective_toast(state);
    // Give generous toast width when query is short/empty, and truncate with `…` instead of dropping.
    let query_min_width = if state.query.is_empty() {
        16usize
    } else {
        state.query.width().min(total_width / 2)
    };
    let toast_budget = if toast_opt.is_some() && total_width >= 20 {
        total_width
            .saturating_sub(prompt_width + query_min_width + 2)
            .max(total_width / 2)
    } else {
        0
    };
    let toast_span: Option<Span<'static>> = toast_opt.and_then(|t| {
        if toast_budget < 6 {
            return None;
        }
        let (icon, color) = match t.level {
            ToastLevel::Info => ("ℹ ", palette.toast_info),
            ToastLevel::Success => ("✓ ", palette.toast_success),
            ToastLevel::Warning => ("⚠ ", palette.toast_warn),
            ToastLevel::Error => ("✗ ", palette.toast_error),
        };
        let clean_msg = strip_ansi_single_line(&t.message);
        let msg_budget = toast_budget.saturating_sub(icon.width() + 2).max(1);
        let clipped = truncate_with_ellipsis(&clean_msg, msg_budget);
        Some(Span::styled(
            format!(" {icon}{clipped} "),
            Style::default()
                .bg(palette.pill_bg)
                .fg(color)
                .add_modifier(Modifier::BOLD),
        ))
    });

    let toast_width = toast_span
        .as_ref()
        .map(|s| s.content.width() + 1)
        .unwrap_or(0);
    let avail_for_query = total_width
        .saturating_sub(prompt_width)
        .saturating_sub(toast_width)
        .max(1);

    let (visible_query, cursor_col) =
        slice_query_window(&state.query, state.query_cursor, avail_for_query);

    let mut spans = vec![Span::styled(
        prompt,
        bg.fg(palette.accent).add_modifier(Modifier::BOLD),
    )];

    let text_width = if state.query.is_empty() {
        let placeholder = "Filter logs… (tag:Foo pid:123 !noise /regex/)";
        let clipped = truncate_with_ellipsis(placeholder, avail_for_query);
        let w = clipped.width();
        spans.push(Span::styled(clipped, bg.fg(palette.text_muted)));
        w
    } else {
        let w = visible_query.width();
        spans.push(Span::styled(visible_query, bg.fg(palette.text_primary)));
        w
    };

    if let Some(t_span) = toast_span {
        let used = prompt_width + text_width;
        let tw = t_span.content.width();
        if total_width >= used + tw {
            let pad = total_width - used - tw;
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad), bg));
            }
            spans.push(t_span);
        }
    }

    frame.render_widget(Paragraph::new(Line::from(spans)).style(bg), area);

    if state.active_modal == ActiveModal::None && area.width > prompt_width as u16 {
        let cursor_x = area
            .x
            .saturating_add((prompt_width + cursor_col) as u16)
            .min(area.x + area.width.saturating_sub(1));
        frame.set_cursor_position((cursor_x, area.y));
    }
}

fn render_footer_hints(frame: &mut Frame<'_>, area: Rect, palette: &ThemePalette) {
    let hints = [
        ("F1-F4", "Level"),
        ("F5", "Device"),
        ("F6", "Shell"),
        ("F8", "Stats"),
        ("F9", "Context"),
        ("Ctrl-U", "Unique"),
        ("Alt-W", "Wrap"),
        ("?", "Help"),
        ("Esc", "Quit"),
    ];

    let mut spans: Vec<Span<'static>> = vec![Span::raw(" ")];
    for (i, (k, desc)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("  "));
        }
        spans.push(Span::styled(
            *k,
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {desc}"),
            Style::default().fg(palette.text_muted),
        ));
    }

    frame.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(palette.panel_bg)),
        area,
    );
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

fn modal_block<'a>(
    title: &'a str,
    border_color: ratatui::style::Color,
    palette: &ThemePalette,
) -> Block<'a> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::horizontal(1))
        .style(Style::default().bg(palette.panel_bg))
        .title(Span::styled(
            title,
            Style::default()
                .fg(palette.title)
                .add_modifier(Modifier::BOLD),
        ))
}

fn render_device_picker_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let devices = state.filtered_devices();
    let desired_h = (devices.len().max(1) + 7).min(area.height.saturating_sub(2) as usize) as u16;
    let popup = centered_rect_fixed_height(74, desired_h.max(9), area);
    frame.render_widget(Clear, popup);

    let block = modal_block(" Select ADB Device (F5) ", palette.border_focus, palette);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let mut lines: Vec<Line<'static>> = vec![
        Line::from(vec![
            Span::styled(
                "Filter: ",
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                strip_ansi_single_line(&state.device_picker_filter),
                Style::default().fg(palette.text_primary),
            ),
        ]),
        Line::from(Span::styled(
            "─".repeat(inner.width as usize),
            Style::default().fg(palette.border),
        )),
    ];

    if devices.is_empty() {
        let msg = if state.devices.is_empty() {
            "No ADB devices found. Press 'r' to refresh or Esc to close."
        } else {
            "No devices match filter."
        };
        lines.push(Line::from(Span::styled(
            msg,
            Style::default().fg(palette.level_warn),
        )));
    } else {
        let max_items = inner.height.saturating_sub(4).max(1) as usize;
        let selected = state
            .device_picker_index
            .min(devices.len().saturating_sub(1));
        let start = selected.saturating_sub(max_items.saturating_sub(1));
        for (offset, dev) in devices.iter().skip(start).take(max_items).enumerate() {
            let idx = start + offset;
            let is_selected = idx == selected;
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
            let clean_serial = strip_ansi_single_line(&dev.serial);
            let clean_state = strip_ansi_single_line(dev.state.as_str());
            let clean_model = strip_ansi_single_line(dev.model.as_deref().unwrap_or("-"));
            let clean_sdk = strip_ansi_single_line(dev.sdk.as_deref().unwrap_or("-"));
            let active_marker = if state.current_serial.as_deref() == Some(dev.serial.as_str()) {
                " [active]"
            } else {
                ""
            };

            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "▎ " } else { "  " },
                    row_style.fg(palette.accent).add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<22} ", truncate_with_ellipsis(&clean_serial, 22)),
                    row_style.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{:<12} ", truncate_with_ellipsis(&clean_state, 12)),
                    row_style.fg(state_color),
                ),
                Span::styled(
                    format!(
                        "model:{:<16} sdk:{clean_sdk}",
                        truncate_with_ellipsis(&clean_model, 16)
                    ),
                    row_style,
                ),
                Span::styled(active_marker, row_style.fg(palette.level_info)),
            ]));
        }
    }

    lines.push(Line::from(""));
    let footer = truncate_with_ellipsis(
        "Type to filter · ↑/↓ Navigate · Enter Connect · F5/Ctrl-R Refresh · Esc Close",
        inner.width as usize,
    );
    lines.push(Line::from(Span::styled(
        footer,
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_history_modal(
    frame: &mut Frame<'_>,
    area: Rect,
    state: &AppState,
    palette: &ThemePalette,
) {
    let popup = centered_rect(72, 60, area);
    frame.render_widget(Clear, popup);

    let block = modal_block(" Query History (Ctrl-R) ", palette.border_focus, palette);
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
        for (offset, item) in entries
            .iter()
            .skip(start)
            .take(max_items.max(1))
            .enumerate()
        {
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
                format!(
                    "{} {}",
                    if is_selected { "▎" } else { " " },
                    strip_ansi_single_line(item)
                ),
                style,
            )));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Type to filter · ↑/↓ Navigate · Enter Load · Esc Close",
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
    let popup = centered_rect_fixed_height(74, 8, area);
    frame.render_widget(Clear, popup);

    let block = modal_block(" ADB Shell Command (F6) ", palette.repeat_badge_fg, palette);
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let prompt = "adb shell ❯ ";
    let prompt_w = prompt.width();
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
            "Enter Run · Ctrl-H Fetch --help · Esc Cancel",
            Style::default().fg(palette.text_muted),
        )),
        Line::from(Span::styled(
            "Tip: output is searchable in the main view (F1-F4 returns to logcat). Try: Give me cat facts!",
            Style::default().fg(palette.text_muted),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);

    if inner.width > prompt_w as u16 {
        let prefix: String = state
            .adb_cmd_input
            .chars()
            .take(state.adb_cmd_cursor)
            .collect();
        let x = inner
            .x
            .saturating_add((prompt_w + prefix.width()) as u16)
            .min(inner.x + inner.width.saturating_sub(1));
        frame.set_cursor_position((x, inner.y));
    }
}

/// Renders an inline Unicode proportion bar (`████░░░░`).
fn proportion_bar(ratio: f64, width: usize) -> String {
    let clamped = ratio.clamp(0.0, 1.0);
    let filled = (clamped * width as f64).round() as usize;
    let empty = width.saturating_sub(filled);
    format!("{}{}", "█".repeat(filled), "░".repeat(empty))
}

fn render_stats_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let stats = state.active_store().stats(15);
    let tags = if state.stats_top_tags.is_empty() {
        &stats.top_tags
    } else {
        &state.stats_top_tags
    };

    // Tightened height so there are zero dead blank rows at the bottom!
    let shown_tags = tags.len().clamp(1, 12);
    let desired_h = (shown_tags + 11).min(area.height.saturating_sub(2) as usize) as u16;
    let popup = centered_rect_fixed_height(78, desired_h.max(10), area);
    frame.render_widget(Clear, popup);

    let block = modal_block(
        " Live Stats & Noisy-Tag Inspector (F8) ",
        palette.border_focus,
        palette,
    );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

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
            Span::styled("  ·  Rate: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("{rate:.1} lines/s"),
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ·  Unique: ", Style::default().fg(palette.text_muted)),
            Span::styled(
                format!("{}", stats.unique_templates),
                Style::default()
                    .fg(palette.repeat_badge_fg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
    ];

    // 2-row compact level breakdown with Unicode proportion bars
    let total_f = stats.total.max(1) as f64;
    let level_pairs = [
        (
            ("F", LogLevel::Fatal, palette.level_error),
            ("E", LogLevel::Error, palette.level_error),
            ("W", LogLevel::Warning, palette.level_warn),
        ),
        (
            ("I", LogLevel::Info, palette.level_info),
            ("D", LogLevel::Debug, palette.level_debug),
            ("V", LogLevel::Verbose, palette.level_verbose),
        ),
    ];
    for (a, b, c) in level_pairs {
        let mut row = Vec::new();
        for (idx, (lbl, lvl, col)) in [a, b, c].into_iter().enumerate() {
            if idx > 0 {
                row.push(Span::raw("   "));
            }
            let cnt = stats.level_counts[lvl.index()];
            let bar = proportion_bar(cnt as f64 / total_f, 8);
            row.push(Span::styled(
                format!("{lbl} "),
                Style::default().fg(col).add_modifier(Modifier::BOLD),
            ));
            row.push(Span::styled(bar, Style::default().fg(col)));
            row.push(Span::styled(
                format!(" {:>5}", cnt),
                Style::default().fg(palette.text_secondary),
            ));
        }
        lines.push(Line::from(row));
    }

    lines.push(Line::from(Span::styled(
        "─".repeat(inner.width as usize),
        Style::default().fg(palette.border),
    )));
    lines.push(Line::from(Span::styled(
        "Top Noisy Tags:",
        Style::default()
            .fg(palette.title)
            .add_modifier(Modifier::BOLD),
    )));

    if tags.is_empty() {
        lines.push(Line::from(Span::styled(
            "No tagged log lines captured yet.",
            Style::default().fg(palette.text_muted),
        )));
    } else {
        let max_items = inner.height.saturating_sub(8).max(1) as usize;
        let selected = state.stats_modal_index.min(tags.len().saturating_sub(1));
        let start = selected.saturating_sub(max_items.saturating_sub(1));
        let max_count = tags.first().map(|t| t.count).unwrap_or(1).max(1) as f64;
        for (offset, stat) in tags.iter().skip(start).take(max_items).enumerate() {
            let idx = start + offset;
            let is_selected = idx == selected;
            let style = if is_selected {
                Style::default()
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let share = (stat.count as f64 / total_f) * 100.0;
            let bar = proportion_bar(stat.count as f64 / max_count, 12);
            let tag_padded = pad_or_truncate_tag(&stat.tag, STATS_TAG_WIDTH);
            let tag_col = palette.tag_color(&stat.tag);

            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "▎ " } else { "  " },
                    style.fg(palette.accent),
                ),
                Span::styled(tag_padded, style.fg(tag_col)),
                Span::styled("  ", style),
                Span::styled(bar, style.fg(tag_col)),
                Span::styled(format!(" {:>6} ({share:>4.1}%)", stat.count), style),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ Navigate · Enter +tag:name · ! or d !tag:name · Esc Close",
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
    let desired_h =
        (state.presets.len().max(1) + 5).min(area.height.saturating_sub(2) as usize) as u16;
    let popup = centered_rect_fixed_height(78, desired_h.max(7), area);
    frame.render_widget(Clear, popup);

    let block = modal_block(" Filter Presets (Alt-P) ", palette.border_focus, palette);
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
        let max_items = inner.height.saturating_sub(2).max(1) as usize;
        let selected = state
            .presets_modal_index
            .min(state.presets.len().saturating_sub(1));
        let start = selected.saturating_sub(max_items.saturating_sub(1));
        for (offset, preset) in state.presets.iter().skip(start).take(max_items).enumerate() {
            let idx = start + offset;
            let is_selected = idx == selected;
            let row_style = if is_selected {
                Style::default()
                    .bg(palette.cursor_bg)
                    .fg(palette.text_primary)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette.text_primary)
            };
            let stream_label = strip_ansi_single_line(preset.stream.as_deref().unwrap_or("keep"));
            let name = strip_ansi_single_line(&preset.name);
            let desc = strip_ansi_single_line(preset.description.as_deref().unwrap_or(""));
            lines.push(Line::from(vec![
                Span::styled(
                    if is_selected { "▎ " } else { "  " },
                    row_style.fg(palette.accent),
                ),
                Span::styled(
                    format!("{:<12} ", truncate_with_ellipsis(&name, 12)),
                    row_style.fg(palette.level_warn),
                ),
                Span::styled(
                    format!("[{:<7}] ", truncate_with_ellipsis(&stream_label, 7)),
                    row_style.fg(palette.accent),
                ),
                Span::styled(desc, row_style),
            ]));
        }
    }

    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "↑/↓ Navigate · Enter Apply Preset · Esc Close",
        Style::default().fg(palette.text_muted),
    )));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

fn render_help_modal(frame: &mut Frame<'_>, area: Rect, state: &AppState, palette: &ThemePalette) {
    let popup = centered_rect(86, 80, area);
    frame.render_widget(Clear, popup);

    let block = modal_block(
        " purr Keybindings & Query Syntax (? / F7) ",
        palette.border_focus,
        palette,
    );
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    // Reserve 1 bottom row for modal hint
    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(1), Constraint::Length(1)])
        .split(inner);

    let (left_lines, right_lines) = help_columns(palette);
    if vchunks[0].width >= 76 {
        // Crisp 2-column aligned layout — zero ugly mid-sentence wraps!
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
            .split(vchunks[0]);

        let max_scroll = left_lines
            .len()
            .max(right_lines.len())
            .saturating_sub(cols[0].height as usize);
        let scroll = state.help_scroll.min(max_scroll) as u16;
        frame.render_widget(Paragraph::new(left_lines).scroll((scroll, 0)), cols[0]);
        frame.render_widget(Paragraph::new(right_lines).scroll((scroll, 0)), cols[1]);
    } else {
        let mut combined = left_lines;
        combined.push(Line::from(""));
        combined.extend(right_lines);
        let max_scroll = combined.len().saturating_sub(vchunks[0].height as usize);
        let scroll = state.help_scroll.min(max_scroll) as u16;
        frame.render_widget(
            Paragraph::new(combined)
                .wrap(Wrap { trim: false })
                .scroll((scroll, 0)),
            vchunks[0],
        );
    }

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "↑/↓ Scroll · Esc / ? Close",
            Style::default().fg(palette.text_muted),
        ))),
        vchunks[1],
    );
}

fn help_columns(palette: &ThemePalette) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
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
                format!("{key:<15}"),
                Style::default().fg(key_color).add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc, Style::default().fg(text_color)),
        ])
    };

    let left = vec![
        heading("Query Syntax"),
        item("term / \"...\"", "Case-insensitive substring"),
        item("~term", "Opt-in fuzzy (~actmgr)"),
        item("tag:Name", "Filter by logcat tag"),
        item("pid: / tid:", "Filter by PID or TID"),
        item("level:E | >=W", "Minimum log level"),
        item("!clause", "Negate (!tag:Noisy)"),
        item("/regex/i", "Regular expression"),
        Line::from(""),
        heading("Streams & Views"),
        item("F1 / F2", "Error / Warning stream"),
        item("F3 / F4", "Info / Verbose stream"),
        item("Alt-D", "Toggle level:debug"),
        item("F5", "Device picker modal"),
        item("F6", "ADB shell (Ctrl-H help)"),
        item("F7 / ?", "This help overlay"),
        item("F8", "Live Stats & Top Tags"),
        item("F9 / F10", "Bottom context preview"),
        item("Ctrl-P", "Toggle context preview"),
    ];

    let right = vec![
        heading("Navigation & Display"),
        item("Ctrl-S", "Toggle scroll lock"),
        item("Ctrl-F", "Jump to selected line"),
        item("Ctrl-J / U", "Sort / Unique Mode"),
        item("Ctrl-B", "Toggle line bookmark"),
        item("Alt-, / Alt-.", "Prev / Next bookmark"),
        item("Alt-E / A-S-E", "Next / Prev Error/Fatal"),
        item("Alt-W / Alt-T", "Line wrap / Delta ΔT"),
        item("Alt-C / Alt-M", "Cycle theme / Mouse"),
        item("Alt-P", "Filter presets modal"),
        item("Shift-↑/↓", "Scroll context preview"),
        item("Shift-←/→", "Horizontal scroll body"),
        Line::from(""),
        heading("Filtering & Actions"),
        item("Ctrl-Alt-S / D", "+tag / Toggle !tag"),
        item("Ctrl-T / C-A-T", "Trim to line / Untrim"),
        item("Ctrl-R", "Query history modal"),
        item("Alt-Shift-↑/↓", "Cycle history inline"),
        item("Tab / Ctrl-Y", "Multi-select / Copy"),
        item("Ctrl-V", "Open in $EDITOR"),
        item("Ctrl-E / C-A-E", "Export / Export JSONL"),
        item("Ctrl-W / \\", "Wipe logcat / Bugreport"),
    ];

    (left, right)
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

fn centered_rect_fixed_height(percent_x: u16, height: u16, area: Rect) -> Rect {
    let h = height.min(area.height);
    let top_pad = area.height.saturating_sub(h) / 2;
    let vert = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_pad),
            Constraint::Length(h),
            Constraint::Min(0),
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
