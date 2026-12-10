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

//! Security regression test suite for `purr`.
//!
//! Verifies zero host shell injection across clipboard copy (Ctrl-Y / OSC-52),
//! logcat timestamps (`-T` & trim/untrim), F6 ADB command mode, bugreport
//! `getprop` path traversal, 0600 history file permissions, `EDITOR` no-eval,
//! package name validation, and ANSI terminal escape sanitization.

#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
use purr::adb::sanitize_filename_component;
use purr::adb::{
    parse_logcat_line, validate_logcat_timestamp, validate_package_name, AdbClient,
    LogcatStreamConfig, RealAdbClient,
};
#[cfg(unix)]
use purr::config::{ClipboardMode, EditorSpec};
use purr::engine::{parse_query, FilterOptions, LogStore};
#[cfg(unix)]
use purr::sysio::{copy_to_clipboard, open_in_editor, QueryHistory};
use purr::sysio::{format_osc52, format_osc52_checked};
use purr::ui::ansi::parse_ansi_line;

#[cfg(unix)]
static SCRIPT_EXEC_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(unix)]
fn write_executable_script(path: &std::path::Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::write(path, body).expect("write fake script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
        .expect("chmod 0700 fake script");
}

#[cfg(unix)]
#[tokio::test]
async fn security_ctrl_y_clipboard_blocks_shell_injection() {
    let _guard = SCRIPT_EXEC_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("pwn_clipboard");
    let captured = dir.path().join("captured_stdin.txt");
    let fake_clip = dir.path().join("fake_clip.sh");

    write_executable_script(
        &fake_clip,
        &format!("#!/bin/sh\ncat > \"{}\"\n", captured.display()),
    );

    let payload = format!(
        "01-15 12:34:56.789  1000  1001 E EvilTag : $(touch {}) `touch {}` '; touch {} ; #\" \x1b]52;c;evil\x07",
        sentinel.display(),
        sentinel.display(),
        sentinel.display()
    );

    let mode = ClipboardMode::External {
        program: fake_clip.to_string_lossy().into_owned(),
        args: Vec::new(),
    };

    let backend = copy_to_clipboard(&payload, &mode).expect("copy via external command");
    assert_eq!(backend, fake_clip.to_string_lossy());
    assert!(
        !sentinel.exists(),
        "clipboard payload must never be executed by a shell"
    );
    assert_eq!(std::fs::read_to_string(&captured).unwrap(), payload);
}

#[test]
fn security_osc52_neutralizes_escape_sequence_injection() {
    // Payloads containing raw BEL (\x07), ST (\x1b\\), and nested OSC sequences must be
    // base64-encoded so no unencoded ESC or BEL bytes can break out of OSC-52.
    let malicious = "normal\x07\x1b\\; rm -rf / \x1b]52;c;pwn\x07\x1bPtmux;\x1b\\";

    let plain = format_osc52(malicious, false, false);
    assert!(plain.starts_with("\x1b]52;c;"));
    assert!(plain.ends_with('\x07'));
    let inner = &plain["\x1b]52;c;".len()..plain.len() - 1];
    assert!(
        inner
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='),
        "OSC-52 body must be strictly base64, got: {inner:?}"
    );

    // tmux DCS passthrough also keeps payload strictly base64 inside the wrapper.
    let tmux_seq = format_osc52_checked(malicious, Some("tmux-256color"), true).unwrap();
    assert!(tmux_seq.starts_with("\x1bPtmux;\x1b\x1b]52;c;"));
    assert!(tmux_seq.ends_with("\x07\x1b\\"));
    let tmux_inner =
        &tmux_seq["\x1bPtmux;\x1b\x1b]52;c;".len()..tmux_seq.len() - "\x07\x1b\\".len()];
    assert!(tmux_inner
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='));
}

#[tokio::test]
async fn security_malicious_timestamps_rejected_in_reconnect_and_safe_in_trim() {
    let malicious_timestamps = [
        "01-15 12:34:56.789; touch /tmp/pwn",
        "$(touch /tmp/pwn)",
        "`id`",
        "--help",
        "01-15 12:34:56.789\n-c",
        "01-15 12:34:56.789 | sh",
        "../../etc/passwd",
        "",
    ];

    let client = RealAdbClient::new("/nonexistent/adb");
    for bad_ts in malicious_timestamps {
        assert!(
            !validate_logcat_timestamp(bad_ts),
            "timestamp should be rejected: {bad_ts:?}"
        );
        let res = client.spawn_logcat_stream(LogcatStreamConfig {
            serial: "EMU-1".to_owned(),
            extra_args: Vec::new(),
            since_timestamp: Some(bad_ts.to_owned()),
        });
        assert!(
            res.is_err(),
            "spawn_logcat_stream must reject malicious -T timestamp {bad_ts:?}"
        );
    }

    // Valid timestamps are accepted by the validator.
    assert!(validate_logcat_timestamp("01-15 12:34:56.789"));
    assert!(validate_logcat_timestamp("2026-01-15 12:34:56.789"));

    // In-memory trim/untrim with malicious timestamp string is purely string comparison (no exec).
    let mut store = LogStore::new(100);
    store.push(parse_logcat_line(
        "01-15 12:34:56.789  1000  1001 I Tag: hello",
        1,
    ));
    let query = parse_query("");
    let opts = FilterOptions::default();
    let _ = store.filter_since_timestamp(&query, &opts, Some("01-15 12:34:56.789; touch /tmp/pwn"));
}

#[cfg(unix)]
#[tokio::test]
async fn security_f6_adb_command_mode_zero_host_shell_interpretation() {
    let _guard = SCRIPT_EXEC_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("pwn_f6_host");
    let argv_log = dir.path().join("adb_argv.log");
    let fake_adb = dir.path().join("fake_adb.sh");

    write_executable_script(
        &fake_adb,
        &format!(
            "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\" >> \"{}\"; done\nprintf 'ok-from-device\\n'\n",
            argv_log.display()
        ),
    );

    let client = RealAdbClient::new(&fake_adb);
    let malicious_cmd = format!(
        "echo hi; touch {} | cat && $(touch {}) `touch {}`",
        sentinel.display(),
        sentinel.display(),
        sentinel.display()
    );

    let res = client
        .run_shell_command("SERIAL-123", &malicious_cmd)
        .await
        .expect("run_shell_command succeeded");

    assert_eq!(res.exit_code, 0);
    assert_eq!(res.stdout_lines, vec!["ok-from-device"]);
    assert!(
        !sentinel.exists(),
        "F6 command must NEVER be interpreted by a host shell"
    );

    let recorded: Vec<String> = std::fs::read_to_string(&argv_log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(
        recorded,
        vec![
            "-s".to_owned(),
            "SERIAL-123".to_owned(),
            "shell".to_owned(),
            malicious_cmd,
        ],
        "command must be passed verbatim as a single argv element to `adb -s <serial> shell <cmd>`"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn security_bugreport_getprop_path_traversal_sanitized() {
    let _guard = SCRIPT_EXEC_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let out_dir = dir.path().join("bugreports");
    let fake_adb = dir.path().join("fake_adb.sh");

    // Fake adb returns a hostile path-traversal model string on getprop, and creates the target zip.
    write_executable_script(
        &fake_adb,
        r#"#!/bin/sh
if [ "$3" = "shell" ] && [ "$4" = "getprop" ]; then
    printf '../../etc/evil/../../pwned\n'
    exit 0
fi
if [ "$3" = "bugreport" ]; then
    printf 'fake-zip' > "$4"
    exit 0
fi
exit 1
"#,
    );

    // Pure sanitizer checks
    for hostile in [
        "../../etc/passwd",
        "../foo/bar",
        "/abs/path/evil",
        "Pixel\0/../../pwn",
        "...",
        "   ",
    ] {
        let safe = sanitize_filename_component(hostile);
        assert!(!safe.is_empty());
        assert!(!safe.contains('/'));
        assert!(!safe.contains('\\'));
        assert!(!safe.contains(".."));
        assert!(!safe.contains('\0'));
    }

    let client = RealAdbClient::new(&fake_adb);
    let zip_path = client
        .capture_bugreport("../../serial/../../evil", &out_dir)
        .await
        .expect("capture_bugreport succeeded");

    assert!(zip_path.exists(), "bugreport file should be created");
    assert_eq!(
        zip_path.parent().unwrap().canonicalize().unwrap(),
        out_dir.canonicalize().unwrap(),
        "bugreport output MUST stay strictly inside output_dir"
    );
    let fname = zip_path.file_name().unwrap().to_string_lossy();
    assert!(!fname.contains(".."));
    assert!(!fname.contains('/'));
    assert!(fname.starts_with("bugreport_"));
    assert!(fname.ends_with(".zip"));
}

#[cfg(unix)]
#[test]
fn security_history_file_0600_and_dir_0700_permissions() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("purr_state");
    let history_path: PathBuf = nested.join("history.txt");

    let mut history = QueryHistory::load(&history_path, 50).unwrap();
    // Include regex metacharacters and shell payloads in query history.
    history.push("[unclosed(regex.*".to_owned());
    history.push("$(touch /tmp/pwn)".to_owned());
    history.push("[unclosed(regex.*".to_owned()); // dedup move-to-top without regex panic
    history.save().unwrap();

    let dir_mode = std::fs::metadata(&nested).unwrap().permissions().mode() & 0o777;
    let file_mode = std::fs::metadata(&history_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;

    assert_eq!(dir_mode, 0o700, "history parent directory must be 0700");
    assert_eq!(file_mode, 0o600, "history file must be 0600");

    let reloaded = QueryHistory::load(&history_path, 50).unwrap();
    assert_eq!(
        reloaded.entries(),
        &["[unclosed(regex.*", "$(touch /tmp/pwn)"]
    );
}

#[cfg(unix)]
#[test]
fn security_editor_no_shell_eval() {
    let dir = tempfile::tempdir().unwrap();
    let sentinel = dir.path().join("pwn_editor");

    // Hostile EDITOR string with shell command chaining must NOT be eval'd.
    let hostile_editor = format!("nonexistent_editor_bin; touch {}", sentinel.display());
    let spec = EditorSpec::parse_no_shell(&hostile_editor).unwrap();
    assert_eq!(spec.program, "nonexistent_editor_bin;");

    let err = open_in_editor(&["sample log line".to_owned()], &spec);
    assert!(
        err.is_err(),
        "launching non-existent literal program with semicolon must fail cleanly"
    );
    assert!(
        !sentinel.exists(),
        "EDITOR value must never be passed through sh -c / eval"
    );
}

#[tokio::test]
async fn security_package_name_validation_rejects_injection() {
    let client = RealAdbClient::new("/nonexistent/adb");
    for bad_pkg in [
        "com.example; id",
        "$(whoami)",
        "com.example|cat",
        "../etc/passwd",
        "",
    ] {
        assert!(!validate_package_name(bad_pkg));
        assert!(client.resolve_package_pids("EMU-1", bad_pkg).await.is_err());
    }
    assert!(validate_package_name("com.google.android.gms"));
}

#[test]
fn security_ansi_parser_strips_osc_and_control_injection() {
    // Untrusted logcat line containing OSC title/clipboard injection and CSI clear-screen.
    let hostile =
        "hello \x1b]0;pwned-title\x07\x1b]52;c;ZXZpbA==\x07\x1b[2J\x1b[31mred\x1b[0m world";
    let spans = parse_ansi_line(hostile, ratatui::style::Style::default());
    let rendered: String = spans.iter().map(|s| s.content.as_ref()).collect();
    assert_eq!(rendered, "hello red world");
    assert!(!rendered.contains('\x1b'));
    assert!(!rendered.contains('\x07'));
}
