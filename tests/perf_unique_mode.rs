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

//! Performance benchmark for Issue #10 (Unique Mode throughput) and ring-buffer eviction.
//!
//! Run in release mode to measure real throughput:
//! `cargo test --release --test perf_unique_mode -- --nocapture`

use std::time::Instant;

use purr::adb::parse_logcat_line;
use purr::engine::{parse_query, FilterOptions, LogStore};
use purr::model::{SortMode, StreamMode};

#[test]
fn issue_10_unique_mode_100k_throughput_and_eviction() {
    const TOTAL_LINES: usize = 120_000;
    const DISTINCT_TEMPLATES: usize = 500;

    // Pre-generate 120,000 realistic Android threadtime logcat lines.
    let raw_lines: Vec<String> = (0..TOTAL_LINES)
        .map(|i| {
            let bucket = i % DISTINCT_TEMPLATES;
            let level = match bucket % 5 {
                0 => 'V',
                1 => 'D',
                2 => 'I',
                3 => 'W',
                _ => 'E',
            };
            let sec = (i / 1000) % 60;
            let ms = i % 1000;
            format!(
                "01-15 12:34:{sec:02}.{ms:03}  {pid:4}  {tid:4} {level} PerfTag{tag:03} : Repeated diagnostic message template #{bucket}",
                pid = 1000 + (i % 7),
                tid = 2000 + (i % 13),
                tag = bucket % 40,
            )
        })
        .collect();

    let mut store = LogStore::new(200_000);

    // Measure parse + ingest + O(1) Unique Mode filter end-to-end.
    let start = Instant::now();
    for (idx, line) in raw_lines.iter().enumerate() {
        let entry = parse_logcat_line(line, (idx + 1) as u64);
        store.push(entry);
    }
    let ingest_elapsed = start.elapsed();

    let empty_query = parse_query("");
    let unique_opts = FilterOptions {
        stream_mode: StreamMode::Verbose,
        unique_mode: true,
        sort_mode: SortMode::Chronological,
        package_pids: None,
        trim_after_id: None,
    };

    let filter_start = Instant::now();
    let unique_results = store.filter(&empty_query, &unique_opts);
    let filter_elapsed = filter_start.elapsed();
    let total_elapsed = start.elapsed();

    // Verify exact Unique Mode correctness.
    assert_eq!(unique_results.len(), DISTINCT_TEMPLATES);
    let expected_repeats = (TOTAL_LINES / DISTINCT_TEMPLATES) as u32;
    for matched in &unique_results {
        assert_eq!(matched.repeat_count, expected_repeats);
    }

    // Also measure combined structured filter + Unique Mode.
    let structured_query = parse_query("level:W tag:PerfTag00");
    let structured_start = Instant::now();
    let structured_results = store.filter(&structured_query, &unique_opts);
    let structured_elapsed = structured_start.elapsed();
    assert!(!structured_results.is_empty());

    let total_lines_per_sec = TOTAL_LINES as f64 / total_elapsed.as_secs_f64();
    let filter_lines_per_sec = TOTAL_LINES as f64 / filter_elapsed.as_secs_f64();

    println!(
        "[Issue #10 Benchmark] lines={TOTAL_LINES}, distinct={DISTINCT_TEMPLATES}\n\
         - parse+ingest: {:.2} ms\n\
         - unique filter: {:.2} ms ({:.0} lines/sec)\n\
         - end-to-end (parse+ingest+unique): {:.2} ms ({:.0} lines/sec)\n\
         - structured+unique filter: {:.2} ms ({} matches)",
        ingest_elapsed.as_secs_f64() * 1000.0,
        filter_elapsed.as_secs_f64() * 1000.0,
        filter_lines_per_sec,
        total_elapsed.as_secs_f64() * 1000.0,
        total_lines_per_sec,
        structured_elapsed.as_secs_f64() * 1000.0,
        structured_results.len(),
    );

    // Enforce >50,000 lines/sec in release builds (debug builds are slower, still assert >5,000).
    let min_throughput = if cfg!(debug_assertions) {
        5_000.0
    } else {
        50_000.0
    };
    assert!(
        total_lines_per_sec > min_throughput,
        "Expected >{min_throughput:.0} lines/sec, got {total_lines_per_sec:.0} lines/sec"
    );

    // Verify bounded ring-buffer eviction updates unique counts accurately.
    let mut bounded = LogStore::new(100);
    for i in 0..250u64 {
        let msg = if i < 150 { "old-spam" } else { "new-spam" };
        let line = format!("01-15 12:34:56.000  1000  1000 I Tag : {msg}");
        bounded.push(parse_logcat_line(&line, i + 1));
    }
    assert_eq!(bounded.len(), 100);
    let bounded_unique = bounded.filter(&empty_query, &unique_opts);
    assert_eq!(bounded_unique.len(), 1);
    assert_eq!(bounded_unique[0].repeat_count, 100);
    let kept = bounded.get_by_id(bounded_unique[0].entry_id).unwrap();
    assert_eq!(kept.message, "new-spam");
}
