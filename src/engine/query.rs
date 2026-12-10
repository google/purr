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

//! Structured & fuzzy query parser and tag-manipulation helpers.

use regex::Regex;

use crate::engine::{ParsedQuery, QueryClause, QueryTerm};
use crate::model::LogLevel;

/// A single raw token sliced from the user's query string.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RawToken<'a> {
    /// Exact original slice in the input string (for lossless query editing).
    raw: &'a str,
    /// Whether the token had a leading `!` negation prefix.
    negated: bool,
    /// Unescaped token body (after stripping leading `!` and surrounding quotes if whole-quoted).
    body: String,
    /// True if the entire body (after optional `!`) was enclosed in `"..."`.
    whole_quoted: bool,
    /// True if the token was parsed as a `/pattern/[flags]` regex literal.
    is_regex: bool,
    /// Optional regex flags (e.g. `"i"`) when `is_regex` is true.
    regex_flags: String,
}

/// Tokenizes `input` on whitespace while respecting `"quoted phrases"`, `field:"quoted value"`,
/// and `/regex with spaces/[i]` literals.
fn tokenize(input: &str) -> Vec<RawToken<'_>> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;
    let mut tokens = Vec::new();

    while i < len {
        // Skip leading whitespace.
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        let token_start = i;
        let mut negated = false;
        if bytes[i] == b'!' && i + 1 < len && !bytes[i + 1].is_ascii_whitespace() {
            negated = true;
            i += 1;
        }

        // Case 1: Whole-quoted phrase `"..."` (or `!"..."`).
        if i < len && bytes[i] == b'"' {
            i += 1;
            let mut body = String::new();
            while i < len {
                if bytes[i] == b'\\'
                    && i + 1 < len
                    && (bytes[i + 1] == b'"' || bytes[i + 1] == b'\\')
                {
                    body.push(bytes[i + 1] as char);
                    i += 2;
                } else if bytes[i] == b'"' {
                    i += 1;
                    break;
                } else {
                    let ch = input[i..].chars().next().unwrap();
                    body.push(ch);
                    i += ch.len_utf8();
                }
            }
            tokens.push(RawToken {
                raw: &input[token_start..i],
                negated,
                body,
                whole_quoted: true,
                is_regex: false,
                regex_flags: String::new(),
            });
            continue;
        }

        // Case 2: Regex literal `/pattern/` or `/pattern/i` (or `!/pattern/`).
        // Only treat as regex if a closing unescaped `/` exists before whitespace/EOF
        // (with optional ASCII flag letters like `i` immediately following the closing `/`).
        if i < len && bytes[i] == b'/' {
            if let Some((pattern, flags, end_idx)) = try_scan_regex(input, i) {
                tokens.push(RawToken {
                    raw: &input[token_start..end_idx],
                    negated,
                    body: pattern,
                    whole_quoted: false,
                    is_regex: true,
                    regex_flags: flags,
                });
                i = end_idx;
                continue;
            }
        }

        // Case 3: Standard token, possibly containing an embedded quoted value like `tag:"My Tag"`.
        let mut body = String::new();
        while i < len && !bytes[i].is_ascii_whitespace() {
            if bytes[i] == b'"' {
                i += 1;
                while i < len {
                    if bytes[i] == b'\\'
                        && i + 1 < len
                        && (bytes[i + 1] == b'"' || bytes[i + 1] == b'\\')
                    {
                        body.push(bytes[i + 1] as char);
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        let ch = input[i..].chars().next().unwrap();
                        body.push(ch);
                        i += ch.len_utf8();
                    }
                }
            } else {
                let ch = input[i..].chars().next().unwrap();
                body.push(ch);
                i += ch.len_utf8();
            }
        }

        tokens.push(RawToken {
            raw: &input[token_start..i],
            negated,
            body,
            whole_quoted: false,
            is_regex: false,
            regex_flags: String::new(),
        });
    }

    tokens
}

/// Attempts to scan a `/pattern/[flags]` regex literal starting at `start` (where `input[start] == '/'`).
/// Returns `Some((unescaped_pattern, flags, next_byte_index))` if a valid closing `/` is found
/// followed by optional flags (`i`, `m`, `s`) and then whitespace or EOF.
fn try_scan_regex(input: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut pattern = String::new();

    while i < len {
        if bytes[i] == b'\\' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                pattern.push('/');
            } else {
                let ch = input[i + 1..].chars().next().unwrap();
                pattern.push('\\');
                pattern.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            i += 2;
        } else if bytes[i] == b'/' {
            // Check if followed only by optional regex flag letters and then whitespace or EOF.
            let mut j = i + 1;
            let mut flags = String::new();
            while j < len && !bytes[j].is_ascii_whitespace() {
                match bytes[j] {
                    b'i' | b'm' | b's' => {
                        flags.push(bytes[j] as char);
                        j += 1;
                    }
                    _ => break,
                }
            }
            if j == len || bytes[j].is_ascii_whitespace() {
                return Some((pattern, flags, j));
            }
            // Otherwise this `/` was an interior slash (e.g. `/usr/bin/foo`); keep scanning.
            pattern.push('/');
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            pattern.push(ch);
            i += ch.len_utf8();
        }
    }

    None
}

/// Strips a case-insensitive ASCII prefix from `s`, returning the remainder.
#[inline]
fn strip_prefix_ignore_ascii_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s.is_char_boundary(prefix.len()) {
        let (head, tail) = s.split_at(prefix.len());
        if head.eq_ignore_ascii_case(prefix) {
            return Some(tail);
        }
    }
    None
}

/// Parses a search query supporting exact-by-default substring terms (`term`, `'exact`,
/// `"quoted"`), opt-in fuzzy terms (`~term`), `!negation`, `tag:<name>`, `pid:<num>`,
/// `tid:<num>`, `level:<lvl>` (or `>=<lvl>`), `pkg:<name>`, and `/regex/`.
pub fn parse_query(input: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery {
        raw: input.to_owned(),
        clauses: Vec::new(),
        error: None,
    };

    for token in tokenize(input) {
        if token.is_regex {
            if token.body.is_empty() {
                continue;
            }
            let effective = if token.regex_flags.is_empty() {
                token.body.clone()
            } else {
                format!("(?{}){}", token.regex_flags, token.body)
            };
            match Regex::new(&effective) {
                Ok(re) => parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Regex(re),
                }),
                Err(err) => {
                    if parsed.error.is_none() {
                        parsed.error = Some(format!("Invalid regex /{}/: {}", token.body, err));
                    }
                }
            }
            continue;
        }

        if token.whole_quoted {
            if !token.body.is_empty() {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Exact(token.body),
                });
            }
            continue;
        }

        let body = token.body.as_str();
        // Ignore bare `!`, `'`, or `~` while user is mid-typing.
        if body.is_empty() || body == "!" || body == "'" || body == "~" {
            continue;
        }

        // Opt-in fuzzy term prefixed with `~` (e.g. `~actmgr`, `!~spam`).
        if let Some(fuzzy) = body.strip_prefix('~') {
            if !fuzzy.is_empty() {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Fuzzy(fuzzy.to_owned()),
                });
            }
            continue;
        }

        // Exact literal prefixed with `'`.
        if let Some(exact) = body.strip_prefix('\'') {
            if !exact.is_empty() {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Exact(exact.to_owned()),
                });
            }
            continue;
        }

        // Structured `tag:<value>`.
        if let Some(tag_val) = strip_prefix_ignore_ascii_case(body, "tag:") {
            if !tag_val.is_empty() {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Tag(tag_val.to_owned()),
                });
            }
            continue;
        }

        // Structured `pid:<u32>`.
        if let Some(pid_val) = strip_prefix_ignore_ascii_case(body, "pid:") {
            if !pid_val.is_empty() {
                match pid_val.parse::<u32>() {
                    Ok(pid) => parsed.clauses.push(QueryClause {
                        negated: token.negated,
                        term: QueryTerm::Pid(pid),
                    }),
                    Err(_) => {
                        if parsed.error.is_none() {
                            parsed.error = Some(format!("Invalid pid: {pid_val}"));
                        }
                    }
                }
            }
            continue;
        }

        // Structured `tid:<u32>`.
        if let Some(tid_val) = strip_prefix_ignore_ascii_case(body, "tid:") {
            if !tid_val.is_empty() {
                match tid_val.parse::<u32>() {
                    Ok(tid) => parsed.clauses.push(QueryClause {
                        negated: token.negated,
                        term: QueryTerm::Tid(tid),
                    }),
                    Err(_) => {
                        if parsed.error.is_none() {
                            parsed.error = Some(format!("Invalid tid: {tid_val}"));
                        }
                    }
                }
            }
            continue;
        }

        // Structured `level:<lvl>` or `lvl:<lvl>` (also accepts `level:>=W`).
        if let Some(lvl_raw) = strip_prefix_ignore_ascii_case(body, "level:")
            .or_else(|| strip_prefix_ignore_ascii_case(body, "lvl:"))
        {
            if !lvl_raw.is_empty() {
                let lvl_str = lvl_raw.strip_prefix(">=").unwrap_or(lvl_raw);
                match LogLevel::from_filter_str(lvl_str) {
                    Some(level) => parsed.clauses.push(QueryClause {
                        negated: token.negated,
                        term: QueryTerm::Level(level),
                    }),
                    None => {
                        if parsed.error.is_none() {
                            parsed.error = Some(format!("Invalid level: {lvl_raw}"));
                        }
                    }
                }
            }
            continue;
        }

        // Shorthand `>=W`, `>=E`, etc.
        if let Some(lvl_str) = body.strip_prefix(">=") {
            if let Some(level) = LogLevel::from_filter_str(lvl_str) {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Level(level),
                });
                continue;
            }
        }

        // Structured `pkg:<name>` (matches package name as exact substring when not using PID set).
        if let Some(pkg_val) = strip_prefix_ignore_ascii_case(body, "pkg:") {
            if !pkg_val.is_empty() {
                parsed.clauses.push(QueryClause {
                    negated: token.negated,
                    term: QueryTerm::Exact(pkg_val.to_owned()),
                });
            }
            continue;
        }

        // Default: case-insensitive exact substring match (matching purr v2's `fzf --exact`).
        parsed.clauses.push(QueryClause {
            negated: token.negated,
            term: QueryTerm::Exact(token.body),
        });
    }

    parsed
}

/// Formats a `tag:` or `!tag:` token, quoting the tag value if it contains whitespace or quotes.
fn format_tag_token(negated: bool, tag: &str) -> String {
    let prefix = if negated { "!tag:" } else { "tag:" };
    if tag.chars().any(|c| c.is_ascii_whitespace() || c == '"') {
        let escaped = tag.replace('\\', "\\\\").replace('"', "\\\"");
        format!("{prefix}\"{escaped}\"")
    } else {
        format!("{prefix}{tag}")
    }
}

/// Returns `Some(negated)` if `token` is a `tag:<value>` or `!tag:<value>` matching `target_tag`
/// (case-insensitively).
fn matches_tag_token(token: &RawToken<'_>, target_tag: &str) -> Option<bool> {
    if token.is_regex || token.whole_quoted {
        return None;
    }
    let val = strip_prefix_ignore_ascii_case(&token.body, "tag:")?;
    if val.eq_ignore_ascii_case(target_tag) {
        Some(token.negated)
    } else {
        None
    }
}

/// Adds `tag:<tag>` to `query` if not already present (Ctrl-Alt-S).
/// If `!tag:<tag>` was present, it is replaced with `tag:<tag>`.
pub fn add_tag_to_query(query: &str, tag: &str) -> String {
    let tag = tag.trim();
    if tag.is_empty() {
        return query.to_owned();
    }

    let tokens = tokenize(query);
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len() + 1);
    let mut already_positive = false;

    for tok in &tokens {
        match matches_tag_token(tok, tag) {
            Some(false) => {
                already_positive = true;
                kept.push(tok.raw);
            }
            Some(true) => {
                // Drop conflicting negated `!tag:<tag>`.
            }
            None => kept.push(tok.raw),
        }
    }

    let formatted = format_tag_token(false, tag);
    if !already_positive {
        kept.push(&formatted);
    }

    kept.join(" ")
}

/// Toggles `!tag:<tag>` in `query`, removing positive `tag:<tag>` if present (Ctrl-Alt-D).
pub fn toggle_negated_tag_in_query(query: &str, tag: &str) -> String {
    let tag = tag.trim();
    if tag.is_empty() {
        return query.to_owned();
    }

    let tokens = tokenize(query);
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len() + 1);
    let mut had_negated = false;

    for tok in &tokens {
        match matches_tag_token(tok, tag) {
            Some(true) => {
                // Toggle OFF existing `!tag:<tag>`.
                had_negated = true;
            }
            Some(false) => {
                // Remove conflicting positive `tag:<tag>`.
            }
            None => kept.push(tok.raw),
        }
    }

    let formatted = format_tag_token(true, tag);
    if !had_negated {
        kept.push(&formatted);
    }

    kept.join(" ")
}

/// Zero-allocation ASCII case-insensitive substring search returning the starting byte index
/// (falls back to Unicode lowercase only when either string contains non-ASCII characters).
#[inline]
pub(crate) fn find_ignore_ascii_case(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack.is_ascii() && needle.is_ascii() {
        if needle.len() > haystack.len() {
            return None;
        }
        let h = haystack.as_bytes();
        let n = needle.as_bytes();
        let first = n[0].to_ascii_lowercase();
        let last_start = h.len() - n.len();
        for i in 0..=last_start {
            if h[i].to_ascii_lowercase() == first && h[i..i + n.len()].eq_ignore_ascii_case(n) {
                return Some(i);
            }
        }
        None
    } else {
        haystack.to_lowercase().find(&needle.to_lowercase())
    }
}

/// Zero-allocation ASCII case-insensitive substring check (falls back to Unicode lowercase
/// only when either string contains non-ASCII characters).
#[inline]
pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    find_ignore_ascii_case(haystack, needle).is_some()
}
