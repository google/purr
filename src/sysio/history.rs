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

//! Secure persistent XDG query history with `0700` directory and `0600` atomic file writes.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};

static SAVE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Persistent query history backed by an XDG file with strict `0600` permissions on Unix.
///
/// Entries are ordered **newest-first** (index `0` is the most recently pushed query).
#[derive(Debug, Clone)]
pub struct QueryHistory {
    path: PathBuf,
    max_entries: usize,
    entries: Vec<String>,
}

impl QueryHistory {
    /// Loads existing history from `path` (or initializes an empty history if missing).
    ///
    /// Lines are trimmed, empty lines are ignored, and exact duplicate entries are deduplicated
    /// while preserving order (first/newest occurrence wins).
    pub fn load(path: &Path, max_entries: usize) -> Result<Self> {
        let mut entries = Vec::new();
        match std::fs::read_to_string(path) {
            Ok(contents) => {
                let mut seen = HashSet::new();
                for line in contents.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if seen.insert(trimmed.to_owned()) {
                        entries.push(trimmed.to_owned());
                        if entries.len() >= max_entries {
                            break;
                        }
                    }
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("failed to read query history {}", path.display()));
            }
        }

        if max_entries == 0 {
            entries.clear();
        }

        Ok(Self {
            path: path.to_path_buf(),
            max_entries,
            entries,
        })
    }

    /// Persists history atomically, creating parent directories (`0700` on Unix) and writing a
    /// `0600` temporary file in the same directory before renaming into place.
    pub fn save(&self) -> Result<()> {
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));

        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create history directory {}", parent.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let temp_dir = std::env::temp_dir();
            let is_shared_dir = parent == temp_dir
                || parent == Path::new(".")
                || parent == Path::new("/tmp")
                || parent == Path::new("/var/tmp");
            if !is_shared_dir {
                let dir_perms = std::fs::Permissions::from_mode(0o700);
                std::fs::set_permissions(parent, dir_perms).with_context(|| {
                    format!(
                        "failed to set 0700 permissions on history directory {}",
                        parent.display()
                    )
                })?;
            }
        }

        let tmp_path = self.create_atomic_temp_file(parent)?;
        if let Err(err) = std::fs::rename(&tmp_path, &self.path) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err).with_context(|| {
                format!(
                    "failed to atomically replace query history {}",
                    self.path.display()
                )
            });
        }
        Ok(())
    }

    fn create_atomic_temp_file(&self, parent: &Path) -> Result<PathBuf> {
        let pid = std::process::id();
        for _ in 0..128 {
            let seq = SAVE_COUNTER.fetch_add(1, Ordering::Relaxed);
            let tmp_path = parent.join(format!(".purr-history-{pid}-{seq}.tmp"));

            let mut opts = OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }

            match opts.open(&tmp_path) {
                Ok(mut file) => {
                    let write_res = (|| -> std::io::Result<()> {
                        for entry in &self.entries {
                            file.write_all(entry.as_bytes())?;
                            file.write_all(b"\n")?;
                        }
                        file.flush()?;
                        file.sync_all()?;
                        Ok(())
                    })();

                    if let Err(err) = write_res {
                        let _ = std::fs::remove_file(&tmp_path);
                        return Err(err).context("failed to write temporary history file");
                    }

                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perms = std::fs::Permissions::from_mode(0o600);
                        if let Err(err) = std::fs::set_permissions(&tmp_path, perms) {
                            let _ = std::fs::remove_file(&tmp_path);
                            return Err(err)
                                .context("failed to set 0600 permissions on history file");
                        }
                    }

                    return Ok(tmp_path);
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(err).with_context(|| {
                        format!(
                            "failed to create temporary history file in {}",
                            parent.display()
                        )
                    });
                }
            }
        }
        bail!(
            "failed to allocate unique temporary history file in {}",
            parent.display()
        )
    }

    /// Inserts a non-empty query at index `0` (most-recent position), deduplicating any prior
    /// exact occurrence (never using regex matching) and enforcing `max_entries`.
    pub fn push(&mut self, query: String) {
        if self.max_entries == 0 {
            return;
        }
        // Normalize embedded line breaks so the newline-delimited file stays well-formed.
        let cleaned = query.replace(['\r', '\n'], " ");
        let trimmed = cleaned.trim();
        if trimmed.is_empty() {
            return;
        }

        // Exact string equality (never regex) so queries like `[foo.*` work safely.
        self.entries.retain(|existing| existing != trimmed);
        self.entries.insert(0, trimmed.to_owned());
        self.entries.truncate(self.max_entries);
    }

    /// Returns stored queries ordered from newest (`index 0`) to oldest.
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Returns the backing file path for this query history.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_missing_file_returns_empty_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nonexistent").join("history.txt");
        let hist = QueryHistory::load(&path, 500).unwrap();
        assert!(hist.entries().is_empty());
        assert_eq!(hist.path(), path);
    }

    #[test]
    fn push_trims_ignores_empty_dedups_and_caps() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.txt");
        let mut hist = QueryHistory::load(&path, 3).unwrap();

        hist.push("   ".to_owned());
        assert!(hist.entries().is_empty());

        hist.push("first".to_owned());
        hist.push("second".to_owned());
        hist.push("third".to_owned());
        assert_eq!(hist.entries(), &["third", "second", "first"]);

        // Move-to-top deduplication.
        hist.push("  first  ".to_owned());
        assert_eq!(hist.entries(), &["first", "third", "second"]);

        // Cap enforcement drops oldest.
        hist.push("fourth".to_owned());
        assert_eq!(hist.entries(), &["fourth", "first", "third"]);
    }

    #[test]
    fn deduplication_handles_regex_metacharacters_literally() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("history.txt");
        let mut hist = QueryHistory::load(&path, 500).unwrap();

        // Broken regexes and regex metacharacters must never panic or match other entries.
        hist.push("[foo.*".to_owned());
        hist.push("foo123".to_owned());
        hist.push("a(b+\\".to_owned());
        hist.push("[foo.*".to_owned());

        assert_eq!(hist.entries(), &["[foo.*", "a(b+\\", "foo123"]);

        hist.save().unwrap();
        let reloaded = QueryHistory::load(&path, 500).unwrap();
        assert_eq!(reloaded.entries(), hist.entries());
    }

    #[cfg(unix)]
    #[test]
    fn save_sets_0700_dir_and_0600_file_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let subdir = dir.path().join("purr_state");
        let path = subdir.join("history.txt");

        let mut hist = QueryHistory::load(&path, 500).unwrap();
        hist.push("tag:ActivityManager".to_owned());
        hist.save().unwrap();

        let dir_mode = std::fs::metadata(&subdir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let file_mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);
    }
}
