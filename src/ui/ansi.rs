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
//! non-SGR control sequences (CSI, OSC, raw control bytes) so untrusted device
//! logs can never corrupt the user's terminal.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Span;

/// Parses a single line containing optional ANSI SGR escape codes into styled `Span`s.
///
/// Any non-SGR escape sequence or unsafe control character (other than space/tab)
/// is stripped.
pub fn parse_ansi_line(input: &str, base_style: Style) -> Vec<Span<'static>> {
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
                    if final_byte == Some('m') {
                        if !buf.is_empty() {
                            spans.push(Span::styled(std::mem::take(&mut buf), current_style));
                        }
                        apply_sgr(&params, base_style, &mut current_style);
                    }
                }
                Some(']') => {
                    // OSC sequence: consume until BEL (\x07) or ST (ESC \)
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' {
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

        // Collect local byte segments overlapping this span.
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
        let spans = parse_ansi_line("\x1b[1;31mERROR\x1b[0m ok", Style::default());
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].content.as_ref(), "ERROR");
        assert_eq!(spans[0].style.fg, Some(Color::Red));
        assert!(spans[0].style.add_modifier.contains(Modifier::BOLD));
        assert_eq!(spans[1].content.as_ref(), " ok");
        assert_eq!(spans[1].style, Style::default());
    }

    #[test]
    fn strips_osc_and_non_sgr_sequences() {
        let spans = parse_ansi_line(
            "hi \x1b]0;malicious title\x07\x1b[2Jworld\r\n",
            Style::default(),
        );
        let text: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "hi world");
    }

    #[test]
    fn parses_256_and_rgb_colors() {
        let spans = parse_ansi_line("\x1b[38;5;196mA\x1b[38;2;10;20;30mB", Style::default());
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].style.fg, Some(Color::Indexed(196)));
        assert_eq!(spans[1].style.fg, Some(Color::Rgb(10, 20, 30)));
    }
}
