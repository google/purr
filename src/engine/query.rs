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

//! Structured, exact-by-default, & opt-in fuzzy query parser and tag-manipulation helpers.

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
    /// Unescaped token body (after stripping leading `!`, and surrounding quotes when whole-quoted
    /// or `tag:"..."` / `pkg:"..."`).
    body: String,
    /// True if the entire body (after optional `!`) was enclosed in `"..."`.
    whole_quoted: bool,
    /// True if the token was parsed as a `/pattern/[flags]` regex literal.
    is_regex: bool,
    /// Optional regex flags (e.g. `"i"`) when `is_regex` is true.
    regex_flags: String,
}

/// Tokenizes `input` on whitespace while respecting `"quoted phrases"`, `tag:"quoted value"`,
/// `pkg:"quoted value"`, and single-token `/regex/[ims]` literals (supporting `\ ` for escaped
/// space inside regexes without ever scanning across unescaped whitespace).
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

        // Case 2: Regex literal `/pattern/[ims]` (or `!/pattern/[ims]`).
        // Never scans across unescaped whitespace, and requires exactly one unescaped closing `/`
        // followed only by optional flags (`i`, `m`, `s`) and whitespace/EOF, so Unix paths like
        // `/system/bin` or `/data/sms/` are treated as literal Exact tokens.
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

        // Case 3: Structured field with quoted value (`tag:"My Tag"`, `pkg:"com.foo"`).
        // Only strip quotes for recognized structured prefixes so bare tokens like
        // `package="com.example.app"` keep their embedded quotes verbatim.
        let rest = &input[i..];
        let quoted_field_prefix = if strip_prefix_ignore_ascii_case(rest, "tag:\"").is_some() {
            Some("tag:")
        } else if strip_prefix_ignore_ascii_case(rest, "pkg:\"").is_some() {
            Some("pkg:")
        } else {
            None
        };

        if let Some(prefix) = quoted_field_prefix {
            let mut body = String::from(&input[i..i + prefix.len()]);
            i += prefix.len() + 1; // skip `<prefix>"`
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
                whole_quoted: false,
                is_regex: false,
                regex_flags: String::new(),
            });
            continue;
        }

        // Case 4: Standard whitespace-delimited token (preserving embedded quotes verbatim).
        let body_start = i;
        while i < len && !bytes[i].is_ascii_whitespace() {
            let ch = input[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }

        tokens.push(RawToken {
            raw: &input[token_start..i],
            negated,
            body: input[body_start..i].to_owned(),
            whole_quoted: false,
            is_regex: false,
            regex_flags: String::new(),
        });
    }

    tokens
}

/// Attempts to scan a `/pattern/[flags]` regex literal starting at `start` (where `input[start] == '/'`).
///
/// Rules:
/// - Never scans across unescaped ASCII whitespace (use `\ ` to match a literal space).
/// - Stops at the FIRST unescaped `/`: if followed only by optional flags (`i`, `m`, `s`) and then
///   whitespace or EOF, returns `Some((pattern, flags, next_byte_index))`.
/// - Otherwise returns `None` so Unix paths (`/system/bin`, `/data/sms/`) remain literal Exact terms.
fn try_scan_regex(input: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = start + 1;
    let mut pattern = String::new();

    while i < len {
        if bytes[i].is_ascii_whitespace() {
            // Never scan across unescaped whitespace.
            return None;
        }
        if bytes[i] == b'\\' && i + 1 < len {
            if bytes[i + 1] == b'/' {
                pattern.push('/');
                i += 2;
            } else if bytes[i + 1] == b' ' {
                pattern.push(' ');
                i += 2;
            } else {
                let ch = input[i + 1..].chars().next().unwrap();
                pattern.push('\\');
                pattern.push(ch);
                i += 1 + ch.len_utf8();
            }
        } else if bytes[i] == b'/' {
            // Empty pattern (`//` or `//i`) is not a regex; treat as literal Exact `"//"`.
            if pattern.is_empty() {
                return None;
            }
            // First unescaped `/`: must be followed only by a valid subset of unique flags
            // (`i`, `m`, `s` — no duplicate flag letters like `/data/sms` or `/data/mms`)
            // and then whitespace or EOF. Any other trailing characters reject regex parsing
            // so Unix paths stay literal substrings.
            let mut j = i + 1;
            let mut flags = String::new();
            let mut seen_flags: u8 = 0;
            while j < len && !bytes[j].is_ascii_whitespace() {
                let bit = match bytes[j] {
                    b'i' => 1u8,
                    b'm' => 2u8,
                    b's' => 4u8,
                    _ => return None,
                };
                if (seen_flags & bit) != 0 {
                    return None;
                }
                seen_flags |= bit;
                flags.push(bytes[j] as char);
                j += 1;
            }
            return Some((pattern, flags, j));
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

/// Parses a single [`RawToken`] into an optional [`QueryClause`], recording non-fatal
/// parse errors into `error_slot`.
fn parse_token_clause(token: RawToken<'_>, error_slot: &mut Option<String>) -> Option<QueryClause> {
    if token.is_regex {
        if token.body.is_empty() {
            return None;
        }
        let effective = if token.regex_flags.is_empty() {
            token.body.clone()
        } else {
            format!("(?{}){}", token.regex_flags, token.body)
        };
        return match Regex::new(&effective) {
            Ok(re) => Some(QueryClause {
                negated: token.negated,
                term: QueryTerm::Regex(re),
            }),
            Err(err) => {
                if error_slot.is_none() {
                    *error_slot = Some(format!("Invalid regex /{}/: {}", token.body, err));
                }
                None
            }
        };
    }

    if token.whole_quoted {
        if token.body.is_empty() {
            return None;
        }
        return Some(QueryClause {
            negated: token.negated,
            term: QueryTerm::Exact(token.body),
        });
    }

    let body = token.body.as_str();
    if body.is_empty() {
        return None;
    }

    // `!!` negates literal `!` (`negated == true`, `body == "!"`).
    // Ignore bare unnegated `!`, `'`, `~`, `^`, `$` while user is mid-typing.
    if !token.negated && matches!(body, "!" | "'" | "~" | "^" | "$") {
        return None;
    }
    if token.negated && matches!(body, "'" | "~" | "^" | "$") {
        return None;
    }

    // Opt-in fuzzy term prefixed with `~` (e.g. `~actmgr`, `!~spam`).
    if let Some(fuzzy) = body.strip_prefix('~') {
        if fuzzy.is_empty() {
            return None;
        }
        return Some(QueryClause {
            negated: token.negated,
            term: QueryTerm::Fuzzy(fuzzy.to_owned()),
        });
    }

    // Exact literal prefixed with `'`.
    if let Some(exact) = body.strip_prefix('\'') {
        if exact.is_empty() {
            return None;
        }
        return Some(QueryClause {
            negated: token.negated,
            term: QueryTerm::Exact(exact.to_owned()),
        });
    }

    // Structured `tag:<value>`.
    if let Some(tag_val) = strip_prefix_ignore_ascii_case(body, "tag:") {
        if tag_val.is_empty() {
            return None;
        }
        return Some(QueryClause {
            negated: token.negated,
            term: QueryTerm::Tag(tag_val.to_owned()),
        });
    }

    // Structured `pid:<u32>`.
    if let Some(pid_val) = strip_prefix_ignore_ascii_case(body, "pid:") {
        if pid_val.is_empty() {
            return None;
        }
        return match pid_val.parse::<u32>() {
            Ok(pid) => Some(QueryClause {
                negated: token.negated,
                term: QueryTerm::Pid(pid),
            }),
            Err(_) => {
                if error_slot.is_none() {
                    *error_slot = Some(format!("Invalid pid: {pid_val}"));
                }
                None
            }
        };
    }

    // Structured `tid:<u32>`.
    if let Some(tid_val) = strip_prefix_ignore_ascii_case(body, "tid:") {
        if tid_val.is_empty() {
            return None;
        }
        return match tid_val.parse::<u32>() {
            Ok(tid) => Some(QueryClause {
                negated: token.negated,
                term: QueryTerm::Tid(tid),
            }),
            Err(_) => {
                if error_slot.is_none() {
                    *error_slot = Some(format!("Invalid tid: {tid_val}"));
                }
                None
            }
        };
    }

    // Structured `level:<lvl>` or `lvl:<lvl>` (also accepts `level:>=W`).
    if let Some(lvl_raw) = strip_prefix_ignore_ascii_case(body, "level:")
        .or_else(|| strip_prefix_ignore_ascii_case(body, "lvl:"))
    {
        if lvl_raw.is_empty() {
            return None;
        }
        let lvl_str = lvl_raw.strip_prefix(">=").unwrap_or(lvl_raw);
        return match LogLevel::from_filter_str(lvl_str) {
            Some(level) => Some(QueryClause {
                negated: token.negated,
                term: QueryTerm::Level(level),
            }),
            None => {
                if error_slot.is_none() {
                    *error_slot = Some(format!("Invalid level: {lvl_raw}"));
                }
                None
            }
        };
    }

    // Shorthand `>=W`, `>=E`, etc.
    if let Some(lvl_str) = body.strip_prefix(">=") {
        if let Some(level) = LogLevel::from_filter_str(lvl_str) {
            return Some(QueryClause {
                negated: token.negated,
                term: QueryTerm::Level(level),
            });
        }
    }

    // Structured `pkg:<name>` (matches package name as exact substring when not using PID set).
    if let Some(pkg_val) = strip_prefix_ignore_ascii_case(body, "pkg:") {
        if pkg_val.is_empty() {
            return None;
        }
        return Some(QueryClause {
            negated: token.negated,
            term: QueryTerm::Exact(pkg_val.to_owned()),
        });
    }

    // Anchored terms: `^prefix`, `suffix$`, `^exact$`.
    let has_prefix = body.starts_with('^');
    let has_suffix = body.ends_with('$');
    if has_prefix || has_suffix {
        let mut inner = body;
        if has_prefix {
            inner = &inner[1..];
        }
        if has_suffix && !inner.is_empty() {
            inner = &inner[..inner.len() - 1];
        }
        if !inner.is_empty() {
            let term = match (has_prefix, has_suffix) {
                (true, true) => QueryTerm::ExactFull(inner.to_owned()),
                (true, false) => QueryTerm::Prefix(inner.to_owned()),
                (false, true) => QueryTerm::Suffix(inner.to_owned()),
                (false, false) => unreachable!(),
            };
            return Some(QueryClause {
                negated: token.negated,
                term,
            });
        }
        return None;
    }

    // Default: case-insensitive exact substring match (matching purr v2's `fzf --exact`).
    Some(QueryClause {
        negated: token.negated,
        term: QueryTerm::Exact(token.body),
    })
}

/// Parses a search query supporting exact-by-default substring terms (`term`, `'exact`,
/// `"quoted"`), CNF `|` OR groups (`a | b !c` => `(a OR b) AND !c`, matching `fzf --exact`),
/// `^prefix` / `suffix$` anchors, opt-in fuzzy terms (`~term`), `!negation`, `tag:<name>`,
/// `pid:<num>`, `tid:<num>`, `level:<lvl>` (or `>=<lvl>`), `pkg:<name>`, and `/regex/[ims]`.
pub fn parse_query(input: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery {
        raw: input.to_owned(),
        clauses: Vec::new(),
        error: None,
        and_groups: Vec::new(),
    };

    let tokens = tokenize(input);
    let has_or = tokens
        .iter()
        .any(|t| !t.negated && !t.whole_quoted && !t.is_regex && t.body == "|");

    if !has_or {
        for token in tokens {
            if let Some(clause) = parse_token_clause(token, &mut parsed.error) {
                parsed.clauses.push(clause);
            }
        }
        return parsed;
    }

    // CNF parsing (`|` binds tighter than space-AND, matching v2 `fzf --exact`):
    // `crash | anr !spam` => `and_groups = [[crash, anr], [!spam]]`.
    let mut expect_or_rhs = false;
    for token in tokens {
        if !token.negated && !token.whole_quoted && !token.is_regex && token.body == "|" {
            if !parsed.and_groups.is_empty() {
                expect_or_rhs = true;
            }
            continue;
        }
        if let Some(clause) = parse_token_clause(token, &mut parsed.error) {
            parsed.clauses.push(clause.clone());
            if expect_or_rhs {
                if let Some(last) = parsed.and_groups.last_mut() {
                    last.push(clause);
                } else {
                    parsed.and_groups.push(vec![clause]);
                }
                expect_or_rhs = false;
            } else {
                parsed.and_groups.push(vec![clause]);
            }
        }
    }

    // If no group actually contains an OR branch (e.g. trailing `Foo |` while typing),
    // collapse back to the single-group fast path.
    if !parsed.and_groups.iter().any(|g| g.len() > 1) {
        parsed.and_groups.clear();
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

/// How an existing query token relates to a target tag (using Unicode case-folding).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TagTokenMatch {
    /// Positive `tag:<target>`.
    PositiveTag,
    /// Negated `!tag:<target>`.
    NegatedTag,
    /// Bare unnegated `<target>` (or `'<target>` / `"<target>"`).
    BarePositive,
    /// Bare negated `!<target>` (or `!'<target>` / `!"<target>"`).
    BareNegated,
}

fn classify_tag_token(token: &RawToken<'_>, target_lower: &str) -> Option<TagTokenMatch> {
    if token.is_regex {
        return None;
    }
    if !token.whole_quoted {
        if let Some(val) = strip_prefix_ignore_ascii_case(&token.body, "tag:") {
            if val.to_lowercase() == target_lower {
                return Some(if token.negated {
                    TagTokenMatch::NegatedTag
                } else {
                    TagTokenMatch::PositiveTag
                });
            }
            return None;
        }
    }
    let bare = if token.whole_quoted {
        token.body.as_str()
    } else {
        token.body.strip_prefix('\'').unwrap_or(token.body.as_str())
    };
    if bare.to_lowercase() == target_lower {
        return Some(if token.negated {
            TagTokenMatch::BareNegated
        } else {
            TagTokenMatch::BarePositive
        });
    }
    None
}

/// Adds `tag:<tag>` to `query` if not already present (Ctrl-Alt-S).
/// If `!tag:<tag>` or bare `!<tag>` was present, it is replaced with `tag:<tag>`.
/// Returns `query` unchanged (preserving whitespace) if `tag:<tag>` is already present and
/// no conflicting negated token was removed.
pub fn add_tag_to_query(query: &str, tag: &str) -> String {
    let tag = tag.trim();
    if tag.is_empty() {
        return query.to_owned();
    }

    let target_lower = tag.to_lowercase();
    let tokens = tokenize(query);
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len() + 1);
    let mut already_positive = false;
    let mut removed_negated = false;

    for tok in &tokens {
        match classify_tag_token(tok, &target_lower) {
            Some(TagTokenMatch::PositiveTag) => {
                already_positive = true;
                kept.push(tok.raw);
            }
            Some(TagTokenMatch::NegatedTag | TagTokenMatch::BareNegated) => {
                // Drop conflicting negated `!tag:<tag>` or bare `!<tag>`.
                removed_negated = true;
            }
            Some(TagTokenMatch::BarePositive) | None => kept.push(tok.raw),
        }
    }

    if already_positive && !removed_negated {
        return query.to_owned();
    }

    let formatted = format_tag_token(false, tag);
    if !already_positive {
        kept.push(&formatted);
    }

    kept.join(" ")
}

/// Toggles `!tag:<tag>` in `query` (Ctrl-Alt-D):
/// - If a positive `tag:<tag>` or bare `<tag>` exists in `query`, removes it (matching v2).
/// - If `!tag:<tag>` already exists, removes it (toggle off).
/// - Otherwise appends `!tag:<tag>` (toggle on).
pub fn toggle_negated_tag_in_query(query: &str, tag: &str) -> String {
    let tag = tag.trim();
    if tag.is_empty() {
        return query.to_owned();
    }

    let target_lower = tag.to_lowercase();
    let tokens = tokenize(query);
    let mut kept: Vec<&str> = Vec::with_capacity(tokens.len() + 1);
    let mut removed_existing = false;

    for tok in &tokens {
        match classify_tag_token(tok, &target_lower) {
            Some(
                TagTokenMatch::NegatedTag
                | TagTokenMatch::PositiveTag
                | TagTokenMatch::BarePositive,
            ) => {
                removed_existing = true;
            }
            Some(TagTokenMatch::BareNegated) | None => kept.push(tok.raw),
        }
    }

    let formatted = format_tag_token(true, tag);
    if !removed_existing {
        kept.push(&formatted);
    }

    kept.join(" ")
}

/// Unicode-safe case-insensitive substring search returning the exact `(start_byte, end_byte)`
/// span in `haystack` (guaranteed valid UTF-8 char boundaries in `haystack`, even when
/// `char::to_lowercase()` changes byte length such as Turkish `İ`).
#[inline]
pub(crate) fn find_span_ignore_case(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return Some((0, 0));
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
                return Some((i, i + n.len()));
            }
        }
        return None;
    }

    let needle_chars: Vec<char> = needle.chars().flat_map(|c| c.to_lowercase()).collect();
    if needle_chars.is_empty() {
        return Some((0, 0));
    }

    let mut lowered_chars: Vec<(char, usize, usize)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            lowered_chars.push((lc, byte_start, byte_end));
        }
    }

    let nlen = needle_chars.len();
    if nlen > lowered_chars.len() {
        return None;
    }

    for i in 0..=(lowered_chars.len() - nlen) {
        if (0..nlen).all(|k| lowered_chars[i + k].0 == needle_chars[k]) {
            return Some((lowered_chars[i].1, lowered_chars[i + nlen - 1].2));
        }
    }
    None
}

/// Zero-allocation ASCII case-insensitive substring check (Unicode-safe fallback for non-ASCII).
#[inline]
pub(crate) fn contains_ignore_ascii_case(haystack: &str, needle: &str) -> bool {
    find_span_ignore_case(haystack, needle).is_some()
}

/// Case-insensitive `starts_with` returning the matched prefix's end byte index in `haystack`.
#[inline]
pub(crate) fn starts_with_ignore_case_end(haystack: &str, prefix: &str) -> Option<usize> {
    if prefix.is_empty() {
        return Some(0);
    }
    if haystack.is_ascii() && prefix.is_ascii() {
        if prefix.len() <= haystack.len()
            && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        {
            return Some(prefix.len());
        }
        return None;
    }

    let needle_chars: Vec<char> = prefix.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut matched = 0;
    let mut last_end = 0;
    for (byte_start, ch) in haystack.char_indices() {
        let byte_end = byte_start + ch.len_utf8();
        for lc in ch.to_lowercase() {
            if matched >= needle_chars.len() {
                return Some(last_end);
            }
            if lc != needle_chars[matched] {
                return None;
            }
            matched += 1;
            last_end = byte_end;
        }
        if matched == needle_chars.len() {
            return Some(last_end);
        }
    }
    (matched == needle_chars.len()).then_some(last_end)
}

/// Case-insensitive `ends_with` returning the matched suffix's start byte index in `haystack`.
#[inline]
pub(crate) fn ends_with_ignore_case_start(haystack: &str, suffix: &str) -> Option<usize> {
    if suffix.is_empty() {
        return Some(haystack.len());
    }
    if haystack.is_ascii() && suffix.is_ascii() {
        if suffix.len() <= haystack.len() {
            let start = haystack.len() - suffix.len();
            if haystack.as_bytes()[start..].eq_ignore_ascii_case(suffix.as_bytes()) {
                return Some(start);
            }
        }
        return None;
    }

    let needle_chars: Vec<char> = suffix.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut lowered_chars: Vec<(char, usize)> = Vec::with_capacity(haystack.len());
    for (byte_start, ch) in haystack.char_indices() {
        for lc in ch.to_lowercase() {
            lowered_chars.push((lc, byte_start));
        }
    }
    let nlen = needle_chars.len();
    if nlen > lowered_chars.len() {
        return None;
    }
    let offset = lowered_chars.len() - nlen;
    if (0..nlen).all(|k| lowered_chars[offset + k].0 == needle_chars[k]) {
        Some(lowered_chars[offset].1)
    } else {
        None
    }
}

/// Case-insensitive full-string equality (Unicode-safe).
#[inline]
pub(crate) fn eq_ignore_case(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}
