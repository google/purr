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

//! System I/O utilities: native & OSC-52 clipboard (with tmux/screen DCS wrapping),
//! safe external editor launch (no shell `eval`), secure 0600 XDG query history,
//! filtered log export (`Plain` and `Jsonl`), and offline file / `.gz` / `bugreport-*.zip` /
//! stdin log readers.
//!
//! Owned by the `sysio` worker.

mod clipboard;
mod editor;
mod export;
mod history;

pub use clipboard::{
    copy_to_clipboard, format_osc52, format_osc52_checked, MAX_OSC52_SEQUENCE_BYTES,
};
pub use editor::{open_in_editor, open_in_editor_at_line};
pub use export::{
    export_logs, export_logs_to_path, export_logs_to_path_with_format, export_logs_with_format,
    read_logs_from_file, read_logs_from_reader, MAX_DECOMPRESSED_BYTES,
};
pub use history::QueryHistory;
