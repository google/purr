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

//! Safe ANSI SGR escape sequence parser for log lines and ADB command output.
//!
//! Converts SGR color/style codes into `ratatui::text::Span`s while stripping
//! non-SGR control sequences (CSI, OSC, DCS, APC, PM, SOS, raw control bytes)
//! so untrusted device logs can never corrupt the user's terminal.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

use crate::ui::theme::ThemePalette;

/// Parses a single line containing optional ANSI SGR escape codes into styled `Span`s.
///
/// Any non-SGR escape sequence (CSI, OSC, DCS, APC, PM, SOS) or unsafe control character
/// is stripped. When `NO_COLOR` is active, embedded SGR color codes are stripped while
/// preserving safe monochrome text.
pub fn parse_ansi_line(input: &str, base_style: Style) -> Vec<Span<'static>> {
    parse_ansi_line_with_color(input, base_style, !ThemePalette::is_no_color_enabled())
}

/// Inner parser allowing deterministic testing of `allow_sgr_colors = false` (`NO_COLOR`).
pub fn parse_ansi_line_with_color(
    input: &str,
    base_style: Style,
    allow_sgr_colors: bool,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut current_style = base_style;
    let mut buf = String::new();
    let mut chars = input.chars().peekable();

    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next(); // consume '['
                    let mut params = String::new();
                    let mut final_byte = None;
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            final_byte = Some(c);
                            break;
                        }
                        params.push(c);
                    }
                    if final_byte == Some('m') && allow_sgr_colors {
                        if !buf.is_empty() {
                            spans.push(Span::styled(std::mem::take(&mut buf), current_style));
                        }
                        apply_sgr(&params, base_style, &mut current_style);
                    }
                }
                // OSC (`]`), DCS (`P`), SOS (`X`), PM (`^`), APC (`_`): consume until BEL or ST (ESC \)
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    let is_osc = chars.next() == Some(']');
                    while let Some(c) = chars.next() {
                        if is_osc && c == '\x07' {
                            break;
                        }
                        if c == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    // Other 2-byte ESC sequence: drop safely
                    chars.next();
                }
                None => break,
            }
        } else if ch == '\t' {
            buf.push_str("    ");
        } else if ch.is_control() {
            // Strip raw control characters (\r, \x07, etc.) to keep TUI layout intact.
        } else {
            buf.push(ch);
        }
    }

    if !buf.is_empty() || spans.is_empty() {
        spans.push(Span::styled(buf, current_style));
    }

    spans
}

/// Maps byte ranges computed on `original` (which may contain `\t`, ANSI escapes, or C0/C1
/// control bytes) to byte offsets in the tab-expanded, ANSI-stripped display text emitted by
/// `parse_ansi_line`. UTF-8 safe for arbitrary byte sequences (including `\x1bé`).
pub fn remap_match_spans_for_display(
    original: &str,
    ranges: &[(usize, usize)],
) -> Vec<(usize, usize)> {
    if ranges.is_empty()
        || !original
            .chars()
            .any(|c| c == '\x1b' || c == '\t' || c.is_control())
    {
        return ranges.to_vec();
    }

    let mut map = vec![0usize; original.len() + 1];
    let mut display_pos = 0usize;
    let bytes = original.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        map[i] = display_pos;
        if bytes[i] == b'\x1b' {
            i += 1;
            if i < bytes.len() {
                map[i] = display_pos;
                match bytes[i] {
                    b'[' => {
                        i += 1;
                        while i < bytes.len() {
                            let b = bytes[i];
                            map[i] = display_pos;
                            i += 1;
                            if (b'@'..=b'~').contains(&b) {
                                break;
                            }
                        }
                    }
                    b']' | b'P' | b'X' | b'^' | b'_' => {
                        let is_osc = bytes[i] == b']';
                        i += 1;
                        while i < bytes.len() {
                            let b = bytes[i];
                            map[i] = display_pos;
                            i += 1;
                            if is_osc && b == 0x07 {
                                break;
                            }
                            if b == b'\x1b' && i < bytes.len() && bytes[i] == b'\\' {
                                map[i] = display_pos;
                                i += 1;
                                break;
                            }
                        }
                    }
                    _ => {
                        let step = original[i..]
                            .chars()
                            .next()
                            .map(|c| c.len_utf8())
                            .unwrap_or(1);
                        for k in 0..step {
                            if i + k < bytes.len() {
                                map[i + k] = display_pos;
                            }
                        }
                        i += step;
                    }
                }
            }
            continue;
        }
        let ch = original[i..].chars().next().unwrap();
        let ch_len = ch.len_utf8();
        for k in 1..ch_len {
            map[i + k] = display_pos;
        }
        if ch == '\t' {
            display_pos += 4;
        } else if !ch.is_control() {
            display_pos += ch_len;
        }
        i += ch_len;
    }
    map[original.len()] = display_pos;

    ranges
        .iter()
        .filter_map(|&(s, e)| {
            let ds = map[s.min(original.len())];
            let de = map[e.min(original.len())];
            (de > ds).then_some((ds, de))
        })
        .collect()
}

/// Overlays search match highlight ranges (byte offsets relative to the concatenated
/// plain text of `spans`) onto ANSI-styled `spans`, preserving existing ANSI styles
/// outside highlighted regions and never slicing inside a multi-byte UTF-8 character.
pub fn apply_highlight_spans(
    spans: Vec<Span<'static>>,
    ranges: &[(usize, usize)],
    highlight_style: Style,
) -> Vec<Span<'static>> {
    if ranges.is_empty() {
        return spans;
    }

    let mut out = Vec::with_capacity(spans.len() + ranges.len() * 2);
    let mut global_offset = 0usize;

    for span in spans {
        let text = span.content.as_ref();
        let span_len = text.len();
        let span_start = global_offset;
        let span_end = span_start + span_len;
        global_offset = span_end;

        if span_len == 0 {
            continue;
        }

        let mut cursor = 0usize;
        for &(r_start, r_end) in ranges {
            if r_end <= span_start || r_start >= span_end {
                continue;
            }
            let local_start = clamp_to_char_boundary(text, r_start.saturating_sub(span_start));
            let local_end = clamp_to_char_boundary(text, r_end.min(span_end) - span_start);
            if local_end <= local_start {
                continue;
            }
            if local_start > cursor {
                out.push(Span::styled(
                    text[cursor..local_start].to_owned(),
                    span.style,
                ));
            }
            let start_pos = local_start.max(cursor);
            if local_end > start_pos {
                out.push(Span::styled(
                    text[start_pos..local_end].to_owned(),
                    highlight_style,
                ));
                cursor = local_end;
            }
        }

        if cursor < span_len {
            out.push(Span::styled(text[cursor..].to_owned(), span.style));
        }
    }

    out
}

fn clamp_to_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn apply_sgr(params: &str, base_style: Style, style: &mut Style) {
    if params.is_empty() {
        *style = base_style;
        return;
    }

    let codes: Vec<u16> = params
        .split(';')
        .map(|s| {
            if s.is_empty() {
                0
            } else {
                s.parse::<u16>().unwrap_or(0)
            }
        })
        .collect();

    let mut i = 0;
    while i < codes.len() {
        match codes[i] {
            0 => *style = base_style,
            1 => *style = style.add_modifier(Modifier::BOLD),
            2 => *style = style.add_modifier(Modifier::DIM),
            3 => *style = style.add_modifier(Modifier::ITALIC),
            4 => *style = style.add_modifier(Modifier::UNDERLINED),
            7 => *style = style.add_modifier(Modifier::REVERSED),
            22 => *style = style.remove_modifier(Modifier::BOLD | Modifier::DIM),
            23 => *style = style.remove_modifier(Modifier::ITALIC),
            24 => *style = style.remove_modifier(Modifier::UNDERLINED),
            27 => *style = style.remove_modifier(Modifier::REVERSED),
            30 => *style = style.fg(Color::Black),
            31 => *style = style.fg(Color::Red),
            32 => *style = style.fg(Color::Green),
            33 => *style = style.fg(Color::Yellow),
            34 => *style = style.fg(Color::Blue),
            35 => *style = style.fg(Color::Magenta),
            36 => *style = style.fg(Color::Cyan),
            37 => *style = style.fg(Color::Gray),
            39 => *style = style.fg(base_style.fg.unwrap_or(Color::Reset)),
            40 => *style = style.bg(Color::Black),
            41 => *style = style.bg(Color::Red),
            42 => *style = style.bg(Color::Green),
            43 => *style = style.bg(Color::Yellow),
            44 => *style = style.bg(Color::Blue),
            45 => *style = style.bg(Color::Magenta),
            46 => *style = style.bg(Color::Cyan),
            47 => *style = style.bg(Color::Gray),
            49 => *style = style.bg(base_style.bg.unwrap_or(Color::Reset)),
            90 => *style = style.fg(Color::DarkGray),
            91 => *style = style.fg(Color::LightRed),
            92 => *style = style.fg(Color::LightGreen),
            93 => *style = style.fg(Color::LightYellow),
            94 => *style = style.fg(Color::LightBlue),
            95 => *style = style.fg(Color::LightMagenta),
            96 => *style = style.fg(Color::LightCyan),
            97 => *style = style.fg(Color::White),
            100 => *style = style.bg(Color::DarkGray),
            101 => *style = style.bg(Color::LightRed),
            102 => *style = style.bg(Color::LightGreen),
            103 => *style = style.bg(Color::LightYellow),
            104 => *style = style.bg(Color::LightBlue),
            105 => *style = style.bg(Color::LightMagenta),
            106 => *style = style.bg(Color::LightCyan),
            107 => *style = style.bg(Color::White),
            38 | 48 => {
                let is_fg = codes[i] == 38;
                if i + 1 < codes.len() {
                    match codes[i + 1] {
                        5 if i + 2 < codes.len() => {
                            let c = Color::Indexed(codes[i + 2].min(255) as u8);
                            *style = if is_fg { style.fg(c) } else { style.bg(c) };
                            i += 2;
                        }
                        2 if i + 4 < codes.len() => {
                            let c = Color::Rgb(
                                codes[i + 2].min(255) as u8,
                                codes[i + 3].min(255) as u8,
                                codes[i + 4].min(255) as u8,
                            );
                            *style = if is_fg { style.fg(c) } else { style.bg(c) };
                            i += 4;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sgr_colors_and_reset() {
        let spans = parse_ansi_line_with_color("\x1b[1;31mERROR\x1b[0m ok", Style::default(), true);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "ERROR");
        assert_eq!(spans[0].style.fg, Some(Color::Red));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].content.as_ref(), " ok");
        assert_eq!(spans[1].style, Style::default());
    }

    #[test]
    fn strips_osc_dcs_apc_pm_sos_and_non_sgr_sequences() {
        let spans = parse_ansi_line_with_color(
            "hi \x1b]0;malicious title\x07\x1bPtmux;payload\x1b\\\x1b_apc\x1b\\\x1b^pm\x1b\\\x1bXsos\x1b\\\x1b[2Jworld\r\n",
            Style::default(),
            true,
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "hi world");
    }

    #[test]
    fn no_color_strips_embedded_sgr_colors() {
        let spans = parse_ansi_line_with_color("\x1b[31mRED\x1b[0m", Style::default(), false);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].content.as_ref(), "RED");
        assert_eq!(spans[0].style, Style::default());
    }

    #[test]
    fn remaps_highlight_spans_across_tabs_ansi_and_utf8_esc() {
        let orig = "\tat com.example.Main.crash(Main.java:42)";
        let idx = orig.find("crash").unwrap();
        let remapped = remap_match_spans_for_display(orig, &[(idx, idx + 5)]);
        let display = "    at com.example.Main.crash(Main.java:42)";
        assert_eq!(&display[remapped[0].0..remapped[0].1], "crash");

        // Must never panic on ESC followed by multi-byte UTF-8 (`\x1bé`)
        let esc_utf8 = "\x1bé crash here";
        let c_idx = esc_utf8.find("crash").unwrap();
        let remapped_utf8 = remap_match_spans_for_display(esc_utf8, &[(c_idx, c_idx + 5)]);
        assert_eq!(remapped_utf8, vec![(1, 6)]);

        // Embedded SGR colors remap accurately to plain display text
        let sgr = "hello \x1b[31mworld\x1b[0m [tag]";
        let w_idx = sgr.find("world").unwrap();
        let t_idx = sgr.find("[tag]").unwrap();
        let remapped_sgr =
            remap_match_spans_for_display(sgr, &[(w_idx, w_idx + 5), (t_idx, t_idx + 5)]);
        let plain = "hello world [tag]";
        assert_eq!(&plain[remapped_sgr[0].0..remapped_sgr[0].1], "world");
        assert_eq!(&plain[remapped_sgr[1].0..remapped_sgr[1].1], "[tag]");
    }

    #[test]
    fn parses_256_and_rgb_colors() {
        let spans = parse_ansi_line_with_color(
            "\x1b[38;5;196mA\x1b[38;2;10;20;30mB",
            Style::default(),
            true,
        );
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].style.fg, Some(Color::Indexed(196)));
        assert_eq!(spans[1].style.fg, Some(Color::Rgb(10, 20, 30)));
    }
}
