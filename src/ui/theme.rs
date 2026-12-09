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

//! Color themes (`Dark`, `Light`, `HighContrast`, `Solarized`) for the `purr` TUI.

use ratatui::style::{Color, Modifier, Style};

use crate::model::{LogLevel, ThemeName};

/// Complete semantic color palette derived from [`ThemeName`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePalette {
    pub header_bg: Color,
    pub header_fg: Color,
    pub border: Color,
    pub title: Color,
    pub accent: Color,
    pub cursor_bg: Color,
    pub text_primary: Color,
    pub text_muted: Color,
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
    pub fn for_theme(theme: ThemeName) -> Self {
        match theme {
            ThemeName::Dark => Self {
                header_bg: Color::Black,
                header_fg: Color::White,
                border: Color::DarkGray,
                title: Color::Cyan,
                accent: Color::Cyan,
                cursor_bg: Color::DarkGray,
                text_primary: Color::White,
                text_muted: Color::DarkGray,
                level_error: Color::Red,
                level_warn: Color::Yellow,
                level_info: Color::Green,
                level_debug: Color::Cyan,
                level_verbose: Color::DarkGray,
                msg_error: Color::LightRed,
                msg_warn: Color::LightYellow,
                msg_default: Color::White,
                msg_verbose: Color::Gray,
                tag_fg: Color::Cyan,
                match_bg: Color::Yellow,
                match_fg: Color::Black,
                bookmark_fg: Color::LightMagenta,
                multiselect_fg: Color::LightYellow,
                repeat_badge_fg: Color::Magenta,
                delta_fg: Color::Blue,
                toast_info: Color::Cyan,
                toast_success: Color::Green,
                toast_warn: Color::Yellow,
                toast_error: Color::Red,
            },
            ThemeName::Light => Self {
                header_bg: Color::Gray,
                header_fg: Color::Black,
                border: Color::DarkGray,
                title: Color::Blue,
                accent: Color::Blue,
                cursor_bg: Color::Gray,
                text_primary: Color::Black,
                text_muted: Color::DarkGray,
                level_error: Color::Red,
                level_warn: Color::Magenta,
                level_info: Color::Green,
                level_debug: Color::Blue,
                level_verbose: Color::DarkGray,
                msg_error: Color::Red,
                msg_warn: Color::Magenta,
                msg_default: Color::Black,
                msg_verbose: Color::DarkGray,
                tag_fg: Color::Blue,
                match_bg: Color::Yellow,
                match_fg: Color::Black,
                bookmark_fg: Color::Magenta,
                multiselect_fg: Color::Blue,
                repeat_badge_fg: Color::Magenta,
                delta_fg: Color::DarkGray,
                toast_info: Color::Blue,
                toast_success: Color::Green,
                toast_warn: Color::Magenta,
                toast_error: Color::Red,
            },
            ThemeName::HighContrast => Self {
                header_bg: Color::Black,
                header_fg: Color::White,
                border: Color::White,
                title: Color::LightCyan,
                accent: Color::LightYellow,
                cursor_bg: Color::Blue,
                text_primary: Color::White,
                text_muted: Color::Gray,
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
            ThemeName::Solarized => Self {
                header_bg: Color::Rgb(0, 43, 54),
                header_fg: Color::Rgb(147, 161, 161),
                border: Color::Rgb(88, 110, 117),
                title: Color::Rgb(38, 139, 210),
                accent: Color::Rgb(42, 161, 152),
                cursor_bg: Color::Rgb(7, 54, 66),
                text_primary: Color::Rgb(131, 148, 150),
                text_muted: Color::Rgb(88, 110, 117),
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

    pub fn level_badge_style(&self, level: LogLevel, is_cursor: bool) -> Style {
        let base = if is_cursor {
            Style::default().bg(self.cursor_bg)
        } else {
            Style::default()
        };
        match level {
            LogLevel::Error | LogLevel::Fatal => {
                base.fg(self.level_error).add_modifier(Modifier::BOLD)
            }
            LogLevel::Warning => base.fg(self.level_warn).add_modifier(Modifier::BOLD),
            LogLevel::Info => base.fg(self.level_info),
            LogLevel::Debug => base.fg(self.level_debug),
            LogLevel::Verbose | LogLevel::Unknown => base.fg(if is_cursor {
                self.text_primary
            } else {
                self.level_verbose
            }),
        }
    }

    pub fn message_base_style(&self, level: LogLevel, is_cursor: bool) -> Style {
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
        Style::default()
            .bg(self.match_bg)
            .fg(self.match_fg)
            .add_modifier(Modifier::BOLD)
    }
}
