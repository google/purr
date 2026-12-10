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

//! Cross-module Phase 2 integration tests verifying:
//! - Multiline stack-trace awareness across `adb`, `sysio` (.gz + bugreport.zip), and `engine`
//! - `compute_match_spans` + `LogStore::stats` accuracy
//! - `export_logs_with_format` (Plain + JSONL) roundtrip
//! - `config.toml` (`$PURR_CONFIG`) + `--theme` + `--preset`
//! - Reconnect boundary deduplication (`RealAdbClient` against fake-adb)
//! - `--package` empty PIDs behavior (0 matches, never flooding all logs)

use std::io::Write;

use clap::Parser;
use flate2::write::GzEncoder;
use flate2::Compression;
#[cfg(unix)]
use purr::adb::{AdbClient, LogcatStreamConfig, LogcatStreamEvent, RealAdbClient};
use purr::cli::CliArgs;
use purr::config::AppConfig;
use purr::engine::{compute_match_spans, parse_query, FilterOptions, LogStore};
use purr::model::{ExportFormat, LogLevel, SortMode, StreamMode, ThemeName};
use purr::sysio::{export_logs_with_format, read_logs_from_file};
use purr::ui::state::AppState;

const MULTILINE_SAMPLE: &str = "\
01-15 12:00:00.100  1000  1001 I BootTag : Startup ok
01-15 12:00:01.250  2000  2001 E AndroidRuntime : FATAL EXCEPTION: main
\tjava.lang.NullPointerException: Attempt to invoke virtual method
\tat com.example.MainActivity.onCreate(MainActivity.java:42)
Caused by: java.lang.IllegalStateException: Bad state
--------- beginning of system
01-15 12:00:02.500  3000  3001 W SystemServer : Slow operation
";

#[test]
fn gzip_offline_file_preserves_multiline_stack_traces_under_error_and_tag_filter() {
    let dir = tempfile::tempdir().unwrap();
    let gz_path = dir.path().join("crash.log.gz");

    {
        let file = std::fs::File::create(&gz_path).unwrap();
        let mut encoder = GzEncoder::new(file, Compression::default());
        encoder.write_all(MULTILINE_SAMPLE.as_bytes()).unwrap();
        encoder.finish().unwrap();
    }

    let entries = read_logs_from_file(&gz_path).expect("read .gz logcat");
    let mut store = LogStore::new(1000);
    store.push_batch(entries);

    // Filter to F1 (Error) — all 3 continuation stack-trace lines MUST remain visible!
    let empty_q = parse_query("");
    let err_opts = FilterOptions {
        stream_mode: StreamMode::Error,
        ..FilterOptions::default()
    };
    let err_matches = store.filter(&empty_q, &err_opts);
    assert_eq!(
        err_matches.len(),
        4,
        "FATAL header + 3 stack-trace continuation lines must all pass F1 Error filter"
    );
    for m in &err_matches {
        let e = store.get_by_id(m.entry_id).unwrap();
        assert_eq!(e.level, LogLevel::Error);
        assert_eq!(e.tag, "AndroidRuntime");
        assert_eq!(e.pid, Some(2000));
    }

    // Filter by tag:AndroidRuntime + fuzzy match -> verify match spans
    let tag_q = parse_query("tag:AndroidRuntime NullPointerException");
    let tag_matches = store.filter(&tag_q, &FilterOptions::default());
    assert_eq!(tag_matches.len(), 1);
    let matched_entry = store.get_by_id(tag_matches[0].entry_id).unwrap();
    assert!(matched_entry.is_continuation);
    let spans = compute_match_spans(matched_entry, &tag_q);
    assert!(
        !spans.is_empty(),
        "compute_match_spans must highlight NullPointerException"
    );

    // Verify O(1) stats
    let stats = store.stats(10);
    assert_eq!(stats.level_counts[LogLevel::Error.index()], 4);
    assert_eq!(stats.level_counts[LogLevel::Info.index()], 1);
    assert_eq!(stats.level_counts[LogLevel::Warning.index()], 1);
    assert_eq!(stats.top_tags[0].tag, "AndroidRuntime");
    assert_eq!(stats.top_tags[0].count, 4);
}

#[test]
fn bugreport_zip_auto_extraction_and_jsonl_export_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("bugreport-pixel9-2026.zip");

    {
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("FS/data/misc/logd/logcat", opts).unwrap();
        zw.write_all(MULTILINE_SAMPLE.as_bytes()).unwrap();
        zw.finish().unwrap();
    }

    let entries = read_logs_from_file(&zip_path).expect("read bugreport-*.zip");
    assert!(entries.len() >= 6);

    // Export as JSONL and verify every line is valid JSON with expected fields
    let out_dir = dir.path().join("exports");
    let refs: Vec<&_> = entries.iter().collect();
    let jsonl_path = export_logs_with_format(&out_dir, &refs, "crash_export", ExportFormat::Jsonl)
        .expect("export jsonl");
    assert_eq!(
        jsonl_path.extension().and_then(|e| e.to_str()),
        Some("jsonl")
    );

    let content = std::fs::read_to_string(&jsonl_path).unwrap();
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), entries.len());
    for line in lines {
        let val: serde_json::Value = serde_json::from_str(line).expect("valid JSONL object");
        assert!(val.get("id").is_some());
        assert!(val.get("raw").is_some());
        assert!(val.get("level").is_some());
    }
}

#[test]
fn config_toml_theme_presets_and_package_empty_pids_filter() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.toml");
    std::fs::write(
        &cfg_path,
        r#"
theme = "solarized"
line_wrap = true
relative_time = true
mouse_enabled = false
max_lines = 250000

[[presets]]
name = "custom-crash"
description = "Custom crash preset"
query = "tag:AndroidRuntime"
stream = "error"
"#,
    )
    .unwrap();

    let cli = CliArgs::parse_from([
        "purr",
        "--preset",
        "custom-crash",
        "--package",
        "com.example.notrunning",
    ]);
    let config = AppConfig::from_config_file_and_cli(&cfg_path, &cli);
    assert_eq!(config.theme, ThemeName::Solarized);
    assert!(config.line_wrap);
    assert!(config.relative_time);
    assert!(!config.mouse_enabled);
    assert_eq!(config.max_lines, 250_000);
    assert!(config.find_preset("custom-crash").is_some());

    let mut state = AppState::new(&cli, &config);
    // Simulate --package active with 0 running PIDs: MUST match 0 lines, NOT flood all logs!
    state.package_pids = Some(Vec::new());
    state
        .store
        .push_batch(purr::adb::parse_logcat_lines(MULTILINE_SAMPLE.lines()));
    state.recompute_filter();
    assert_eq!(
        state.filtered.len(),
        0,
        "--package with empty PID list must filter to 0 lines, not flood all device logs"
    );

    // Once PID 2000 resolves, only PID 2000 lines match.
    state.package_pids = Some(vec![2000]);
    state.recompute_filter();
    assert_eq!(state.filtered.len(), 4);
}

#[cfg(unix)]
#[tokio::test]
async fn reconnect_boundary_deduplication_suppresses_replayed_lines() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let counter_file = dir.path().join("count.txt");
    let fake_adb = dir.path().join("fake_adb_reconnect.sh");

    // First run emits 2 lines and exits (simulating USB drop).
    // Second run replays the 2nd line (inclusive -T) plus a 3rd new line, then sleeps.
    let script = format!(
        r#"#!/bin/sh
COUNT_FILE="{}"
N=0
if [ -f "$COUNT_FILE" ]; then N=$(cat "$COUNT_FILE"); fi
N=$((N + 1))
echo "$N" > "$COUNT_FILE"

if [ "$N" -eq 1 ]; then
    echo "01-15 12:00:00.100  1000  1000 I TagA : First line"
    echo "01-15 12:00:00.200  1000  1000 I TagA : Boundary line"
    exit 1
else
    echo "--------- beginning of main"
    echo "01-15 12:00:00.200  1000  1000 I TagA : Boundary line"
    echo "01-15 12:00:00.300  1000  1000 I TagA : After reconnect"
    sleep 5
fi
"#,
        counter_file.display()
    );
    std::fs::write(&fake_adb, script).unwrap();
    std::fs::set_permissions(&fake_adb, std::fs::Permissions::from_mode(0o700)).unwrap();

    let client = RealAdbClient::new(&fake_adb);
    let mut handle = client
        .spawn_logcat_stream(LogcatStreamConfig {
            serial: "EMU-RECONN".to_owned(),
            extra_args: Vec::new(),
            since_timestamp: None,
        })
        .expect("spawn stream");

    let mut received = Vec::new();
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(500), handle.rx.recv()).await {
            Ok(Some(LogcatStreamEvent::Batch(batch))) => {
                received.extend(batch);
                if received.iter().any(|e| e.message == "After reconnect") {
                    break;
                }
            }
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    handle.stop();

    let messages: Vec<&str> = received
        .iter()
        .filter(|e| e.tag == "TagA")
        .map(|e| e.message.as_str())
        .collect();
    assert_eq!(
        messages,
        vec!["First line", "Boundary line", "After reconnect"],
        "Replayed boundary line on reconnect must be deduplicated cleanly"
    );
}

#[test]
fn sort_mode_relevance_and_trim_interaction() {
    let mut store = LogStore::new(100);
    store.push_batch(purr::adb::parse_logcat_lines(MULTILINE_SAMPLE.lines()));
    let q = parse_query("SystemServer");
    let opts = FilterOptions {
        stream_mode: StreamMode::Verbose,
        unique_mode: false,
        sort_mode: SortMode::Relevance,
        package_pids: None,
        trim_after_id: Some(2),
    };
    let res = store.filter(&q, &opts);
    assert_eq!(res.len(), 1);
    assert_eq!(
        store.get_by_id(res[0].entry_id).unwrap().tag,
        "SystemServer"
    );
}

#[test]
fn p0_utf8_esc_multibyte_does_not_panic_in_strip_or_ansi_parser() {
    let inputs = [
        "before \x1b\u{00e9} after",
        "\x1b\u{1f63a} cat",
        "01-15 12:00:00.100  1000  1001 I Tag : \x1b\u{00e9}caf\u{00e9}",
        "01-15 12:00:00.100  1000  1001 E Tag : \x1b[\u{00e9}m text",
    ];
    for raw in inputs {
        let stripped = purr::adb::strip_ansi(raw);
        assert!(!stripped.contains('\x1b'));
        let entry = purr::adb::parse_logcat_line(raw, 1);
        let spans =
            purr::ui::ansi::parse_ansi_line(&entry.message, ratatui::style::Style::default());
        let rendered: String = spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!rendered.contains('\x1b'));
    }
}

#[test]
fn p1_uid_format_bugreport_lines_parse_cleanly() {
    let line = "12-09 18:34:14.271  1000  1234  5678 E WifiService : Connection timeout";
    let entry = purr::adb::parse_logcat_line(line, 1);
    assert_eq!(entry.timestamp.as_deref(), Some("12-09 18:34:14.271"));
    assert_eq!(entry.pid, Some(1234));
    assert_eq!(entry.tid, Some(5678));
    assert_eq!(entry.level, LogLevel::Error);
    assert_eq!(entry.tag, "WifiService");
    assert_eq!(entry.message, "Connection timeout");
}

#[test]
fn p1_ctrl_alt_d_removes_positive_tag_before_negating_and_relevance_places_best_at_bottom() {
    use purr::engine::toggle_negated_tag_in_query;

    // Removing existing positive tag:Foo leaves empty query (not !tag:Foo)
    assert_eq!(toggle_negated_tag_in_query("tag:Foo", "Foo"), "");
    assert_eq!(toggle_negated_tag_in_query("err tag:Foo", "Foo"), "err");
    // When absent, appends !tag:Foo
    assert_eq!(toggle_negated_tag_in_query("err", "Foo"), "err !tag:Foo");

    // Relevance sort places highest-scoring match at the bottom (len - 1, matching fzf --tac)
    let mut store = LogStore::new(100);
    store.push(purr::adb::parse_logcat_line(
        "01-15 12:00:00.100  100  100 I OtherTag : mentions FooBar in passing",
        1,
    ));
    store.push(purr::adb::parse_logcat_line(
        "01-15 12:00:00.200  100  100 I FooBar : exact tag match",
        2,
    ));
    let q = parse_query("FooBar");
    let opts = FilterOptions {
        sort_mode: SortMode::Relevance,
        ..FilterOptions::default()
    };
    let res = store.filter(&q, &opts);
    assert_eq!(res.len(), 2);
    assert_eq!(
        store.get_by_id(res.last().unwrap().entry_id).unwrap().tag,
        "FooBar",
        "highest-scoring match must be at bottom (len - 1) matching fzf --tac"
    );
}

#[test]
fn round2_esc_multibyte_utf8_safe_across_model_and_display_remap() {
    use purr::model::{strip_ansi_and_controls, strip_ansi_single_line, LogEntry};
    use purr::ui::ansi::remap_match_spans_for_display;

    let hostile = "hello \x1b\u{00e9} \x1bPtmux;\x1b\\ \t\x1b[31mcaf\u{00e9}\x1b[0m";
    let clean = strip_ansi_and_controls(hostile);
    assert!(!clean.contains('\x1b'));
    let single = strip_ansi_single_line(hostile);
    assert!(!single.contains('\t'));
    assert!(!single.contains('\n'));

    // Continuation line inherits parent & strips ANSI without panicking on ESC+UTF-8
    let parent = purr::adb::parse_logcat_line("01-15 12:00:00.100  100  100 E Tag : header", 1);
    let cont = LogEntry::continuation_from(2, &parent, hostile.to_owned());
    assert!(!cont.message.contains('\x1b'));

    // Display span remapping on multi-byte ESC + tab input must not panic
    let remapped = remap_match_spans_for_display(hostile, &[(0, 5), (6, 12)]);
    assert!(!remapped.is_empty());
}

#[test]
fn round2_all_builtin_presets_parse_cleanly_and_match_realistic_android_logs() {
    let presets = purr::config::default_presets();
    assert_eq!(presets.len(), 5);

    let samples = [
        (
            "crashes",
            "01-15 12:00:00.100  100  100 E AndroidRuntime : FATAL EXCEPTION: main",
        ),
        (
            "anr",
            "01-15 12:00:00.200  100  100 E ActivityManager : ANR in com.example.app",
        ),
        (
            "gc",
            "01-15 12:00:00.300  100  100 I art : Background concurrent copying GC freed 12MB",
        ),
        (
            "oom",
            "01-15 12:00:00.400  100  100 E AndroidRuntime : java.lang.OutOfMemoryError: Failed",
        ),
        (
            "strictmode",
            "01-15 12:00:00.500  100  100 W StrictMode : StrictMode policy violation",
        ),
    ];

    for (name, line) in samples {
        let preset = presets
            .iter()
            .find(|p| p.name == name)
            .unwrap_or_else(|| panic!("missing built-in preset {name}"));
        let parsed = parse_query(&preset.query);
        assert!(
            parsed.error.is_none(),
            "preset {name} query {:?} failed to parse: {:?}",
            preset.query,
            parsed.error
        );
        let mut store = LogStore::new(10);
        store.push(purr::adb::parse_logcat_line(line, 1));
        let opts = FilterOptions {
            stream_mode: preset
                .stream
                .as_deref()
                .and_then(StreamMode::from_config_str)
                .unwrap_or(StreamMode::Verbose),
            ..FilterOptions::default()
        };
        let matches = store.filter(&parsed, &opts);
        assert_eq!(
            matches.len(),
            1,
            "preset {name} ({:?}) should match realistic sample line",
            preset.query
        );
    }
}

#[test]
fn round2_cnf_or_precedence_and_unix_path_safety() {
    let mut store = LogStore::new(20);
    store.push(purr::adb::parse_logcat_line(
        "01-15 12:00:00.100  100  100 E App : crash in worker",
        1,
    ));
    store.push(purr::adb::parse_logcat_line(
        "01-15 12:00:00.200  100  100 E App : anr in spam module",
        2,
    ));
    store.push(purr::adb::parse_logcat_line(
        "01-15 12:00:00.300  100  100 I Fs : opened /data/sms database",
        3,
    ));

    // CNF OR: `crash | anr !spam` == `(crash OR anr) AND !spam` -> matches ONLY line 1
    let q = parse_query("crash | anr !spam");
    assert!(q.error.is_none());
    let res = store.filter(&q, &FilterOptions::default());
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].entry_id, 1);

    // `/data/sms` must be treated as literal Exact substring, not regex `/data/` + invalid flags `sms`
    let path_q = parse_query("/data/sms");
    assert!(path_q.error.is_none());
    let path_res = store.filter(&path_q, &FilterOptions::default());
    assert_eq!(path_res.len(), 1);
    assert_eq!(path_res[0].entry_id, 3);
}

#[test]
fn round2_empty_adb_path_falls_back_to_adb_and_device_picker_sorts_ready_first() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use purr::adb::parse_devices_output;
    use purr::model::DeviceState;
    use purr::ui::input::handle_key_event;
    use purr::ui::state::ActiveModal;

    // Empty --adb-path / PURR_ADB_PATH="" falls back to "adb"
    let cli = CliArgs::parse_from(["purr", "--adb-path", ""]);
    assert_eq!(cli.adb_path_buf(), std::path::PathBuf::from("adb"));

    // parse_devices_output sorts ready devices first, then alphabetically
    let devs = parse_devices_output(
        "List of devices attached\n\
         Z-OFFLINE\toffline\n\
         R58-READY\tdevice model:Pixel_9\n\
         A-READY\tdevice model:Pixel_8\n",
    );
    assert_eq!(devs[0].serial, "A-READY");
    assert_eq!(devs[0].state, DeviceState::Device);
    assert_eq!(devs[1].serial, "R58-READY");
    assert_eq!(devs[2].serial, "Z-OFFLINE");

    // Typing "R58" in DevicePicker filters devices instead of triggering RefreshDevices on 'R'
    let config = AppConfig::from_env_and_cli(&cli);
    let mut state = AppState::new(&cli, &config);
    state.devices = devs;
    state.active_modal = ActiveModal::DevicePicker;

    for ch in ['R', '5', '8'] {
        let actions = handle_key_event(
            &mut state,
            KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
        );
        assert!(
            actions.is_empty(),
            "typing {ch} in DevicePicker should filter, not refresh"
        );
    }
    let filtered = state.filtered_devices();
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].serial, "R58-READY");
}
