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

//! High-performance log ring buffer, O(1) Unique Mode deduplication, structured & fuzzy query
//! engine (`nucleo-matcher`), sorting, in-memory trim/untrim, and O(1) context window lookup.

mod query;

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};

use nucleo_matcher::pattern::{Atom, AtomKind, CaseMatching, Normalization};
use nucleo_matcher::{Config, Matcher, Utf32Str};

use crate::model::{
    strip_ansi_and_controls, LogEntry, LogLevel, SortMode, StoreStats, StreamMode, TagStat,
};

pub use query::{add_tag_to_query, parse_query, toggle_negated_tag_in_query};

/// Default ring-buffer capacity when none is explicitly configured.
pub const DEFAULT_MAX_LINES: usize = 1_000_000;

/// A single filtered result referencing an entry in [`LogStore`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MatchedEntry {
    /// Entry's monotonic ID.
    pub entry_id: u64,
    /// Current index inside [`LogStore`].
    pub store_index: usize,
    /// Fuzzy/relevance score (higher is more relevant).
    pub score: u32,
    /// Number of occurrences in the filtered slice when Unique Mode is active (1 otherwise).
    pub repeat_count: u32,
}

/// Individual clause parsed from the user's query string.
#[derive(Debug, Clone)]
pub enum QueryTerm {
    /// Opt-in fuzzy match (`~term`, scored with `nucleo-matcher`).
    Fuzzy(String),
    /// Case-insensitive exact substring match (default for bare terms, `'term`, or `"phrase"`).
    Exact(String),
    /// Case-insensitive prefix anchor (`^prefix`).
    Prefix(String),
    /// Case-insensitive suffix anchor (`suffix$`).
    Suffix(String),
    /// Case-insensitive full-string anchor (`^exact$`).
    ExactFull(String),
    /// Tag filter (`tag:ActivityManager`).
    Tag(String),
    /// Process ID filter (`pid:1234`).
    Pid(u32),
    /// Thread ID filter (`tid:5678`).
    Tid(u32),
    /// Minimum log level filter (`level:E` / `level:warn` / `>=W`).
    Level(LogLevel),
    /// Compiled regular expression (`/pattern/`).
    Regex(regex::Regex),
}

/// A parsed query clause with optional negation (`!term`).
#[derive(Debug, Clone)]
pub struct QueryClause {
    pub negated: bool,
    pub term: QueryTerm,
}

/// Structured representation of a user's search query.
#[derive(Debug, Clone, Default)]
pub struct ParsedQuery {
    pub raw: String,
    pub clauses: Vec<QueryClause>,
    /// Non-fatal parse diagnostics (e.g. invalid regex syntax) to surface cleanly in UI.
    pub error: Option<String>,
    /// CNF AND-of-ORs groups (populated when `|` separates clauses; e.g. `a | b !c` =>
    /// `[[a, b], [!c]]`, matching v2 `fzf --exact` precedence).
    pub(crate) and_groups: Vec<Vec<QueryClause>>,
}

/// Filtering and view parameters applied when querying [`LogStore`].
#[derive(Debug, Clone)]
pub struct FilterOptions {
    pub stream_mode: StreamMode,
    pub unique_mode: bool,
    pub sort_mode: SortMode,
    pub package_pids: Option<Vec<u32>>,
    /// When set (Ctrl-T), only entries with `entry.id >= trim_after_id` are returned.
    pub trim_after_id: Option<u64>,
}

impl Default for FilterOptions {
    fn default() -> Self {
        Self {
            stream_mode: StreamMode::Verbose,
            unique_mode: false,
            sort_mode: SortMode::Chronological,
            package_pids: None,
            trim_after_id: None,
        }
    }
}

/// Bounded in-memory ring buffer storing log entries with O(1) ID lookup and O(1) dedup counts.
#[derive(Debug)]
pub struct LogStore {
    entries: VecDeque<LogEntry>,
    max_lines: usize,
    next_id: u64,
    /// O(1) map from `dedup_hash` to its live occurrence count in `entries`.
    dedup_counts: HashMap<u64, usize>,
    /// O(1) per-level counts indexed by [`LogLevel::index`].
    level_counts: [usize; LogLevel::COUNT],
    /// O(1) per-tag occurrence counts for the Live Stats & Noisy-Tag Inspector (`F8`).
    tag_counts: HashMap<String, usize>,
}

impl Default for LogStore {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_LINES)
    }
}

impl LogStore {
    pub fn new(max_lines: usize) -> Self {
        let cap = max_lines.max(1);
        Self {
            entries: VecDeque::with_capacity(cap.min(65_536)),
            max_lines: cap,
            next_id: 1,
            dedup_counts: HashMap::new(),
            level_counts: [0; LogLevel::COUNT],
            tag_counts: HashMap::new(),
        }
    }

    /// Appends a single entry, assigning its monotonic ID and evicting the oldest if full.
    pub fn push(&mut self, mut entry: LogEntry) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        entry.id = id;

        if self.entries.len() == self.max_lines {
            if let Some(evicted) = self.entries.pop_front() {
                if let Some(count) = self.dedup_counts.get_mut(&evicted.dedup_hash) {
                    *count -= 1;
                    if *count == 0 {
                        self.dedup_counts.remove(&evicted.dedup_hash);
                    }
                }
                self.level_counts[evicted.level.index()] =
                    self.level_counts[evicted.level.index()].saturating_sub(1);
                if !evicted.tag.is_empty() {
                    if let Some(count) = self.tag_counts.get_mut(&evicted.tag) {
                        *count -= 1;
                        if *count == 0 {
                            self.tag_counts.remove(&evicted.tag);
                        }
                    }
                }
            }
        }

        *self.dedup_counts.entry(entry.dedup_hash).or_insert(0) += 1;
        self.level_counts[entry.level.index()] += 1;
        if !entry.tag.is_empty() {
            if let Some(count) = self.tag_counts.get_mut(&entry.tag) {
                *count += 1;
            } else {
                self.tag_counts.insert(entry.tag.clone(), 1);
            }
        }
        self.entries.push_back(entry);
        id
    }

    /// Appends a batch of entries in order.
    pub fn push_batch(&mut self, entries: Vec<LogEntry>) {
        for entry in entries {
            self.push(entry);
        }
    }

    /// Clears all entries and resets deduplication and stats indexes.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.dedup_counts.clear();
        self.level_counts = [0; LogLevel::COUNT];
        self.tag_counts.clear();
    }

    /// Returns a real-time statistics snapshot (`F8` Live Stats & Noisy-Tag Inspector),
    /// with `top_tags` sorted descending by count and tie-broken alphabetically.
    pub fn stats(&self, top_n: usize) -> StoreStats {
        let mut tags: Vec<(&String, usize)> = self
            .tag_counts
            .iter()
            .map(|(tag, &count)| (tag, count))
            .collect();
        tags.sort_unstable_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));

        let top_tags = tags
            .into_iter()
            .take(top_n)
            .map(|(tag, count)| TagStat {
                tag: tag.clone(),
                count,
            })
            .collect();

        StoreStats {
            total: self.entries.len(),
            max_lines: self.max_lines,
            level_counts: self.level_counts,
            unique_templates: self.dedup_counts.len(),
            top_tags,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn max_lines(&self) -> usize {
        self.max_lines
    }

    /// Returns the ID of the most recently inserted entry, if the store is non-empty.
    pub fn latest_id(&self) -> Option<u64> {
        self.entries.back().map(|e| e.id)
    }

    /// O(1) conversion from a monotonic entry ID to its current index in the deque.
    #[inline]
    pub fn id_to_index(&self, id: u64) -> Option<usize> {
        let first_id = self.entries.front()?.id;
        let offset = id.checked_sub(first_id)?;
        let idx = usize::try_from(offset).ok()?;
        (idx < self.entries.len()).then_some(idx)
    }

    /// O(1) lookup by monotonic entry ID.
    pub fn get_by_id(&self, id: u64) -> Option<&LogEntry> {
        self.id_to_index(id).and_then(|idx| self.entries.get(idx))
    }

    /// O(1) lookup by current deque index.
    pub fn get_by_index(&self, idx: usize) -> Option<&LogEntry> {
        self.entries.get(idx)
    }

    /// Finds the first entry ID whose timestamp is lexicographically `>= timestamp`.
    /// Useful for in-memory timestamp-based trimming without restarting `adb`.
    pub fn find_id_at_or_after_timestamp(&self, timestamp: &str) -> Option<u64> {
        self.entries
            .iter()
            .find(|e| e.timestamp.as_deref().is_some_and(|ts| ts >= timestamp))
            .map(|e| e.id)
    }

    /// Convenience wrapper around [`LogStore::filter`] that trims entries before
    /// `trim_since_timestamp` using in-memory timestamp comparison.
    pub fn filter_since_timestamp(
        &self,
        query: &ParsedQuery,
        options: &FilterOptions,
        trim_since_timestamp: Option<&str>,
    ) -> Vec<MatchedEntry> {
        let Some(ts) = trim_since_timestamp else {
            return self.filter(query, options);
        };
        let Some(ts_id) = self.find_id_at_or_after_timestamp(ts) else {
            return Vec::new();
        };
        let mut effective = options.clone();
        effective.trim_after_id = Some(
            effective
                .trim_after_id
                .map_or(ts_id, |existing| existing.max(ts_id)),
        );
        self.filter(query, &effective)
    }

    /// Filters and optionally deduplicates & sorts entries according to `query` and `options`.
    pub fn filter(&self, query: &ParsedQuery, options: &FilterOptions) -> Vec<MatchedEntry> {
        if self.entries.is_empty() {
            return Vec::new();
        }

        // O(1) trim-start offset calculation via monotonic IDs.
        let start_idx = match options.trim_after_id {
            Some(trim_id) => {
                let first_id = self.entries.front().expect("non-empty").id;
                if trim_id <= first_id {
                    0
                } else {
                    let offset = trim_id - first_id;
                    match usize::try_from(offset) {
                        Ok(idx) if idx < self.entries.len() => idx,
                        _ => return Vec::new(),
                    }
                }
            }
            None => 0,
        };

        // Fast-exit when package PID filter is active with no resolved PIDs.
        let pid_set: Option<HashSet<u32>> = match &options.package_pids {
            Some(pids) if pids.is_empty() => return Vec::new(),
            Some(pids) if pids.len() > 16 => Some(pids.iter().copied().collect()),
            _ => None,
        };
        let pid_slice: Option<&[u32]> = match &options.package_pids {
            Some(pids) if pids.len() <= 16 => Some(pids.as_slice()),
            _ => None,
        };

        // Pre-compile fuzzy atoms once outside the hot loop.
        let use_cnf = !query.and_groups.is_empty();
        let mut has_fuzzy = false;

        let compile_atoms = |clauses: &[QueryClause], has_fuzzy: &mut bool| -> Vec<Option<Atom>> {
            let mut atoms = Vec::with_capacity(clauses.len());
            for clause in clauses {
                if let QueryTerm::Fuzzy(pat) = &clause.term {
                    *has_fuzzy = true;
                    atoms.push(Some(Atom::new(
                        pat,
                        CaseMatching::Smart,
                        Normalization::Smart,
                        AtomKind::Fuzzy,
                        false,
                    )));
                } else {
                    atoms.push(None);
                }
            }
            atoms
        };

        let single_atoms: Vec<Option<Atom>> = if !use_cnf {
            compile_atoms(&query.clauses, &mut has_fuzzy)
        } else {
            Vec::new()
        };
        let cnf_atoms: Vec<Vec<Option<Atom>>> = if use_cnf {
            query
                .and_groups
                .iter()
                .map(|g| compile_atoms(g, &mut has_fuzzy))
                .collect()
        } else {
            Vec::new()
        };

        let mut matcher = if has_fuzzy {
            Some(Matcher::new(Config::DEFAULT))
        } else {
            None
        };
        let mut utf32_buf: Vec<char> = Vec::new();

        let remaining = self.entries.len() - start_idx;
        // Maps dedup_hash -> index in `results` so Unique Mode repeat_count is exact within
        // the active filtered slice (post-trim, post-package, post-level, post-query).
        let mut seen_hashes: Option<HashMap<u64, usize>> = if options.unique_mode {
            Some(HashMap::with_capacity(
                self.dedup_counts.len().min(remaining),
            ))
        } else {
            None
        };

        let mut results: Vec<MatchedEntry> =
            Vec::with_capacity(if query.clauses.is_empty() && !options.unique_mode {
                remaining
            } else {
                remaining.min(1024)
            });

        let has_clauses = !query.clauses.is_empty();
        let relevance_sort = options.sort_mode == SortMode::Relevance && has_clauses;

        for store_index in start_idx..self.entries.len() {
            let entry = &self.entries[store_index];

            // 1. Stream-mode level filter.
            if !entry.level.matches_stream(options.stream_mode) {
                continue;
            }

            // 2. Package PID filter.
            if let Some(pids) = pid_slice {
                match entry.pid {
                    Some(pid) if pids.contains(&pid) => {}
                    _ => continue,
                }
            } else if let Some(ref set) = pid_set {
                match entry.pid {
                    Some(pid) if set.contains(&pid) => {}
                    _ => continue,
                }
            }

            // 3. Query clauses (single AND-group fast path, or CNF AND-of-ORs when `|` is used).
            let total_score: u32 = if !has_clauses {
                0
            } else if !use_cnf {
                match eval_and_clauses(
                    entry,
                    &query.clauses,
                    &single_atoms,
                    relevance_sort,
                    &mut matcher,
                    &mut utf32_buf,
                ) {
                    Some(score) => score,
                    None => continue,
                }
            } else {
                let mut sum_score: u32 = 0;
                let mut all_groups_matched = true;
                for (or_group, atoms) in query.and_groups.iter().zip(cnf_atoms.iter()) {
                    let mut best_branch: Option<u32> = None;
                    for (clause, atom) in or_group.iter().zip(atoms.iter()) {
                        if let Some(score) = eval_single_clause(
                            entry,
                            clause,
                            atom.as_ref(),
                            relevance_sort,
                            &mut matcher,
                            &mut utf32_buf,
                        ) {
                            best_branch = Some(best_branch.map_or(score, |prev| prev.max(score)));
                            if !relevance_sort {
                                break;
                            }
                        }
                    }
                    match best_branch {
                        Some(score) => sum_score = sum_score.saturating_add(score),
                        None => {
                            all_groups_matched = false;
                            break;
                        }
                    }
                }
                if !all_groups_matched {
                    continue;
                }
                sum_score
            };

            // 4. O(1) Unique Mode deduplication with exact filtered-slice repeat counts.
            if let Some(ref mut seen) = seen_hashes {
                if let Some(&existing_idx) = seen.get(&entry.dedup_hash) {
                    let slot = &mut results[existing_idx];
                    slot.repeat_count = slot.repeat_count.saturating_add(1);
                    if relevance_sort && total_score > slot.score {
                        slot.score = total_score;
                    }
                    continue;
                }
                seen.insert(entry.dedup_hash, results.len());
            }

            results.push(MatchedEntry {
                entry_id: entry.id,
                store_index,
                score: total_score,
                repeat_count: 1,
            });
        }

        // 5. Optional relevance sorting: ascending by score so the highest-scoring match lands at
        //    `len - 1` (right at the bottom above the prompt, matching v2 `fzf --tac` bottom-up
        //    layout), tie-breaking oldest-to-newest so the newest top-scoring match is at `len - 1`.
        if relevance_sort {
            results.sort_unstable_by(|a, b| {
                a.score
                    .cmp(&b.score)
                    .then_with(|| a.entry_id.cmp(&b.entry_id))
            });
        }

        results
    }

    /// Returns up to `radius` lines before and `radius` lines after `entry_id`.
    /// When `stream_mode` is `Some`, filters context lines by that stream level (F9);
    /// when `None`, uses the full verbose store (F10).
    pub fn context_window(
        &self,
        entry_id: u64,
        radius: usize,
        stream_mode: Option<StreamMode>,
    ) -> Vec<&LogEntry> {
        let Some(center_idx) = self.id_to_index(entry_id) else {
            return Vec::new();
        };

        let needs_level_filter = matches!(
            stream_mode,
            Some(StreamMode::Error | StreamMode::Warning | StreamMode::Info)
        );

        if !needs_level_filter {
            let start = center_idx.saturating_sub(radius);
            let end = center_idx
                .saturating_add(radius)
                .saturating_add(1)
                .min(self.entries.len());
            let mut out = Vec::with_capacity(end - start);
            for i in start..end {
                out.push(&self.entries[i]);
            }
            return out;
        }

        let mode = stream_mode.expect("checked above");
        let mut before = Vec::with_capacity(radius);
        let mut i = center_idx;
        while i > 0 && before.len() < radius {
            i -= 1;
            let entry = &self.entries[i];
            if entry.level.matches_stream(mode) {
                before.push(entry);
            }
        }
        before.reverse();

        let mut out = Vec::with_capacity(before.len() + 1 + radius);
        out.extend(before);
        out.push(&self.entries[center_idx]);

        let mut after_count = 0;
        for j in (center_idx + 1)..self.entries.len() {
            if after_count >= radius {
                break;
            }
            let entry = &self.entries[j];
            if entry.level.matches_stream(mode) {
                out.push(entry);
                after_count += 1;
            }
        }

        out
    }

    /// Returns the O(1) occurrence count for a given `dedup_hash`.
    pub fn unique_count(&self, dedup_hash: u64) -> u32 {
        self.dedup_counts
            .get(&dedup_hash)
            .copied()
            .unwrap_or(0)
            .min(u32::MAX as usize) as u32
    }
}

/// Computes sorted, merged, non-overlapping byte-range spans `(start, end)` within
/// `entry.message` (guaranteed to lie on valid UTF-8 char boundaries) for all positive
/// text-matching query clauses (`Fuzzy`, `Exact`, and `Regex`).
///
/// Negated (`!`) clauses and metadata-only clauses (`tag:`, `pid:`, `tid:`, `level:`) are skipped.
pub fn compute_match_spans(entry: &LogEntry, query: &ParsedQuery) -> Vec<(usize, usize)> {
    let msg = entry.message.as_str();
    if msg.is_empty() || query.clauses.is_empty() {
        return Vec::new();
    }

    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut matcher: Option<Matcher> = None;
    let mut utf32_buf: Vec<char> = Vec::new();
    let mut indices_buf: Vec<u32> = Vec::new();
    let mut char_byte_bounds: Option<Vec<(usize, usize)>> = None;

    for clause in &query.clauses {
        if clause.negated {
            continue;
        }
        match &clause.term {
            QueryTerm::Fuzzy(pat) => {
                if pat.is_empty() {
                    continue;
                }
                let atom = Atom::new(
                    pat,
                    CaseMatching::Smart,
                    Normalization::Smart,
                    AtomKind::Fuzzy,
                    false,
                );
                let m = matcher.get_or_insert_with(|| Matcher::new(Config::DEFAULT));
                utf32_buf.clear();
                indices_buf.clear();
                let haystack = Utf32Str::new(msg, &mut utf32_buf);
                if atom.indices(haystack, m, &mut indices_buf).is_some() {
                    if msg.is_ascii() {
                        for &idx in &indices_buf {
                            let b = idx as usize;
                            if b < msg.len() {
                                spans.push((b, b + 1));
                            }
                        }
                    } else {
                        let bounds = char_byte_bounds.get_or_insert_with(|| {
                            msg.char_indices()
                                .map(|(b, ch)| (b, b + ch.len_utf8()))
                                .collect()
                        });
                        for &idx in &indices_buf {
                            if let Some(&range) = bounds.get(idx as usize) {
                                spans.push(range);
                            }
                        }
                    }
                }
            }
            QueryTerm::Exact(needle) => {
                collect_exact_spans_ignore_case(msg, needle, &mut spans);
            }
            QueryTerm::Prefix(prefix) => {
                if let Some(end) = query::starts_with_ignore_case_end(msg, prefix) {
                    if end > 0 {
                        spans.push((0, end));
                    }
                }
            }
            QueryTerm::Suffix(suffix) => {
                if let Some(start) = query::ends_with_ignore_case_start(msg, suffix) {
                    if start < msg.len() {
                        spans.push((start, msg.len()));
                    }
                }
            }
            QueryTerm::ExactFull(full) => {
                if query::eq_ignore_case(msg, full) && !msg.is_empty() {
                    spans.push((0, msg.len()));
                }
            }
            QueryTerm::Regex(re) => {
                for m in re.find_iter(msg) {
                    if m.start() < m.end() {
                        spans.push((m.start(), m.end()));
                    }
                }
            }
            QueryTerm::Tag(_) | QueryTerm::Pid(_) | QueryTerm::Tid(_) | QueryTerm::Level(_) => {}
        }
    }

    merge_spans(spans)
}

/// Finds all non-overlapping case-insensitive byte-range occurrences of `needle` in `haystack`,
/// preserving strict UTF-8 char boundaries even for multi-byte Unicode characters whose
/// lowercase expansion changes byte length (e.g. `İ` -> `i\u{0307}`).
fn collect_exact_spans_ignore_case(haystack: &str, needle: &str, out: &mut Vec<(usize, usize)>) {
    if needle.is_empty() || haystack.is_empty() {
        return;
    }

    if haystack.is_ascii() && needle.is_ascii() {
        if needle.len() > haystack.len() {
            return;
        }
        let h = haystack.as_bytes();
        let n = needle.as_bytes();
        let first = n[0].to_ascii_lowercase();
        let mut i = 0;
        let last_start = h.len() - n.len();
        while i <= last_start {
            if h[i].to_ascii_lowercase() == first && h[i..i + n.len()].eq_ignore_ascii_case(n) {
                out.push((i, i + n.len()));
                i += n.len();
            } else {
                i += 1;
            }
        }
        return;
    }

    // Unicode-safe path: expand each haystack char to lowercase while tracking its original
    // `(byte_start, byte_end)` in `haystack`.
    let needle_chars: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    if needle_chars.is_empty() {
        return;
    }

    let mut lowered_chars: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lowered_chars.push((lc, byte_start, byte_end));
        }
    }

    if needle_chars.len() > lowered_chars.len() {
        return;
    }

    let nlen = needle_chars.len();
    let mut i = 0;
    while i + nlen <= lowered_chars.len() {
        let matched = (0..nlen).all(|k| lowered_chars[i + k].0 == needle_chars[k]);
        if matched {
            let start = lowered_chars[i].1;
            let end = lowered_chars[i + nlen - 1].2;
            if start < end {
                out.push((start, end));
            }
            i += nlen;
        } else {
            i += 1;
        }
    }
}

/// Sorts and merges overlapping or adjacent byte-range spans `(start, end)`.
fn merge_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if spans.is_empty() {
        return spans;
    }
    spans.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    for (start, end) in spans {
        if start >= end {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        merged.push((start, end));
    }
    merged
}

/// Returns a borrowed slice when `s` contains no ESC byte (`0x1b`, the zero-allocation fast
/// path), or strips ANSI escape sequences and control characters when present so queries like
/// `31m` never falsely match terminal color codes.
#[inline]
fn clean_cow(s: &str) -> Cow<'_, str> {
    if s.as_bytes().contains(&0x1b) {
        Cow::Owned(strip_ansi_and_controls(s))
    } else {
        Cow::Borrowed(s)
    }
}

/// Evaluates a single [`QueryClause`] against `entry`, returning `Some(score)` if it matches
/// or `None` if it does not match.
#[inline]
fn eval_single_clause(
    entry: &LogEntry,
    clause: &QueryClause,
    fuzzy_atom: Option<&Atom>,
    relevance_sort: bool,
    matcher: &mut Option<Matcher>,
    utf32_buf: &mut Vec<char>,
) -> Option<u32> {
    match &clause.term {
        QueryTerm::Pid(pid) => {
            let matched = entry.pid == Some(*pid);
            (matched != clause.negated).then_some(0)
        }
        QueryTerm::Tid(tid) => {
            let matched = entry.tid == Some(*tid);
            (matched != clause.negated).then_some(0)
        }
        QueryTerm::Level(min_level) => {
            let matched = entry.level >= *min_level;
            (matched != clause.negated).then_some(0)
        }
        QueryTerm::Tag(tag) => {
            let entry_tag = clean_cow(&entry.tag);
            if relevance_sort && !clause.negated {
                let (start, end) = query::find_span_ignore_case(&entry_tag, tag)?;
                if query::eq_ignore_case(&entry_tag, tag) {
                    Some(260)
                } else {
                    Some(
                        140u32.saturating_add(boundary_and_position_bonus(
                            &entry_tag, tag, start, end,
                        )),
                    )
                }
            } else {
                let matched = query::contains_ignore_ascii_case(&entry_tag, tag);
                if matched == clause.negated {
                    None
                } else {
                    Some(if clause.negated { 0 } else { 100 })
                }
            }
        }
        QueryTerm::Exact(needle) => {
            if relevance_sort && !clause.negated {
                score_entry_exact(entry, needle)
            } else {
                let msg = clean_cow(&entry.message);
                let tag = clean_cow(&entry.tag);
                let matched = query::contains_ignore_ascii_case(&msg, needle)
                    || query::contains_ignore_ascii_case(&tag, needle)
                    || {
                        let raw = clean_cow(&entry.raw);
                        query::contains_ignore_ascii_case(&raw, needle)
                    };
                if matched == clause.negated {
                    None
                } else {
                    Some(if clause.negated { 0 } else { 100 })
                }
            }
        }
        QueryTerm::Prefix(prefix) => {
            let msg = clean_cow(&entry.message);
            let tag = clean_cow(&entry.tag);
            let matched = query::starts_with_ignore_case_end(&msg, prefix).is_some()
                || query::starts_with_ignore_case_end(&tag, prefix).is_some()
                || {
                    let raw = clean_cow(&entry.raw);
                    query::starts_with_ignore_case_end(&raw, prefix).is_some()
                };
            if matched == clause.negated {
                None
            } else {
                Some(if clause.negated { 0 } else { 140 })
            }
        }
        QueryTerm::Suffix(suffix) => {
            let msg = clean_cow(&entry.message);
            let tag = clean_cow(&entry.tag);
            let matched = query::ends_with_ignore_case_start(&msg, suffix).is_some()
                || query::ends_with_ignore_case_start(&tag, suffix).is_some()
                || {
                    let raw = clean_cow(&entry.raw);
                    query::ends_with_ignore_case_start(&raw, suffix).is_some()
                };
            if matched == clause.negated {
                None
            } else {
                Some(if clause.negated { 0 } else { 140 })
            }
        }
        QueryTerm::ExactFull(full) => {
            let msg = clean_cow(&entry.message);
            let tag = clean_cow(&entry.tag);
            let matched =
                query::eq_ignore_case(&msg, full) || query::eq_ignore_case(&tag, full) || {
                    let raw = clean_cow(&entry.raw);
                    query::eq_ignore_case(&raw, full)
                };
            if matched == clause.negated {
                None
            } else {
                Some(if clause.negated { 0 } else { 200 })
            }
        }
        QueryTerm::Regex(re) => {
            let raw = clean_cow(&entry.raw);
            let msg = clean_cow(&entry.message);
            let tag = clean_cow(&entry.tag);
            let matched = re.is_match(&raw) || re.is_match(&msg) || re.is_match(&tag);
            if matched == clause.negated {
                None
            } else {
                Some(if clause.negated { 0 } else { 100 })
            }
        }
        QueryTerm::Fuzzy(_) => {
            let atom = fuzzy_atom.expect("fuzzy atom");
            let m = matcher.as_mut().expect("matcher");
            let score = score_entry_fuzzy(entry, atom, m, utf32_buf);
            match (score, clause.negated) {
                (Some(s), false) => Some(u32::from(s)),
                (None, true) => Some(0),
                _ => None,
            }
        }
    }
}

/// Evaluates a slice of AND-ed [`QueryClause`]s against `entry`, returning `Some(total_score)`
/// if every clause matches or `None` on the first mismatch.
fn eval_and_clauses(
    entry: &LogEntry,
    clauses: &[QueryClause],
    fuzzy_atoms: &[Option<Atom>],
    relevance_sort: bool,
    matcher: &mut Option<Matcher>,
    utf32_buf: &mut Vec<char>,
) -> Option<u32> {
    let mut total_score: u32 = 0;
    for (clause, atom) in clauses.iter().zip(fuzzy_atoms.iter()) {
        let s = eval_single_clause(
            entry,
            clause,
            atom.as_ref(),
            relevance_sort,
            matcher,
            utf32_buf,
        )?;
        total_score = total_score.saturating_add(s);
    }
    Some(total_score)
}

/// Scores a [`LogEntry`] against a case-insensitive exact substring `needle` for
/// `SortMode::Relevance`. Higher scores reward exact tag matches (`+160`), partial tag matches
/// (`+40` + boundary), the best occurrence in `message` (word/camelCase boundaries, exact case,
/// earlier position), and tighter (higher-ratio) matches.
#[inline]
fn score_entry_exact(entry: &LogEntry, needle: &str) -> Option<u32> {
    if needle.is_empty() {
        return Some(100);
    }

    let tag = clean_cow(&entry.tag);
    let msg = clean_cow(&entry.message);

    let tag_span = query::find_span_ignore_case(&tag, needle);
    let mut msg_spans = Vec::new();
    collect_exact_spans_ignore_case(&msg, needle, &mut msg_spans);

    let raw_cow;
    let raw_span = if tag_span.is_none() && msg_spans.is_empty() {
        raw_cow = clean_cow(&entry.raw);
        query::find_span_ignore_case(&raw_cow, needle)
    } else {
        raw_cow = Cow::Borrowed("");
        None
    };

    if tag_span.is_none() && msg_spans.is_empty() && raw_span.is_none() {
        return None;
    }

    let mut score: u32 = 100;

    if let Some((start, end)) = tag_span {
        if query::eq_ignore_case(&tag, needle) {
            // Strictly higher than partial tag match (+40 + max 85 = 125).
            score = score.saturating_add(160);
        } else {
            score = score.saturating_add(40);
            score = score.saturating_add(boundary_and_position_bonus(&tag, needle, start, end));
        }
    }

    if !msg_spans.is_empty() {
        let best_msg_bonus = msg_spans
            .iter()
            .map(|&(start, end)| boundary_and_position_bonus(&msg, needle, start, end))
            .max()
            .unwrap_or(0);
        score = score.saturating_add(best_msg_bonus);
        if needle.len().saturating_mul(2) >= msg.len() {
            score = score.saturating_add(15);
        }
    } else if let Some((start, end)) = raw_span {
        score = score.saturating_add(boundary_and_position_bonus(&raw_cow, needle, start, end) / 2);
    }

    Some(score)
}

#[inline]
fn boundary_and_position_bonus(haystack: &str, needle: &str, start: usize, end: usize) -> u32 {
    let mut bonus: u32 = 0;

    // Leading Unicode word boundary or camelCase boundary (`lower->UPPER`).
    if start == 0 {
        bonus += 30;
    } else if haystack.is_char_boundary(start) {
        if let Some(prev_ch) = haystack[..start].chars().next_back() {
            if !prev_ch.is_alphanumeric() {
                bonus += 30;
            } else if prev_ch.is_lowercase()
                && haystack[start..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_uppercase())
            {
                bonus += 25;
            }
        }
    }

    // Trailing Unicode word boundary or camelCase boundary (`lower->UPPER`).
    if end >= haystack.len() {
        bonus += 20;
    } else if haystack.is_char_boundary(end) {
        if let Some(next_ch) = haystack[end..].chars().next() {
            if !next_ch.is_alphanumeric() {
                bonus += 20;
            } else if next_ch.is_uppercase()
                && end > start
                && haystack[..end]
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_lowercase())
            {
                bonus += 15;
            }
        }
    }

    // Exact-case match bonus (safe because `start` and `end` are guaranteed char boundaries).
    if haystack.is_char_boundary(start)
        && haystack.is_char_boundary(end)
        && end <= haystack.len()
        && &haystack[start..end] == needle
    {
        bonus += 15;
    }

    // Earlier occurrence bonus (decays smoothly by position).
    let pos_penalty = (start / 4).min(20) as u32;
    bonus += 20 - pos_penalty;

    bonus
}

/// Scores a [`LogEntry`] against a fuzzy [`Atom`] using `nucleo-matcher` on ANSI-clean text.
/// Checks `raw` first (fast path for standard logcat lines), falling back to `message` and `tag`
/// when `raw` does not contain them (e.g. synthetic or minimal entries).
#[inline]
fn score_entry_fuzzy(
    entry: &LogEntry,
    atom: &Atom,
    matcher: &mut Matcher,
    buf: &mut Vec<char>,
) -> Option<u16> {
    if !entry.raw.is_empty() {
        let raw = clean_cow(&entry.raw);
        buf.clear();
        let haystack = Utf32Str::new(&raw, buf);
        if let Some(score) = atom.score(haystack, matcher) {
            return Some(score);
        }
    }
    if !entry.message.is_empty() {
        let msg = clean_cow(&entry.message);
        buf.clear();
        let haystack = Utf32Str::new(&msg, buf);
        if let Some(score) = atom.score(haystack, matcher) {
            return Some(score);
        }
    }
    if !entry.tag.is_empty() {
        let tag = clean_cow(&entry.tag);
        buf.clear();
        let haystack = Utf32Str::new(&tag, buf);
        if let Some(score) = atom.score(haystack, matcher) {
            return Some(score);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn make_entry(
        ts: Option<&str>,
        pid: Option<u32>,
        tid: Option<u32>,
        level: LogLevel,
        tag: &str,
        message: &str,
    ) -> LogEntry {
        let raw = format!(
            "{} {:>5} {:>5} {} {}: {}",
            ts.unwrap_or("04-19 12:00:00.000"),
            pid.unwrap_or(0),
            tid.unwrap_or(0),
            level.as_char(),
            tag,
            message
        );
        LogEntry::new(
            0,
            ts.map(str::to_owned),
            pid,
            tid,
            level,
            tag.to_owned(),
            message.to_owned(),
            raw,
        )
    }

    #[test]
    fn ring_buffer_eviction_and_dedup_counts() {
        let mut store = LogStore::new(3);
        let e1 = make_entry(None, Some(100), Some(101), LogLevel::Info, "TagA", "hello");
        let h1 = e1.dedup_hash;
        let e2 = make_entry(None, Some(200), Some(201), LogLevel::Info, "TagA", "hello");
        assert_eq!(h1, e2.dedup_hash);
        let e3 = make_entry(None, Some(300), Some(301), LogLevel::Error, "TagB", "boom");
        let h3 = e3.dedup_hash;
        let e4 = make_entry(
            None,
            Some(400),
            Some(401),
            LogLevel::Warning,
            "TagC",
            "other",
        );
        let h4 = e4.dedup_hash;

        let id1 = store.push(e1);
        let id2 = store.push(e2);
        let id3 = store.push(e3);
        assert_eq!((id1, id2, id3), (1, 2, 3));
        assert_eq!(store.len(), 3);
        assert_eq!(store.unique_count(h1), 2);
        assert_eq!(store.unique_count(h3), 1);

        // Push 4th entry -> evicts id1 (h1 count drops 2 -> 1).
        let id4 = store.push(e4);
        assert_eq!(id4, 4);
        assert_eq!(store.len(), 3);
        assert!(store.get_by_id(id1).is_none());
        assert_eq!(store.get_by_id(id2).unwrap().id, id2);
        assert_eq!(store.get_by_id(id4).unwrap().id, id4);
        assert_eq!(store.unique_count(h1), 1);
        assert_eq!(store.unique_count(h4), 1);

        // Push 5th entry -> evicts id2 (h1 count drops 1 -> 0 and key is removed).
        let e5 = make_entry(None, Some(500), Some(501), LogLevel::Debug, "TagD", "last");
        let id5 = store.push(e5);
        assert_eq!(id5, 5);
        assert_eq!(store.unique_count(h1), 0);
        assert!(!store.dedup_counts.contains_key(&h1));

        store.clear();
        assert!(store.is_empty());
        assert_eq!(store.unique_count(h3), 0);
        assert_eq!(store.unique_count(h4), 0);
        assert!(store.dedup_counts.is_empty());
    }

    #[test]
    fn unique_mode_correctness_and_100k_speed() {
        let mut store = LogStore::new(150_000);
        let mut batch = Vec::with_capacity(100_000);
        // 100,000 lines across 500 distinct messages (200 repeats each).
        for i in 0..100_000u32 {
            let bucket = i % 500;
            let level = match bucket % 4 {
                0 => LogLevel::Verbose,
                1 => LogLevel::Info,
                2 => LogLevel::Warning,
                _ => LogLevel::Error,
            };
            batch.push(make_entry(
                Some("04-19 12:00:00.000"),
                Some(1000 + (i % 10)),
                Some(2000),
                level,
                &format!("Tag{bucket}"),
                &format!("Repeated log payload #{bucket}"),
            ));
        }
        store.push_batch(batch);
        assert_eq!(store.len(), 100_000);

        let query = parse_query("");
        let opts = FilterOptions {
            unique_mode: true,
            ..Default::default()
        };

        let start = Instant::now();
        let results = store.filter(&query, &opts);
        let elapsed = start.elapsed();

        assert_eq!(results.len(), 500);
        assert!(results.iter().all(|m| m.repeat_count == 200));
        // Must complete in well under 1 second (typically ~5-20ms even in debug mode).
        assert!(
            elapsed.as_millis() < 1000,
            "Unique Mode over 100k lines took {elapsed:?} (expected < 1s)"
        );
    }

    #[test]
    fn query_parser_all_token_types() {
        let q = parse_query(
            r#"crash !spam ~actmgr !~noisy 'exact_tok "quoted phrase" !"not this" tag:ActivityManager !tag:"My Tag" pid:1234 !pid:9999 tid:5678 level:W >=E /err\s+\d+/i !/ignore/"#,
        );
        assert!(q.error.is_none(), "unexpected error: {:?}", q.error);
        assert_eq!(q.clauses.len(), 16);

        assert!(!q.clauses[0].negated);
        assert!(matches!(&q.clauses[0].term, QueryTerm::Exact(s) if s == "crash"));

        assert!(q.clauses[1].negated);
        assert!(matches!(&q.clauses[1].term, QueryTerm::Exact(s) if s == "spam"));

        assert!(!q.clauses[2].negated);
        assert!(matches!(&q.clauses[2].term, QueryTerm::Fuzzy(s) if s == "actmgr"));

        assert!(q.clauses[3].negated);
        assert!(matches!(&q.clauses[3].term, QueryTerm::Fuzzy(s) if s == "noisy"));

        assert!(!q.clauses[4].negated);
        assert!(matches!(&q.clauses[4].term, QueryTerm::Exact(s) if s == "exact_tok"));

        assert!(!q.clauses[5].negated);
        assert!(matches!(&q.clauses[5].term, QueryTerm::Exact(s) if s == "quoted phrase"));

        assert!(q.clauses[6].negated);
        assert!(matches!(&q.clauses[6].term, QueryTerm::Exact(s) if s == "not this"));

        assert!(!q.clauses[7].negated);
        assert!(matches!(&q.clauses[7].term, QueryTerm::Tag(s) if s == "ActivityManager"));

        assert!(q.clauses[8].negated);
        assert!(matches!(&q.clauses[8].term, QueryTerm::Tag(s) if s == "My Tag"));

        assert!(!q.clauses[9].negated);
        assert!(matches!(&q.clauses[9].term, QueryTerm::Pid(1234)));

        assert!(q.clauses[10].negated);
        assert!(matches!(&q.clauses[10].term, QueryTerm::Pid(9999)));

        assert!(!q.clauses[11].negated);
        assert!(matches!(&q.clauses[11].term, QueryTerm::Tid(5678)));

        assert!(!q.clauses[12].negated);
        assert!(matches!(
            &q.clauses[12].term,
            QueryTerm::Level(LogLevel::Warning)
        ));

        assert!(!q.clauses[13].negated);
        assert!(matches!(
            &q.clauses[13].term,
            QueryTerm::Level(LogLevel::Error)
        ));

        assert!(!q.clauses[14].negated);
        assert!(matches!(&q.clauses[14].term, QueryTerm::Regex(_)));

        assert!(q.clauses[15].negated);
        assert!(matches!(&q.clauses[15].term, QueryTerm::Regex(_)));
    }

    #[test]
    fn query_parser_invalid_regex_and_fields_do_not_panic() {
        let q = parse_query("/[unclosed/ valid_term");
        assert!(q.error.is_some());
        assert_eq!(q.clauses.len(), 1);
        assert!(matches!(&q.clauses[0].term, QueryTerm::Exact(s) if s == "valid_term"));

        let q_bad_pid = parse_query("pid:notanumber");
        assert!(q_bad_pid.error.is_some());
        assert!(q_bad_pid.clauses.is_empty());

        let q_bad_lvl = parse_query("level:bogus");
        assert!(q_bad_lvl.error.is_some());
        assert!(q_bad_lvl.clauses.is_empty());

        // Unix path should NOT be misparsed as regex.
        let q_path = parse_query("/usr/bin/adb");
        assert!(q_path.error.is_none());
        assert_eq!(q_path.clauses.len(), 1);
        assert!(matches!(&q_path.clauses[0].term, QueryTerm::Exact(s) if s == "/usr/bin/adb"));

        // Bare `~` while user is mid-typing is ignored cleanly.
        let q_tilde = parse_query("~");
        assert!(q_tilde.error.is_none());
        assert!(q_tilde.clauses.is_empty());
    }

    #[test]
    fn filtering_structured_and_fuzzy_clauses() {
        let mut store = LogStore::new(100);
        store.push(make_entry(
            Some("04-19 10:00:01.000"),
            Some(100),
            Some(10),
            LogLevel::Info,
            "ActivityManager",
            "Start proc com.example.app",
        ));
        store.push(make_entry(
            Some("04-19 10:00:02.000"),
            Some(100),
            Some(11),
            LogLevel::Warning,
            "NetworkMonitor",
            "Slow response code 503",
        ));
        store.push(make_entry(
            Some("04-19 10:00:03.000"),
            Some(200),
            Some(20),
            LogLevel::Error,
            "ActivityManager",
            "NullPointerException in onCreate",
        ));
        store.push(make_entry(
            Some("04-19 10:00:04.000"),
            Some(200),
            Some(21),
            LogLevel::Fatal,
            "CrashHandler",
            "Fatal signal 11 (SIGSEGV)",
        ));

        let opts = FilterOptions::default();

        // Tag filter (case-insensitive substring) + negation
        let res = store.filter(&parse_query("tag:activity !NullPointer"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 1);

        // PID + TID
        let res = store.filter(&parse_query("pid:100 tid:11"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 2);

        // Level filter (`level:E` matches Error and Fatal)
        let res = store.filter(&parse_query("level:E"), &opts);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].entry_id, 3);
        assert_eq!(res[1].entry_id, 4);

        // Negated level filter (`!level:W` matches < Warning)
        let res = store.filter(&parse_query("!level:W"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 1);

        // Regex with case-insensitive flag
        let res = store.filter(&parse_query(r"/code\s+\d{3}/i"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 2);

        // Exact quoted phrase
        let res = store.filter(&parse_query(r#""fatal signal 11""#), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 4);

        // Opt-in fuzzy match (`~npeonc` -> NullPointerException in onCreate)
        let res = store.filter(&parse_query("~npeonc"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 3);
        assert!(res[0].score > 0);

        // Bare `npeonc` is exact substring by default, so it does NOT match non-contiguous chars
        let res = store.filter(&parse_query("npeonc"), &opts);
        assert!(res.is_empty());

        // Opt-in fuzzy match (`~npe` ranks NullPointerException highest at bottom `len - 1` under Relevance sort)
        let rel_res = store.filter(
            &parse_query("~npe"),
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        assert!(!rel_res.is_empty());
        assert_eq!(rel_res.last().unwrap().entry_id, 3);

        // Package PID filter
        let pkg_opts = FilterOptions {
            package_pids: Some(vec![200]),
            ..Default::default()
        };
        let res = store.filter(&parse_query(""), &pkg_opts);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].entry_id, 3);
        assert_eq!(res[1].entry_id, 4);
    }

    #[test]
    fn bare_term_is_exact_substring_and_tilde_is_fuzzy() {
        let mut store = LogStore::new(100);
        // Entry 1: scattered subsequence "t...e...s...t" (should NOT match bare `test`)
        let e1 = make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Other",
            "t....e.....s..................t",
        );
        // Entry 2: contiguous case-insensitive substring "Test" (SHOULD match bare `test`)
        let e2 = make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Other",
            "this is a Test line",
        );
        let id1 = store.push(e1.clone());
        let id2 = store.push(e2.clone());

        let opts = FilterOptions::default();

        // Bare `test` matches ONLY Entry 2
        let exact_res = store.filter(&parse_query("test"), &opts);
        assert_eq!(exact_res.len(), 1);
        assert_eq!(exact_res[0].entry_id, id2);

        // Opt-in `~test` fuzzy-matches BOTH Entry 1 and Entry 2
        let fuzzy_res = store.filter(&parse_query("~test"), &opts);
        assert_eq!(fuzzy_res.len(), 2);
        assert_eq!(fuzzy_res[0].entry_id, id1);
        assert_eq!(fuzzy_res[1].entry_id, id2);

        // Negated fuzzy `!~test` excludes both
        assert!(store.filter(&parse_query("!~test"), &opts).is_empty());

        // `compute_match_spans` for bare `test` highlights contiguous "Test", never "t...e...s...t"
        let q_bare = parse_query("test");
        assert!(compute_match_spans(&e1, &q_bare).is_empty());
        let spans = compute_match_spans(&e2, &q_bare);
        assert_eq!(spans.len(), 1);
        assert_eq!(&e2.message[spans[0].0..spans[0].1], "Test");
    }

    #[test]
    fn chronological_vs_relevance_sort() {
        let mut store = LogStore::new(100);
        // Entry 1: exact contiguous match ("foobar") -> higher nucleo score
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Other",
            "foobar",
        ));
        // Entry 2: weak fuzzy match ("f...o...o...b...a...r" spread out) -> lower nucleo score
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Other",
            "f x o x o x b x a x r",
        ));

        let q = parse_query("~foobar");

        let chrono = store.filter(
            &q,
            &FilterOptions {
                sort_mode: SortMode::Chronological,
                ..Default::default()
            },
        );
        assert_eq!(chrono.len(), 2);
        assert_eq!(chrono[0].entry_id, 1);
        assert_eq!(chrono[1].entry_id, 2);

        // Relevance sort is ascending so highest score is at `len - 1` (bottom, above prompt).
        let rel = store.filter(
            &q,
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        assert_eq!(rel.len(), 2);
        assert_eq!(rel[0].entry_id, 2);
        assert_eq!(rel[1].entry_id, 1);
        assert!(rel[1].score > rel[0].score);

        // Exact substring relevance sort: exact tag match > partial tag match > mid-word late match,
        // and ties break oldest-to-newest so newest top match is at `len - 1`.
        let mut exact_store = LogStore::new(100);
        exact_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Test",
            "test started",
        )); // id 1: exact tag match (older)
        exact_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "TestManager",
            "test started",
        )); // id 2: partial tag match
        exact_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Noise",
            "some very long prefix before xxtestyy inside a word",
        )); // id 3: mid-word late match
        exact_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Test",
            "test started",
        )); // id 4: exact tag match (newer, tied with id 1)

        let exact_rel = exact_store.filter(
            &parse_query("test"),
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        let ids: Vec<u64> = exact_rel.iter().map(|m| m.entry_id).collect();
        assert_eq!(ids, vec![3, 2, 1, 4]);
        assert!(exact_rel[3].score == exact_rel[2].score);
        assert!(exact_rel[2].score > exact_rel[1].score);
        assert!(exact_rel[1].score > exact_rel[0].score);
    }

    #[test]
    fn trim_and_untrim_by_id_and_timestamp() {
        let mut store = LogStore::new(100);
        store.push(make_entry(
            Some("04-19 10:00:01.000"),
            Some(1),
            Some(1),
            LogLevel::Info,
            "T",
            "first",
        ));
        store.push(make_entry(
            Some("04-19 10:00:05.000"),
            Some(1),
            Some(1),
            LogLevel::Info,
            "T",
            "second",
        ));
        store.push(make_entry(
            Some("04-19 10:00:10.000"),
            Some(1),
            Some(1),
            LogLevel::Info,
            "T",
            "third",
        ));

        let q = parse_query("");

        // Trim by ID
        let trimmed = store.filter(
            &q,
            &FilterOptions {
                trim_after_id: Some(2),
                ..Default::default()
            },
        );
        assert_eq!(trimmed.len(), 2);
        assert_eq!(trimmed[0].entry_id, 2);
        assert_eq!(trimmed[1].entry_id, 3);

        // Untrim
        let untrimmed = store.filter(&q, &FilterOptions::default());
        assert_eq!(untrimmed.len(), 3);

        // Trim by timestamp helper
        let ts_trimmed =
            store.filter_since_timestamp(&q, &FilterOptions::default(), Some("04-19 10:00:05.000"));
        assert_eq!(ts_trimmed.len(), 2);
        assert_eq!(ts_trimmed[0].entry_id, 2);
        assert_eq!(ts_trimmed[1].entry_id, 3);
    }

    #[test]
    fn context_window_boundaries_and_stream_modes() {
        let mut store = LogStore::new(100);
        let levels = [
            LogLevel::Error,   // id 1
            LogLevel::Verbose, // id 2
            LogLevel::Verbose, // id 3
            LogLevel::Error,   // id 4 (center)
            LogLevel::Debug,   // id 5
            LogLevel::Error,   // id 6
            LogLevel::Info,    // id 7
        ];
        for (idx, lvl) in levels.into_iter().enumerate() {
            store.push(make_entry(
                None,
                Some(1),
                Some(1),
                lvl,
                "T",
                &format!("msg {idx}"),
            ));
        }

        // F10 (None = full verbose store), radius 1 around id 4 -> [3, 4, 5]
        let win = store.context_window(4, 1, None);
        let ids: Vec<u64> = win.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![3, 4, 5]);

        // F9 (StreamMode::Error), radius 1 around id 4 -> [1, 4, 6]
        let err_win = store.context_window(4, 1, Some(StreamMode::Error));
        let err_ids: Vec<u64> = err_win.iter().map(|e| e.id).collect();
        assert_eq!(err_ids, vec![1, 4, 6]);

        // Boundary: first element with radius 3 -> [1, 2, 3, 4]
        let start_win = store.context_window(1, 3, None);
        let start_ids: Vec<u64> = start_win.iter().map(|e| e.id).collect();
        assert_eq!(start_ids, vec![1, 2, 3, 4]);

        // Boundary: last element with radius 2 -> [5, 6, 7]
        let end_win = store.context_window(7, 2, None);
        let end_ids: Vec<u64> = end_win.iter().map(|e| e.id).collect();
        assert_eq!(end_ids, vec![5, 6, 7]);

        // Missing ID -> empty
        assert!(store.context_window(999, 5, None).is_empty());
    }

    #[test]
    fn add_and_toggle_tag_helpers() {
        assert_eq!(
            add_tag_to_query("", "ActivityManager"),
            "tag:ActivityManager"
        );
        assert_eq!(
            add_tag_to_query("crash", "ActivityManager"),
            "crash tag:ActivityManager"
        );
        // Idempotent (case-insensitive)
        assert_eq!(
            add_tag_to_query("crash tag:ActivityManager", "activitymanager"),
            "crash tag:ActivityManager"
        );
        // Replaces conflicting negated tag
        assert_eq!(
            add_tag_to_query("crash !tag:ActivityManager", "ActivityManager"),
            "crash tag:ActivityManager"
        );
        // Quotes tags containing spaces
        assert_eq!(add_tag_to_query("err", "My Tag"), r#"err tag:"My Tag""#);

        // Toggle negated tag ON / OFF / remove existing positive tag or bare tag (v2 Ctrl-Alt-D)
        assert_eq!(toggle_negated_tag_in_query("", "Chatty"), "!tag:Chatty");
        assert_eq!(toggle_negated_tag_in_query("!tag:Chatty", "Chatty"), "");
        assert_eq!(
            toggle_negated_tag_in_query("err tag:Chatty", "Chatty"),
            "err"
        );
        assert_eq!(toggle_negated_tag_in_query("err Chatty", "Chatty"), "err");
        assert_eq!(
            toggle_negated_tag_in_query(r#"err !tag:"My Tag" foo"#, "My Tag"),
            "err foo"
        );
        // Unicode case-folding in tag helpers
        assert_eq!(toggle_negated_tag_in_query("tag:Café", "café"), "");
        // Empty tag is a no-op
        assert_eq!(add_tag_to_query("crash", "   "), "crash");
        assert_eq!(toggle_negated_tag_in_query("crash", ""), "crash");
    }

    #[test]
    fn compute_match_spans_fuzzy_exact_regex_and_negation() {
        let entry = make_entry(
            None,
            Some(1234),
            Some(5678),
            LogLevel::Error,
            "ActivityManager",
            "NullPointerException at FooBar.java:42 (code 503)",
        );

        // Exact case-insensitive match (all occurrences)
        let spans = compute_match_spans(&entry, &parse_query("'foobar"));
        assert_eq!(spans.len(), 1);
        assert_eq!(&entry.message[spans[0].0..spans[0].1], "FooBar");

        // Regex match
        let spans = compute_match_spans(&entry, &parse_query(r"/\d+/"));
        assert_eq!(spans.len(), 2);
        assert_eq!(&entry.message[spans[0].0..spans[0].1], "42");
        assert_eq!(&entry.message[spans[1].0..spans[1].1], "503");

        // Opt-in fuzzy match (`~npe` -> N, P, E)
        let spans = compute_match_spans(&entry, &parse_query("~npe"));
        assert!(!spans.is_empty());
        for &(s, e) in &spans {
            assert!(entry.message.is_char_boundary(s));
            assert!(entry.message.is_char_boundary(e));
            assert!(s < e);
        }

        // Overlapping / adjacent spans merged into non-overlapping sorted ranges
        let spans =
            compute_match_spans(&entry, &parse_query(r#""NullPointer" "PointerException""#));
        assert_eq!(spans.len(), 1);
        assert_eq!(
            &entry.message[spans[0].0..spans[0].1],
            "NullPointerException"
        );

        // Negated and metadata-only terms produce no spans
        let spans = compute_match_spans(
            &entry,
            &parse_query("!NullPointer !/42/ tag:ActivityManager pid:1234 tid:5678 level:E"),
        );
        assert!(spans.is_empty());
    }

    #[test]
    fn compute_match_spans_unicode_safety() {
        // Multi-byte UTF-8: emoji (4 bytes), CJK (3 bytes), Turkish İ (2 bytes -> 3 bytes lowercase)
        let entry = make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Unicode",
            "🚀 错误 İstanbul café ERROR",
        );

        // Exact ASCII match after multi-byte prefix
        let spans = compute_match_spans(&entry, &parse_query("'error"));
        assert_eq!(spans.len(), 1);
        assert_eq!(&entry.message[spans[0].0..spans[0].1], "ERROR");

        // Exact Unicode case-insensitive match including Turkish İ and accented é
        let spans = compute_match_spans(&entry, &parse_query(r#""café" "错误""#));
        assert_eq!(spans.len(), 2);
        assert_eq!(&entry.message[spans[0].0..spans[0].1], "错误");
        assert_eq!(&entry.message[spans[1].0..spans[1].1], "café");

        // Opt-in fuzzy match over multi-byte string: every returned span MUST be valid UTF-8 boundaries
        let spans = compute_match_spans(&entry, &parse_query("~err"));
        assert!(!spans.is_empty());
        for &(s, e) in &spans {
            assert!(entry.message.is_char_boundary(s));
            assert!(entry.message.is_char_boundary(e));
            assert!(s < e);
            let _slice = &entry.message[s..e];
        }
    }

    #[test]
    fn store_stats_push_eviction_clear_and_top_n() {
        let mut store = LogStore::new(4);

        // Push 4 entries:
        // 1: Info, TagB, "a"
        // 2: Error, TagA, "b"
        // 3: Error, TagB, "c"
        // 4: Warning, TagA, "b" (same tag, different level/hash)
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "TagB",
            "a",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "TagA",
            "b",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "TagB",
            "c",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Warning,
            "TagA",
            "b",
        ));

        let s = store.stats(10);
        assert_eq!(s.total, 4);
        assert_eq!(s.max_lines, 4);
        assert_eq!(s.unique_templates, 4);
        assert_eq!(s.level_counts[LogLevel::Info.index()], 1);
        assert_eq!(s.level_counts[LogLevel::Warning.index()], 1);
        assert_eq!(s.level_counts[LogLevel::Error.index()], 2);
        // Tie-breaking: TagA (2) before TagB (2) alphabetically
        assert_eq!(
            s.top_tags,
            vec![
                TagStat {
                    tag: "TagA".into(),
                    count: 2
                },
                TagStat {
                    tag: "TagB".into(),
                    count: 2
                },
            ]
        );

        // Respects top_n limit
        let s_top1 = store.stats(1);
        assert_eq!(s_top1.top_tags.len(), 1);
        assert_eq!(s_top1.top_tags[0].tag, "TagA");

        // Push 5th entry (Fatal, TagC) -> evicts entry 1 (Info, TagB)
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Fatal,
            "TagC",
            "d",
        ));
        let s2 = store.stats(10);
        assert_eq!(s2.total, 4);
        assert_eq!(s2.level_counts[LogLevel::Info.index()], 0);
        assert_eq!(s2.level_counts[LogLevel::Fatal.index()], 1);
        assert_eq!(s2.level_counts[LogLevel::Error.index()], 2);
        assert_eq!(s2.level_counts[LogLevel::Warning.index()], 1);
        assert_eq!(
            s2.top_tags,
            vec![
                TagStat {
                    tag: "TagA".into(),
                    count: 2
                },
                TagStat {
                    tag: "TagB".into(),
                    count: 1
                },
                TagStat {
                    tag: "TagC".into(),
                    count: 1
                },
            ]
        );

        // Push 3 more TagC entries -> evicts TagA, TagB, TagA so only TagC remains
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Fatal,
            "TagC",
            "d",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Fatal,
            "TagC",
            "d",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Fatal,
            "TagC",
            "d",
        ));
        let s3 = store.stats(10);
        assert_eq!(s3.total, 4);
        assert_eq!(s3.unique_templates, 1);
        assert_eq!(s3.level_counts[LogLevel::Fatal.index()], 4);
        assert_eq!(s3.level_counts[LogLevel::Error.index()], 0);
        assert_eq!(
            s3.top_tags,
            vec![TagStat {
                tag: "TagC".into(),
                count: 4
            }]
        );
        assert!(!store.tag_counts.contains_key("TagA"));
        assert!(!store.tag_counts.contains_key("TagB"));

        // Clear resets everything
        store.clear();
        let s_empty = store.stats(10);
        assert_eq!(s_empty.total, 0);
        assert_eq!(s_empty.unique_templates, 0);
        assert_eq!(s_empty.level_counts, [0; LogLevel::COUNT]);
        assert!(s_empty.top_tags.is_empty());
    }

    #[test]
    fn regex_scanner_paths_embedded_quotes_and_double_bang() {
        // `/system/bin` + `ril/ims` must NOT merge across whitespace into one broken regex
        let q = parse_query("/system/bin ril/ims");
        assert!(q.error.is_none());
        assert_eq!(q.clauses.len(), 2);
        assert!(matches!(&q.clauses[0].term, QueryTerm::Exact(s) if s == "/system/bin"));
        assert!(matches!(&q.clauses[1].term, QueryTerm::Exact(s) if s == "ril/ims"));

        // `/data/sms/`, `/data/sms`, `/data/mms`, and `//` -> literal Exact, not regex!
        for path in ["/data/sms/", "/data/sms", "/data/mms", "//"] {
            let q_path = parse_query(path);
            assert!(q_path.error.is_none(), "unexpected error for {path}");
            assert_eq!(q_path.clauses.len(), 1);
            assert!(
                matches!(&q_path.clauses[0].term, QueryTerm::Exact(s) if s == path),
                "expected Exact({path:?}), got {:?}",
                q_path.clauses[0].term
            );
        }

        // Valid unique regex flag subsets (`/foo/im`, `/foo/ims`) still parse as Regex
        let q_flags = parse_query("/foo/im");
        assert!(q_flags.error.is_none());
        assert_eq!(q_flags.clauses.len(), 1);
        assert!(matches!(&q_flags.clauses[0].term, QueryTerm::Regex(_)));

        // Escaped space inside regex `\ ` stays single regex token
        let q_space_re = parse_query(r"/foo\ bar/i");
        assert!(q_space_re.error.is_none());
        assert_eq!(q_space_re.clauses.len(), 1);
        assert!(
            matches!(&q_space_re.clauses[0].term, QueryTerm::Regex(re) if re.is_match("FOO BAR"))
        );

        // Embedded quotes in bare tokens are preserved verbatim
        let q_kv = parse_query(r#"package="com.example.app""#);
        assert!(q_kv.error.is_none());
        assert_eq!(q_kv.clauses.len(), 1);
        assert!(
            matches!(&q_kv.clauses[0].term, QueryTerm::Exact(s) if s == r#"package="com.example.app""#)
        );

        // `!!` negates literal `!`
        let q_bang = parse_query("!!");
        assert!(q_bang.error.is_none());
        assert_eq!(q_bang.clauses.len(), 1);
        assert!(q_bang.clauses[0].negated);
        assert!(matches!(&q_bang.clauses[0].term, QueryTerm::Exact(s) if s == "!"));
    }

    #[test]
    fn or_operator_and_prefix_suffix_anchors() {
        let mut store = LogStore::new(100);
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Alpha",
            "Start service complete",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Warning,
            "Beta",
            "Timeout waiting for ack",
        ));
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "Gamma",
            "ExactOnly",
        ));

        let opts = FilterOptions::default();

        // Simple OR: `Alpha | Gamma`
        let res = store.filter(&parse_query("Alpha | Gamma"), &opts);
        let ids: Vec<u64> = res.iter().map(|m| m.entry_id).collect();
        assert_eq!(ids, vec![1, 3]);

        // CNF OR precedence (`|` binds tighter than space-AND, matching v2 `fzf --exact`):
        // `crash | anr !spam` => `(crash OR anr) AND !spam`
        let mut cnf_store = LogStore::new(100);
        cnf_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "T",
            "crash in worker",
        )); // id 1: matches crash, no spam -> MATCH
        cnf_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "T",
            "crash with spam",
        )); // id 2: matches crash, HAS spam -> EXCLUDED by `!spam`!
        cnf_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "T",
            "anr in main thread",
        )); // id 3: matches anr, no spam -> MATCH
        cnf_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Error,
            "T",
            "anr with spam",
        )); // id 4: matches anr, HAS spam -> EXCLUDED by `!spam`!
        let cnf_res = cnf_store.filter(&parse_query("crash | anr !spam"), &opts);
        let cnf_ids: Vec<u64> = cnf_res.iter().map(|m| m.entry_id).collect();
        assert_eq!(cnf_ids, vec![1, 3]);

        // Trailing `|` while typing does not break matching
        let res = store.filter(&parse_query("Alpha |"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 1);

        // `^prefix` anchor
        let res = store.filter(&parse_query("^start"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 1);

        // `suffix$` anchor
        let res = store.filter(&parse_query("ack$"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 2);

        // `^exact$` full anchor
        let res = store.filter(&parse_query("^exactonly$"), &opts);
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].entry_id, 3);

        // `compute_match_spans` for anchors
        let e1 = store.get_by_id(1).unwrap();
        let spans = compute_match_spans(e1, &parse_query("^start complete$"));
        assert_eq!(spans.len(), 2);
        assert_eq!(&e1.message[spans[0].0..spans[0].1], "Start");
        assert_eq!(&e1.message[spans[1].0..spans[1].1], "complete");
    }

    #[test]
    fn ansi_clean_matching_ignores_escape_codes() {
        let mut store = LogStore::new(100);
        store.push(LogEntry::raw_line(
            0,
            "\x1b[31mERROR\x1b[0m failed to connect".to_owned(),
        ));

        let opts = FilterOptions::default();
        // Must NOT match ANSI parameter `31m`
        assert!(store.filter(&parse_query("31m"), &opts).is_empty());
        assert!(store.filter(&parse_query("/31m/"), &opts).is_empty());
        assert!(store.filter(&parse_query("~31m"), &opts).is_empty());
        // Must match actual visible text
        assert_eq!(store.filter(&parse_query("ERROR"), &opts).len(), 1);
        assert_eq!(store.filter(&parse_query("^error"), &opts).len(), 1);
    }

    #[test]
    fn unique_mode_counts_reflect_active_filtered_slice() {
        let mut store = LogStore::new(100);
        // 5 identical messages: 2 before trim (id 1,2 with pid 100), 3 after trim (id 3,4 with pid 100, id 5 with pid 200)
        for pid in [100u32, 100, 100, 100, 200] {
            store.push(make_entry(
                None,
                Some(pid),
                Some(1),
                LogLevel::Info,
                "RepeatTag",
                "same payload",
            ));
        }

        // Global count is 5
        assert_eq!(
            store.unique_count(store.get_by_id(1).unwrap().dedup_hash),
            5
        );

        // Trimmed to id >= 3 -> slice has 3 occurrences (not 5!)
        let trimmed = store.filter(
            &parse_query(""),
            &FilterOptions {
                unique_mode: true,
                trim_after_id: Some(3),
                ..Default::default()
            },
        );
        assert_eq!(trimmed.len(), 1);
        assert_eq!(trimmed[0].repeat_count, 3);

        // Trimmed to id >= 3 AND package_pids = [100] -> slice has 2 occurrences!
        let trimmed_pkg = store.filter(
            &parse_query(""),
            &FilterOptions {
                unique_mode: true,
                trim_after_id: Some(3),
                package_pids: Some(vec![100]),
                ..Default::default()
            },
        );
        assert_eq!(trimmed_pkg.len(), 1);
        assert_eq!(trimmed_pkg[0].repeat_count, 2);
    }

    #[test]
    fn relevance_exact_scoring_best_occurrence_camelcase_and_unicode() {
        let mut store = LogStore::new(100);
        // Entry 1: only mid-word occurrence ("xxpointeryy")
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Tag",
            "xxpointeryy",
        ));
        // Entry 2: mid-word first, then camelCase occurrence ("xxpointeryy NullPointerException")
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Tag",
            "xxpointeryy NullPointerException",
        ));
        // Entry 3: Unicode Turkish `İ` before needle (must never panic or mis-index!)
        store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "İstanbul",
            "İstanbul Pointer",
        ));

        let res = store.filter(
            &parse_query("Pointer"),
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        assert_eq!(res.len(), 3);
        // Entry 2 (camelCase boundary + exact case) must outscore Entry 1 (mid-word only)
        let s1 = res.iter().find(|m| m.entry_id == 1).unwrap().score;
        let s2 = res.iter().find(|m| m.entry_id == 2).unwrap().score;
        assert!(
            s2 > s1,
            "expected camelCase best-occurrence score {s2} > {s1}"
        );

        // Unicode word boundary: `cafétest` must NOT get a leading word-boundary bonus on `test`,
        // whereas `café test` MUST get the leading word-boundary bonus.
        let mut uni_store = LogStore::new(100);
        uni_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Tag",
            "cafétest",
        ));
        uni_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Tag",
            "café test",
        ));
        let uni_res = uni_store.filter(
            &parse_query("test"),
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        assert_eq!(uni_res.len(), 2);
        let s_joined = uni_res.iter().find(|m| m.entry_id == 1).unwrap().score;
        let s_spaced = uni_res.iter().find(|m| m.entry_id == 2).unwrap().score;
        assert!(
            s_spaced > s_joined,
            "expected `café test` ({s_spaced}) > `cafétest` ({s_joined})"
        );

        // `tag:` relevance scoring: exact tag match outscores partial tag match
        let mut tag_store = LogStore::new(100);
        tag_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "TestManager",
            "hello",
        ));
        tag_store.push(make_entry(
            None,
            Some(1),
            Some(1),
            LogLevel::Info,
            "Test",
            "hello",
        ));
        let tag_res = tag_store.filter(
            &parse_query("tag:Test"),
            &FilterOptions {
                sort_mode: SortMode::Relevance,
                ..Default::default()
            },
        );
        assert_eq!(tag_res.len(), 2);
        // Ascending relevance sort: partial tag (id 1) first, exact tag (id 2) at bottom `len - 1`
        assert_eq!(tag_res[0].entry_id, 1);
        assert_eq!(tag_res[1].entry_id, 2);
        assert!(tag_res[1].score > tag_res[0].score);

        // `add_tag_to_query` preserves whitespace on no-op and strips bare `!Tag`
        assert_eq!(
            add_tag_to_query("  crash   tag:ActivityManager  ", "ActivityManager"),
            "  crash   tag:ActivityManager  "
        );
        assert_eq!(
            add_tag_to_query("crash !ActivityManager", "ActivityManager"),
            "crash tag:ActivityManager"
        );
    }
}
