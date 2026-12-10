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

//! Refined color themes (`Dark`, `Light`, `HighContrast`, `Solarized`) for the `purr` TUI,
//! featuring Catppuccin Mocha / Tokyo Night-inspired surfaces, crisp level pills, and
//! deterministic `pidcat`-style pastel tag colors.

use ratatui::style::{Color, Modifier, Style};

use crate::model::{LogLevel, ThemeName};

/// Complete semantic color palette derived from [`ThemeName`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub surface_bg: Color,
    pub panel_bg: Color,
    pub header_bg: Color,
    pub header_fg: Color,
    pub border: Color,
    pub border_focus: Color,
    pub title: Color,
    pub accent: Color,
    pub cursor_bg: Color,
    pub tab_active_bg: Color,
    pub tab_active_fg: Color,
    pub pill_bg: Color,
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub level_error_fg: Color,
    pub level_error_bg: Color,
    pub level_warn_fg: Color,
    pub level_warn_bg: Color,
    pub level_error: Color,
    pub level_warn: Color,
    pub level_info: Color,
    pub level_debug: Color,
    pub level_verbose: Color,
    pub msg_error: Color,
    pub msg_warn: Color,
    pub msg_default: Color,
    pub msg_verbose: Color,
    pub tag_fg: Color,
    pub tag_colors: [Color; 10],
    pub match_bg: Color,
    pub match_fg: Color,
    pub bookmark_fg: Color,
    pub multiselect_fg: Color,
    pub repeat_badge_fg: Color,
    pub delta_fg: Color,
    pub toast_info: Color,
    pub toast_success: Color,
    pub toast_warn: Color,
    pub toast_error: Color,
}

impl ThemePalette {
    /// Returns `true` when `NO_COLOR` is set to a non-empty value (per https://no-color.org).
    pub fn is_no_color_enabled() -> bool {
        std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty())
    }

    /// Monochrome palette using exclusively `Color::Reset` (zero ANSI color codes),
    /// relying on `BOLD`, `REVERSED`, and `DIM` modifiers for visual hierarchy.
    pub fn no_color() -> Self {
        Self {
            surface_bg: Color::Reset,
            panel_bg: Color::Reset,
            header_bg: Color::Reset,
            header_fg: Color::Reset,
            border: Color::Reset,
            border_focus: Color::Reset,
            title: Color::Reset,
            accent: Color::Reset,
            cursor_bg: Color::Reset,
            tab_active_bg: Color::Reset,
            tab_active_fg: Color::Reset,
            pill_bg: Color::Reset,
            text_primary: Color::Reset,
            text_secondary: Color::Reset,
            text_muted: Color::Reset,
            level_error_fg: Color::Reset,
            level_error_bg: Color::Reset,
            level_warn_fg: Color::Reset,
            level_warn_bg: Color::Reset,
            level_error: Color::Reset,
            level_warn: Color::Reset,
            level_info: Color::Reset,
            level_debug: Color::Reset,
            level_verbose: Color::Reset,
            msg_error: Color::Reset,
            msg_warn: Color::Reset,
            msg_default: Color::Reset,
            msg_verbose: Color::Reset,
            tag_fg: Color::Reset,
            tag_colors: [Color::Reset; 10],
            match_bg: Color::Reset,
            match_fg: Color::Reset,
            bookmark_fg: Color::Reset,
            multiselect_fg: Color::Reset,
            repeat_badge_fg: Color::Reset,
            delta_fg: Color::Reset,
            toast_info: Color::Reset,
            toast_success: Color::Reset,
            toast_warn: Color::Reset,
            toast_error: Color::Reset,
        }
    }

    /// Returns `true` if this palette is the monochrome `NO_COLOR` palette.
    pub fn is_monochrome(&self) -> bool {
        self.accent == Color::Reset && self.level_error == Color::Reset
    }

    pub fn for_theme(theme: ThemeName) -> Self {
        if Self::is_no_color_enabled() {
            return Self::no_color();
        }
        match theme {
            // Catppuccin Mocha / Tokyo Night-inspired calm dark theme
            ThemeName::Dark => Self {
                surface_bg: Color::Rgb(24, 24, 37),
                panel_bg: Color::Rgb(30, 30, 46),
                header_bg: Color::Rgb(24, 24, 37),
                header_fg: Color::Rgb(205, 214, 244),
                border: Color::Rgb(69, 71, 90),
                border_focus: Color::Rgb(137, 180, 250),
                title: Color::Rgb(137, 180, 250),
                accent: Color::Rgb(137, 220, 235),
                cursor_bg: Color::Rgb(49, 50, 68),
                tab_active_bg: Color::Rgb(137, 180, 250),
                tab_active_fg: Color::Rgb(17, 17, 27),
                pill_bg: Color::Rgb(49, 50, 68),
                text_primary: Color::Rgb(205, 214, 244),
                text_secondary: Color::Rgb(166, 173, 200),
                text_muted: Color::Rgb(108, 112, 134),
                level_error_fg: Color::Rgb(17, 17, 27),
                level_error_bg: Color::Rgb(243, 139, 168),
                level_warn_fg: Color::Rgb(17, 17, 27),
                level_warn_bg: Color::Rgb(249, 226, 175),
                level_error: Color::Rgb(243, 139, 168),
                level_warn: Color::Rgb(249, 226, 175),
                level_info: Color::Rgb(166, 227, 161),
                level_debug: Color::Rgb(137, 220, 235),
                level_verbose: Color::Rgb(108, 112, 134),
                msg_error: Color::Rgb(243, 139, 168),
                msg_warn: Color::Rgb(249, 226, 175),
                msg_default: Color::Rgb(205, 214, 244),
                msg_verbose: Color::Rgb(147, 153, 178),
                tag_fg: Color::Rgb(137, 220, 235),
                tag_colors: [
                    Color::Rgb(180, 190, 254), // lavender
                    Color::Rgb(137, 220, 235), // sky
                    Color::Rgb(116, 199, 236), // sapphire
                    Color::Rgb(148, 226, 213), // teal
                    Color::Rgb(166, 227, 161), // green
                    Color::Rgb(250, 179, 135), // peach
                    Color::Rgb(242, 205, 205), // flamingo
                    Color::Rgb(203, 166, 247), // mauve
                    Color::Rgb(245, 194, 231), // pink
                    Color::Rgb(249, 226, 175), // yellow
                ],
                match_bg: Color::Rgb(249, 226, 175),
                match_fg: Color::Rgb(17, 17, 27),
                bookmark_fg: Color::Rgb(245, 194, 231),
                multiselect_fg: Color::Rgb(250, 179, 135),
                repeat_badge_fg: Color::Rgb(203, 166, 247),
                delta_fg: Color::Rgb(148, 226, 213),
                toast_info: Color::Rgb(137, 220, 235),
                toast_success: Color::Rgb(166, 227, 161),
                toast_warn: Color::Rgb(249, 226, 175),
                toast_error: Color::Rgb(243, 139, 168),
            },
            // Catppuccin Latte-inspired light theme
            ThemeName::Light => Self {
                surface_bg: Color::Rgb(230, 233, 239),
                panel_bg: Color::Rgb(239, 241, 245),
                header_bg: Color::Rgb(230, 233, 239),
                header_fg: Color::Rgb(76, 79, 105),
                border: Color::Rgb(172, 176, 190),
                border_focus: Color::Rgb(30, 102, 245),
                title: Color::Rgb(30, 102, 245),
                accent: Color::Rgb(4, 165, 229),
                cursor_bg: Color::Rgb(204, 208, 218),
                tab_active_bg: Color::Rgb(30, 102, 245),
                tab_active_fg: Color::Rgb(239, 241, 245),
                pill_bg: Color::Rgb(204, 208, 218),
                text_primary: Color::Rgb(76, 79, 105),
                text_secondary: Color::Rgb(92, 95, 119),
                text_muted: Color::Rgb(140, 143, 161),
                level_error_fg: Color::Rgb(255, 255, 255),
                level_error_bg: Color::Rgb(210, 15, 57),
                level_warn_fg: Color::Rgb(255, 255, 255),
                level_warn_bg: Color::Rgb(223, 142, 29),
                level_error: Color::Rgb(210, 15, 57),
                level_warn: Color::Rgb(223, 142, 29),
                level_info: Color::Rgb(64, 160, 43),
                level_debug: Color::Rgb(4, 165, 229),
                level_verbose: Color::Rgb(140, 143, 161),
                msg_error: Color::Rgb(210, 15, 57),
                msg_warn: Color::Rgb(190, 110, 10),
                msg_default: Color::Rgb(76, 79, 105),
                msg_verbose: Color::Rgb(124, 127, 147),
                tag_fg: Color::Rgb(30, 102, 245),
                tag_colors: [
                    Color::Rgb(114, 135, 253),
                    Color::Rgb(4, 165, 229),
                    Color::Rgb(32, 159, 181),
                    Color::Rgb(23, 146, 153),
                    Color::Rgb(64, 160, 43),
                    Color::Rgb(254, 100, 11),
                    Color::Rgb(221, 120, 120),
                    Color::Rgb(136, 57, 239),
                    Color::Rgb(234, 118, 203),
                    Color::Rgb(223, 142, 29),
                ],
                match_bg: Color::Rgb(223, 142, 29),
                match_fg: Color::Rgb(255, 255, 255),
                bookmark_fg: Color::Rgb(234, 118, 203),
                multiselect_fg: Color::Rgb(254, 100, 11),
                repeat_badge_fg: Color::Rgb(136, 57, 239),
                delta_fg: Color::Rgb(23, 146, 153),
                toast_info: Color::Rgb(30, 102, 245),
                toast_success: Color::Rgb(64, 160, 43),
                toast_warn: Color::Rgb(223, 142, 29),
                toast_error: Color::Rgb(210, 15, 57),
            },
            // High-contrast accessible palette
            ThemeName::HighContrast => Self {
                surface_bg: Color::Black,
                panel_bg: Color::Black,
                header_bg: Color::Black,
                header_fg: Color::White,
                border: Color::White,
                border_focus: Color::LightYellow,
                title: Color::LightCyan,
                accent: Color::LightYellow,
                cursor_bg: Color::Blue,
                tab_active_bg: Color::LightYellow,
                tab_active_fg: Color::Black,
                pill_bg: Color::DarkGray,
                text_primary: Color::White,
                text_secondary: Color::White,
                text_muted: Color::Gray,
                level_error_fg: Color::White,
                level_error_bg: Color::Red,
                level_warn_fg: Color::Black,
                level_warn_bg: Color::LightYellow,
                level_error: Color::LightRed,
                level_warn: Color::LightYellow,
                level_info: Color::LightGreen,
                level_debug: Color::LightCyan,
                level_verbose: Color::Gray,
                msg_error: Color::LightRed,
                msg_warn: Color::LightYellow,
                msg_default: Color::White,
                msg_verbose: Color::White,
                tag_fg: Color::LightCyan,
                tag_colors: [
                    Color::LightCyan,
                    Color::LightGreen,
                    Color::LightYellow,
                    Color::LightMagenta,
                    Color::LightBlue,
                    Color::Cyan,
                    Color::Green,
                    Color::Yellow,
                    Color::Magenta,
                    Color::White,
                ],
                match_bg: Color::LightYellow,
                match_fg: Color::Black,
                bookmark_fg: Color::LightMagenta,
                multiselect_fg: Color::LightYellow,
                repeat_badge_fg: Color::LightMagenta,
                delta_fg: Color::LightCyan,
                toast_info: Color::LightCyan,
                toast_success: Color::LightGreen,
                toast_warn: Color::LightYellow,
                toast_error: Color::LightRed,
            },
            // Solarized Dark palette
            ThemeName::Solarized => Self {
                surface_bg: Color::Rgb(0, 43, 54),
                panel_bg: Color::Rgb(0, 43, 54),
                header_bg: Color::Rgb(0, 43, 54),
                header_fg: Color::Rgb(147, 161, 161),
                border: Color::Rgb(88, 110, 117),
                border_focus: Color::Rgb(38, 139, 210),
                title: Color::Rgb(38, 139, 210),
                accent: Color::Rgb(42, 161, 152),
                cursor_bg: Color::Rgb(7, 54, 66),
                tab_active_bg: Color::Rgb(38, 139, 210),
                tab_active_fg: Color::Rgb(0, 43, 54),
                pill_bg: Color::Rgb(7, 54, 66),
                text_primary: Color::Rgb(147, 161, 161),
                text_secondary: Color::Rgb(131, 148, 150),
                text_muted: Color::Rgb(88, 110, 117),
                level_error_fg: Color::Rgb(253, 246, 227),
                level_error_bg: Color::Rgb(220, 50, 47),
                level_warn_fg: Color::Rgb(0, 43, 54),
                level_warn_bg: Color::Rgb(181, 137, 0),
                level_error: Color::Rgb(220, 50, 47),
                level_warn: Color::Rgb(181, 137, 0),
                level_info: Color::Rgb(133, 153, 0),
                level_debug: Color::Rgb(42, 161, 152),
                level_verbose: Color::Rgb(88, 110, 117),
                msg_error: Color::Rgb(220, 50, 47),
                msg_warn: Color::Rgb(181, 137, 0),
                msg_default: Color::Rgb(147, 161, 161),
                msg_verbose: Color::Rgb(101, 123, 131),
                tag_fg: Color::Rgb(38, 139, 210),
                tag_colors: [
                    Color::Rgb(38, 139, 210),
                    Color::Rgb(42, 161, 152),
                    Color::Rgb(133, 153, 0),
                    Color::Rgb(181, 137, 0),
                    Color::Rgb(203, 75, 22),
                    Color::Rgb(211, 54, 130),
                    Color::Rgb(108, 113, 196),
                    Color::Rgb(42, 161, 152),
                    Color::Rgb(38, 139, 210),
                    Color::Rgb(133, 153, 0),
                ],
                match_bg: Color::Rgb(181, 137, 0),
                match_fg: Color::Rgb(0, 43, 54),
                bookmark_fg: Color::Rgb(211, 54, 130),
                multiselect_fg: Color::Rgb(203, 75, 22),
                repeat_badge_fg: Color::Rgb(108, 113, 196),
                delta_fg: Color::Rgb(42, 161, 152),
                toast_info: Color::Rgb(38, 139, 210),
                toast_success: Color::Rgb(133, 153, 0),
                toast_warn: Color::Rgb(181, 137, 0),
                toast_error: Color::Rgb(220, 50, 47),
            },
        }
    }

    /// Deterministically maps a logcat tag to a pleasant pastel color (`pidcat`-style).
    pub fn tag_color(&self, tag: &str) -> Color {
        const FNV_OFFSET: u64 = 0xcbf29ce484222325;
        const FNV_PRIME: u64 = 0x00000100000001b3;
        let mut h = FNV_OFFSET;
        for b in tag.as_bytes() {
            h ^= u64::from(*b);
            h = h.wrapping_mul(FNV_PRIME);
        }
        self.tag_colors[(h as usize) % self.tag_colors.len()]
    }

    /// Crisp pill style for `E`/`F`/`W`, and clean colored badge for `I`/`D`/`V`.
    pub fn level_badge_style(&self, level: LogLevel, is_cursor: bool) -> Style {
        if self.is_monochrome() {
            return match level {
                LogLevel::Error | LogLevel::Fatal => {
                    Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED)
                }
                LogLevel::Warning => Style::default().add_modifier(Modifier::REVERSED),
                LogLevel::Info => Style::default().add_modifier(Modifier::BOLD),
                LogLevel::Debug => Style::default(),
                LogLevel::Verbose | LogLevel::Unknown => {
                    Style::default().add_modifier(Modifier::DIM)
                }
            };
        }
        let base = if is_cursor {
            Style::default().bg(self.cursor_bg)
        } else {
            Style::default()
        };
        match level {
            LogLevel::Error | LogLevel::Fatal => Style::default()
                .fg(self.level_error_fg)
                .bg(self.level_error_bg)
                .add_modifier(Modifier::BOLD),
            LogLevel::Warning => Style::default()
                .fg(self.level_warn_fg)
                .bg(self.level_warn_bg)
                .add_modifier(Modifier::BOLD),
            LogLevel::Info => base.fg(self.level_info).add_modifier(Modifier::BOLD),
            LogLevel::Debug => base.fg(self.level_debug),
            LogLevel::Verbose | LogLevel::Unknown => base.fg(if is_cursor {
                self.text_secondary
            } else {
                self.level_verbose
            }),
        }
    }

    pub fn message_base_style(&self, level: LogLevel, is_cursor: bool) -> Style {
        if self.is_monochrome() {
            return match level {
                LogLevel::Error | LogLevel::Fatal => Style::default().add_modifier(Modifier::BOLD),
                LogLevel::Verbose if !is_cursor => Style::default().add_modifier(Modifier::DIM),
                _ => Style::default(),
            };
        }
        let base = if is_cursor {
            Style::default().bg(self.cursor_bg)
        } else {
            Style::default()
        };
        match level {
            LogLevel::Error | LogLevel::Fatal => base.fg(self.msg_error),
            LogLevel::Warning => base.fg(self.msg_warn),
            LogLevel::Verbose => base.fg(if is_cursor {
                self.text_primary
            } else {
                self.msg_verbose
            }),
            _ => base.fg(self.msg_default),
        }
    }

    pub fn match_highlight_style(&self) -> Style {
        if self.is_monochrome() {
            return Style::default().add_modifier(Modifier::BOLD | Modifier::REVERSED);
        }
        Style::default()
            .bg(self.match_bg)
            .fg(self.match_fg)
            .add_modifier(Modifier::BOLD)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_color_palette_uses_only_color_reset_and_monochrome_modifiers() {
        let p = ThemePalette::no_color();
        assert!(p.is_monochrome());
        let fields = [
            p.surface_bg,
            p.panel_bg,
            p.header_bg,
            p.header_fg,
            p.border,
            p.border_focus,
            p.title,
            p.accent,
            p.cursor_bg,
            p.tab_active_bg,
            p.tab_active_fg,
            p.pill_bg,
            p.text_primary,
            p.text_secondary,
            p.text_muted,
            p.level_error_fg,
            p.level_error_bg,
            p.level_warn_fg,
            p.level_warn_bg,
            p.level_error,
            p.level_warn,
            p.level_info,
            p.level_debug,
            p.level_verbose,
            p.msg_error,
            p.msg_warn,
            p.msg_default,
            p.msg_verbose,
            p.tag_fg,
            p.match_bg,
            p.match_fg,
            p.bookmark_fg,
            p.multiselect_fg,
            p.repeat_badge_fg,
            p.delta_fg,
            p.toast_info,
            p.toast_success,
            p.toast_warn,
            p.toast_error,
        ];
        assert!(fields.iter().all(|c| *c == Color::Reset));
        assert!(p.tag_colors.iter().all(|c| *c == Color::Reset));
        assert_eq!(p.tag_color("ActivityManager"), Color::Reset);

        let err = p.level_badge_style(LogLevel::Error, false);
        assert!(err.add_modifier.contains(Modifier::BOLD));
        assert!(err.add_modifier.contains(Modifier::REVERSED));
        assert_eq!(err.fg, None);
        assert_eq!(err.bg, None);

        let verb = p.level_badge_style(LogLevel::Verbose, false);
        assert!(verb.add_modifier.contains(Modifier::DIM));

        let hl = p.match_highlight_style();
        assert!(hl.add_modifier.contains(Modifier::REVERSED));
        assert!(hl.add_modifier.contains(Modifier::BOLD));
    }
}
