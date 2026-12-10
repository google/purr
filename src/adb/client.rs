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

//! Production [`AdbClient`] implementation backed by `tokio::process::Command`.
//!
//! Security invariant: EVERY `adb` invocation uses `Command::new(&self.adb_path)` with
//! explicit `.arg(...)` / `.args(...)` vectors and `.kill_on_drop(true)`. There is ZERO
//! host shell (`sh -c`, `cmd /C`, `eval`) anywhere in this module.

use std::cmp::Ordering as CmpOrdering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Local;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::{mpsc, watch};
use tokio::time::{interval, sleep, MissedTickBehavior};

use crate::adb::parser::{
    parse_devices_output, parse_gms_version, parse_pidof_output, sanitize_control_chars,
    LogcatLineParser,
};
use crate::adb::sanitize::{
    sanitize_filename_component, validate_extra_logcat_args, validate_logcat_timestamp,
    validate_package_name,
};
use crate::adb::{AdbClient, BoxFuture, LogcatStreamConfig, LogcatStreamEvent, LogcatStreamHandle};
use crate::model::{
    parse_timestamp_ms, AdbCommandResult, ConnectionState, DeviceInfo, DeviceState, LogEntry,
};

/// Bounded channel capacity for logcat stream batches.
const STREAM_CHANNEL_CAPACITY: usize = 256;
/// Maximum number of log entries accumulated before flushing a batch.
const STREAM_BATCH_MAX: usize = 128;
/// Periodic flush cadence for partial batches during active streaming.
const STREAM_FLUSH_INTERVAL: Duration = Duration::from_millis(20);
/// Base reconnect backoff delay (doubles each attempt up to `MAX_RECONNECT_BACKOFF`).
const BASE_RECONNECT_BACKOFF: Duration = Duration::from_millis(250);
/// Upper bound on exponential reconnect backoff.
const MAX_RECONNECT_BACKOFF: Duration = Duration::from_secs(10);
/// Maximum bytes of stderr tail retained by the concurrent logcat stderr drainer.
const MAX_STDERR_TAIL_BYTES: usize = 64 * 1024;
/// Grace period before declaring an idle stream (with no `waiting for device` on stderr) connected.
const IDLE_CONNECTED_GRACE: Duration = Duration::from_millis(250);

/// Process-wide monotonic sequence counter ensuring concurrent `capture_bugreport` calls
/// in the same second never collide on the same target filename.
static BUGREPORT_SEQ: AtomicU64 = AtomicU64::new(1);

/// Production [`AdbClient`] invoking the real `adb` binary via `tokio::process::Command`.
#[derive(Debug, Clone)]
pub struct RealAdbClient {
    pub adb_path: PathBuf,
}

impl RealAdbClient {
    pub fn new(adb_path: impl Into<PathBuf>) -> Self {
        Self {
            adb_path: adb_path.into(),
        }
    }

    /// Builds a base `adb` command with `kill_on_drop(true)` and null stdin.
    fn base_command(&self) -> Command {
        let mut cmd = Command::new(&self.adb_path);
        cmd.stdin(Stdio::null()).kill_on_drop(true);
        cmd
    }

    /// Builds an `adb -s <serial>` command with `kill_on_drop(true)`.
    fn device_command(&self, serial: &str) -> Command {
        let mut cmd = self.base_command();
        cmd.arg("-s").arg(serial);
        cmd
    }

    /// Reads a single Android system property via `adb -s <serial> shell getprop <prop>`.
    async fn getprop(&self, serial: &str, prop: &str) -> Result<Option<String>> {
        let output = self
            .device_command(serial)
            .arg("shell")
            .arg("getprop")
            .arg(prop)
            .output()
            .await
            .with_context(|| format!("failed to run adb getprop {prop}"))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            bail!(
                "adb getprop {prop} failed (exit {:?}): {stderr}",
                output.status.code()
            );
        }

        let raw_val = String::from_utf8_lossy(&output.stdout);
        let val = sanitize_control_chars(raw_val.trim(), false);
        if val.is_empty() {
            Ok(None)
        } else {
            Ok(Some(val))
        }
    }

    /// Best-effort query of Google Play Services version via `dumpsys package com.google.android.gms`.
    async fn get_gms_version(&self, serial: &str) -> Option<String> {
        let output = self
            .device_command(serial)
            .arg("shell")
            .arg("dumpsys")
            .arg("package")
            .arg("com.google.android.gms")
            .output()
            .await
            .ok()?;

        if !output.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        parse_gms_version(&stdout)
    }
}

/// Computes bounded exponential backoff for reconnect attempt `attempt` (1-indexed).
pub(crate) fn reconnect_backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(6);
    let factor = 1u32 << shift;
    BASE_RECONNECT_BACKOFF
        .saturating_mul(factor)
        .min(MAX_RECONNECT_BACKOFF)
}

/// Builds the argument list for `adb -s <serial> logcat ...` (excluding the `adb` binary path).
pub(crate) fn build_logcat_args(
    serial: &str,
    extra_args: &[String],
    since_timestamp: Option<&str>,
) -> Vec<String> {
    let mut args = Vec::with_capacity(7 + extra_args.len());
    args.push("-s".to_owned());
    args.push(serial.to_owned());
    args.push("logcat".to_owned());
    args.push("-v".to_owned());
    args.push("threadtime".to_owned());
    for extra in extra_args {
        args.push(extra.clone());
    }
    if let Some(ts) = since_timestamp {
        if validate_logcat_timestamp(ts) {
            args.push("-T".to_owned());
            args.push(ts.to_owned());
        }
    }
    args.push("*:V".to_owned());
    args
}

impl AdbClient for RealAdbClient {
    fn list_devices(&self) -> BoxFuture<'_, Result<Vec<DeviceInfo>>> {
        Box::pin(async move {
            let output = self
                .base_command()
                .arg("devices")
                .arg("-l")
                .output()
                .await
                .with_context(|| format!("failed to execute {}", self.adb_path.display()))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                bail!(
                    "adb devices -l failed (exit {:?}): {stderr}",
                    output.status.code()
                );
            }

            let stdout = String::from_utf8_lossy(&output.stdout);
            Ok(parse_devices_output(&stdout))
        })
    }

    fn get_device_info<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<DeviceInfo>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }

            let (model_res, sdk_res, fp_res, vendor_name_res, vendor_dev_res, gms_version) = tokio::join!(
                self.getprop(serial, "ro.product.model"),
                self.getprop(serial, "ro.build.version.sdk"),
                self.getprop(serial, "ro.build.fingerprint"),
                self.getprop(serial, "ro.product.vendor.name"),
                self.getprop(serial, "ro.product.vendor.device"),
                self.get_gms_version(serial),
            );

            // If every getprop call failed, surface the first error rather than returning empty info.
            let model = match model_res {
                Err(err)
                    if sdk_res.is_err()
                        && fp_res.is_err()
                        && vendor_name_res.is_err()
                        && vendor_dev_res.is_err() =>
                {
                    return Err(err);
                }
                res => res.ok().flatten(),
            };
            let sdk = sdk_res.ok().flatten();
            let fingerprint = fp_res.ok().flatten();
            let product = vendor_name_res
                .ok()
                .flatten()
                .or_else(|| vendor_dev_res.ok().flatten());

            Ok(DeviceInfo {
                serial: serial.to_owned(),
                state: DeviceState::Device,
                model,
                sdk,
                fingerprint,
                product,
                gms_version,
            })
        })
    }

    fn spawn_logcat_stream(&self, config: LogcatStreamConfig) -> Result<LogcatStreamHandle> {
        if config.serial.trim().is_empty() {
            bail!("logcat stream requires a non-empty device serial");
        }
        validate_extra_logcat_args(&config.extra_args)?;
        if let Some(ref ts) = config.since_timestamp {
            if !validate_logcat_timestamp(ts) {
                bail!("invalid logcat timestamp for -T: {ts:?}");
            }
        }

        let adb_path = self.adb_path.clone();
        let (tx, rx) = mpsc::channel(STREAM_CHANNEL_CAPACITY);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let task = tokio::spawn(run_logcat_stream_loop(adb_path, config, tx, cancel_rx));
        Ok(LogcatStreamHandle::new(rx, cancel_tx, task))
    }

    fn run_shell_command<'a>(
        &'a self,
        serial: &'a str,
        command: &'a str,
    ) -> BoxFuture<'a, Result<AdbCommandResult>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }
            // Pass `command` directly as a single argument to `adb -s <serial> shell <command>`.
            // It is NEVER interpreted by any host shell.
            let output = self
                .device_command(serial)
                .arg("shell")
                .arg(command)
                .output()
                .await
                .with_context(|| format!("failed to run adb shell command on {serial}"))?;

            let stdout_lines = String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect();
            let stderr_lines = String::from_utf8_lossy(&output.stderr)
                .lines()
                .map(|l| l.trim_end_matches('\r').to_owned())
                .collect();
            let exit_code = output.status.code().unwrap_or(-1);

            Ok(AdbCommandResult {
                command: command.to_owned(),
                stdout_lines,
                stderr_lines,
                exit_code,
            })
        })
    }

    fn clear_logcat<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }
            let output = self
                .device_command(serial)
                .arg("logcat")
                .arg("-c")
                .output()
                .await
                .with_context(|| format!("failed to run adb logcat -c on {serial}"))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                bail!(
                    "adb logcat -c failed (exit {:?}): {stderr}",
                    output.status.code()
                );
            }
            Ok(())
        })
    }

    fn capture_bugreport<'a>(
        &'a self,
        serial: &'a str,
        output_dir: &'a Path,
    ) -> BoxFuture<'a, Result<PathBuf>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }

            let raw_model = self
                .getprop(serial, "ro.product.model")
                .await
                .ok()
                .flatten()
                .unwrap_or_else(|| "device".to_owned());

            let safe_model = sanitize_filename_component(&raw_model);
            let safe_serial = sanitize_filename_component(serial);
            let ts = Local::now().format("%Y%m%d_%H%M%S");

            tokio::fs::create_dir_all(output_dir)
                .await
                .with_context(|| {
                    format!(
                        "failed to create bugreport directory {}",
                        output_dir.display()
                    )
                })?;

            // Atomic sequence-numbered filename selection so concurrent same-second captures
            // never race on the same path and clobber each other.
            let base_stem = format!("bugreport_{safe_model}_{safe_serial}_{ts}");
            let mut seq = BUGREPORT_SEQ.fetch_add(1, Ordering::Relaxed);
            let mut target_path = if seq == 1 {
                output_dir.join(format!("{base_stem}.zip"))
            } else {
                output_dir.join(format!("{base_stem}_{seq}.zip"))
            };
            while tokio::fs::try_exists(&target_path).await.unwrap_or(false) {
                seq = BUGREPORT_SEQ.fetch_add(1, Ordering::Relaxed);
                target_path = output_dir.join(format!("{base_stem}_{seq}.zip"));
            }

            // Intentionally omit `kill_on_drop(true)` so quitting purr does not SIGKILL an
            // in-flight `adb bugreport` capture.
            let mut cmd = Command::new(&self.adb_path);
            cmd.stdin(Stdio::null())
                .arg("-s")
                .arg(serial)
                .arg("bugreport")
                .arg(&target_path);

            let output = cmd
                .output()
                .await
                .with_context(|| format!("failed to execute adb bugreport on {serial}"))?;

            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();

            if !output.status.success() {
                bail!(
                    "adb bugreport failed (exit {:?}): {}",
                    output.status.code(),
                    combine_stdout_stderr(&stdout, &stderr)
                );
            }

            let meta = tokio::fs::metadata(&target_path).await.with_context(|| {
                format!(
                    "adb bugreport exited 0 but output file was not created at {}: {}",
                    target_path.display(),
                    combine_stdout_stderr(&stdout, &stderr)
                )
            })?;
            if !meta.is_file() || meta.len() == 0 {
                bail!(
                    "adb bugreport produced invalid or empty output at {}: {}",
                    target_path.display(),
                    combine_stdout_stderr(&stdout, &stderr)
                );
            }

            Ok(target_path)
        })
    }

    fn resolve_package_pids<'a>(
        &'a self,
        serial: &'a str,
        package: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u32>>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }
            if !validate_package_name(package) {
                return Err(anyhow!(
                    "invalid Android package name (must match [A-Za-z0-9._]): {package:?}"
                ));
            }

            let output = self
                .device_command(serial)
                .arg("shell")
                .arg("pidof")
                .arg(package)
                .output()
                .await
                .with_context(|| format!("failed to run pidof {package} on {serial}"))?;

            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();

            if !output.status.success() {
                // `pidof` returns exit code 1 with empty stderr when the package is not running.
                if output.status.code() == Some(1) && stderr.is_empty() {
                    return Ok(Vec::new());
                }
                bail!(
                    "adb shell pidof {package} failed (exit {:?}): {stderr}",
                    output.status.code()
                );
            }

            Ok(parse_pidof_output(&stdout))
        })
    }

    fn version(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async move {
            let output = self
                .base_command()
                .arg("version")
                .output()
                .await
                .with_context(|| format!("failed to execute {}", self.adb_path.display()))?;

            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
                bail!(
                    "adb version failed (exit {:?}): {stderr}",
                    output.status.code()
                );
            }

            Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
        })
    }
}

fn combine_stdout_stderr(stdout: &str, stderr: &str) -> String {
    match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => "no output".to_owned(),
        (false, true) => stdout.to_owned(),
        (true, false) => stderr.to_owned(),
        (false, false) => format!("stderr: {stderr}; stdout: {stdout}"),
    }
}

/// Parses the sub-second fractional digits of a logcat timestamp into nanoseconds (`0..10^9`).
fn parse_subsec_nanos(ts: &str) -> Option<u32> {
    let (_, frac) = ts.rsplit_once('.')?;
    if !(3..=9).contains(&frac.len()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut val = frac.parse::<u32>().ok()?;
    for _ in frac.len()..9 {
        val = val.saturating_mul(10);
    }
    Some(val)
}

/// Compares two logcat timestamps at full nanosecond precision (`-v threadtime`/`usec`/`nsec`).
fn compare_logcat_timestamps(a: &str, b: &str) -> Option<CmpOrdering> {
    let a_ms = parse_timestamp_ms(a)?;
    let b_ms = parse_timestamp_ms(b)?;
    match a_ms.cmp(&b_ms) {
        CmpOrdering::Equal => {
            let a_ns = parse_subsec_nanos(a).unwrap_or(0);
            let b_ns = parse_subsec_nanos(b).unwrap_or(0);
            Some(a_ns.cmp(&b_ns))
        }
        ord => Some(ord),
    }
}

/// Tracks raw lines emitted at the most recent valid logcat timestamp so reconnecting with
/// inclusive `adb logcat -T <last_ts>` never replays already-emitted boundary lines.
#[derive(Debug, Default)]
struct BoundaryDeduper {
    last_valid_ts: Option<String>,
    /// Multiset of raw lines emitted at `last_valid_ts` (counts handle identical lines in the same ts).
    emitted_at_last_ts: HashMap<String, usize>,
    /// Remaining boundary duplicates to suppress on the current reconnected stream.
    pending_skip: HashMap<String, usize>,
}

impl BoundaryDeduper {
    fn new(initial_ts: Option<String>) -> Self {
        Self {
            last_valid_ts: initial_ts,
            emitted_at_last_ts: HashMap::new(),
            pending_skip: HashMap::new(),
        }
    }

    fn last_valid_ts(&self) -> Option<&str> {
        self.last_valid_ts.as_deref()
    }

    /// Arms boundary deduplication for a new reconnected stream using the lines already
    /// emitted at `last_valid_ts`.
    fn begin_reconnect(&mut self) {
        if self.last_valid_ts.is_some() && !self.emitted_at_last_ts.is_empty() {
            self.pending_skip = self.emitted_at_last_ts.clone();
        } else {
            self.pending_skip.clear();
        }
    }

    /// Returns `true` if `entry` is a replayed boundary duplicate that should be skipped.
    /// Otherwise records `entry` as emitted (advancing `last_valid_ts` monotonically at full
    /// sub-millisecond precision) and returns `false`.
    fn should_skip_and_record(&mut self, entry: &LogEntry) -> bool {
        if !self.pending_skip.is_empty() {
            if entry.timestamp.as_deref() == self.last_valid_ts.as_deref() {
                if let Some(remaining) = self.pending_skip.get_mut(&entry.raw) {
                    *remaining -= 1;
                    if *remaining == 0 {
                        self.pending_skip.remove(&entry.raw);
                    }
                    return true;
                }
            } else if entry.timestamp.is_some() {
                // Moved past the boundary timestamp; no further duplicates possible.
                self.pending_skip.clear();
            }
        }

        if let Some(ref ts) = entry.timestamp {
            if validate_logcat_timestamp(ts) {
                // Advance `last_valid_ts` monotonically (`>=`) at full sub-millisecond precision
                // so out-of-order older logcat ring buffers or `-v usec`/`-v nsec` timestamps
                // never regress `-T`.
                let is_older = self
                    .last_valid_ts
                    .as_deref()
                    .and_then(|prev| compare_logcat_timestamps(ts, prev))
                    == Some(CmpOrdering::Less);
                if !is_older {
                    if self.last_valid_ts.as_deref() != Some(ts.as_str()) {
                        self.last_valid_ts = Some(ts.clone());
                        self.emitted_at_last_ts.clear();
                    }
                    *self
                        .emitted_at_last_ts
                        .entry(entry.raw.clone())
                        .or_insert(0) += 1;
                }
            }
        }

        false
    }
}

/// Continuously drains child `stderr` into a bounded tail buffer (`MAX_STDERR_TAIL_BYTES`)
/// so verbose stderr output can never fill the OS pipe buffer and deadlock `stdout`.
/// Signals `waiting_tx` whenever `- waiting for device -` is observed across accumulated stderr.
async fn drain_stderr_pipe(
    mut stderr: tokio::process::ChildStderr,
    waiting_tx: watch::Sender<bool>,
) -> String {
    let mut tail: Vec<u8> = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut waiting_signalled = false;

    loop {
        match stderr.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let slice = &chunk[..n];

                if slice.len() >= MAX_STDERR_TAIL_BYTES {
                    tail.clear();
                    tail.extend_from_slice(&slice[slice.len() - MAX_STDERR_TAIL_BYTES..]);
                } else {
                    let overflow = tail
                        .len()
                        .saturating_add(slice.len())
                        .saturating_sub(MAX_STDERR_TAIL_BYTES);
                    if overflow > 0 {
                        tail.drain(..overflow);
                    }
                    tail.extend_from_slice(slice);
                }

                // Scan across accumulated tail window (`n + 32` bytes) so a message split
                // across consecutive `read()` calls (e.g. `"- waiting "` + `"for device -"`)
                // is still detected reliably.
                if !waiting_signalled {
                    let scan_start = tail.len().saturating_sub(n.saturating_add(32));
                    let recent = String::from_utf8_lossy(&tail[scan_start..]);
                    if recent.to_ascii_lowercase().contains("waiting for device") {
                        waiting_signalled = true;
                        let _ = waiting_tx.send(true);
                    }
                }
            }
        }
    }

    String::from_utf8_lossy(&tail).trim().to_owned()
}

async fn run_logcat_stream_loop(
    adb_path: PathBuf,
    config: LogcatStreamConfig,
    tx: mpsc::Sender<LogcatStreamEvent>,
    mut cancel_rx: watch::Receiver<bool>,
) {
    let mut next_id: u64 = 1;
    let mut deduper = BoundaryDeduper::new(config.since_timestamp.clone());
    let mut parser = LogcatLineParser::new();
    let mut attempt: u32 = 0;

    loop {
        if *cancel_rx.borrow() {
            break;
        }

        if attempt == 0
            && tx
                .send(LogcatStreamEvent::State(ConnectionState::Connecting))
                .await
                .is_err()
        {
            break;
        }

        let args = build_logcat_args(&config.serial, &config.extra_args, deduper.last_valid_ts());

        let mut cmd = Command::new(&adb_path);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(err) => {
                attempt = attempt.saturating_add(1);
                let msg = format!("failed to spawn {}: {err}", adb_path.display());
                let _ = tx.send(LogcatStreamEvent::Error(msg.clone())).await;
                if tx
                    .send(LogcatStreamEvent::State(ConnectionState::Reconnecting {
                        serial: config.serial.clone(),
                        attempt,
                        last_error: Some(msg),
                    }))
                    .await
                    .is_err()
                {
                    break;
                }
                if wait_or_cancel(reconnect_backoff(attempt), &mut cancel_rx).await {
                    break;
                }
                continue;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill().await;
            let _ = child.wait().await;
            break;
        };
        let (waiting_tx, mut waiting_rx) = watch::channel(false);
        let mut stderr_task = child
            .stderr
            .take()
            .map(|err_pipe| tokio::spawn(drain_stderr_pipe(err_pipe, waiting_tx)));

        parser.reset();
        if attempt > 0 {
            deduper.begin_reconnect();
        }

        let mut reader = BufReader::new(stdout);
        let mut raw_buf: Vec<u8> = Vec::with_capacity(512);
        let mut batch: Vec<LogEntry> = Vec::with_capacity(STREAM_BATCH_MAX);
        let mut flush_tick = interval(STREAM_FLUSH_INTERVAL);
        flush_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

        let mut cancelled = false;
        let mut receiver_closed = false;
        let mut connected_emitted = false;
        let mut saw_waiting_for_device = false;
        let mut received_real_line = false;
        let connect_grace = sleep(IDLE_CONNECTED_GRACE);
        tokio::pin!(connect_grace);

        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        cancelled = true;
                        break;
                    }
                }
                Ok(()) = waiting_rx.changed(), if !saw_waiting_for_device => {
                    if *waiting_rx.borrow() {
                        saw_waiting_for_device = true;
                        if !connected_emitted {
                            let state = if attempt == 0 {
                                ConnectionState::Connecting
                            } else {
                                ConnectionState::Reconnecting {
                                    serial: config.serial.clone(),
                                    attempt,
                                    last_error: Some("waiting for device".to_owned()),
                                }
                            };
                            if tx.send(LogcatStreamEvent::State(state)).await.is_err() {
                                receiver_closed = true;
                                break;
                            }
                        }
                    }
                }
                () = &mut connect_grace, if !connected_emitted && !saw_waiting_for_device => {
                    connected_emitted = true;
                    if tx
                        .send(LogcatStreamEvent::State(ConnectionState::Connected(
                            config.serial.clone(),
                        )))
                        .await
                        .is_err()
                    {
                        receiver_closed = true;
                        break;
                    }
                }
                read_res = reader.read_until(b'\n', &mut raw_buf) => {
                    match read_res {
                        Ok(0) => {
                            // EOF: adb logcat exited (e.g. device disconnected).
                            break;
                        }
                        Ok(_) => {
                            if !connected_emitted {
                                connected_emitted = true;
                                if tx
                                    .send(LogcatStreamEvent::State(ConnectionState::Connected(
                                        config.serial.clone(),
                                    )))
                                    .await
                                    .is_err()
                                {
                                    receiver_closed = true;
                                    break;
                                }
                            }
                            while matches!(raw_buf.last(), Some(b'\n' | b'\r')) {
                                raw_buf.pop();
                            }
                            let line = String::from_utf8_lossy(&raw_buf);
                            let entry = parser.parse_line(&line, next_id);
                            raw_buf.clear();

                            if deduper.should_skip_and_record(&entry) {
                                continue;
                            }

                            // Only reset backoff attempt counter after a real non-banner,
                            // non-skipped line so rapid crash loops still back off.
                            let is_banner = entry.timestamp.is_none()
                                && entry.raw.starts_with("--------- ");
                            if !received_real_line && !is_banner {
                                received_real_line = true;
                                attempt = 0;
                            }

                            next_id = next_id.saturating_add(1);
                            batch.push(entry);

                            if batch.len() >= STREAM_BATCH_MAX {
                                let to_send = std::mem::replace(
                                    &mut batch,
                                    Vec::with_capacity(STREAM_BATCH_MAX),
                                );
                                if tx.send(LogcatStreamEvent::Batch(to_send)).await.is_err() {
                                    receiver_closed = true;
                                    break;
                                }
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(LogcatStreamEvent::Error(
                                format!("error reading logcat stream: {err}")
                            )).await;
                            break;
                        }
                    }
                }
                _ = flush_tick.tick() => {
                    if !batch.is_empty() {
                        let to_send = std::mem::replace(
                            &mut batch,
                            Vec::with_capacity(STREAM_BATCH_MAX),
                        );
                        if tx.send(LogcatStreamEvent::Batch(to_send)).await.is_err() {
                            receiver_closed = true;
                            break;
                        }
                    }
                }
            }
        }

        if !batch.is_empty()
            && !cancelled
            && !receiver_closed
            && tx.send(LogcatStreamEvent::Batch(batch)).await.is_err()
        {
            receiver_closed = true;
        }

        if cancelled || receiver_closed {
            let _ = child.kill().await;
            if let Some(handle) = stderr_task.take() {
                handle.abort();
            }
            let _ = child.wait().await;
            break;
        }

        // Collect child exit status and drained stderr while remaining responsive to cancel_rx.
        let status = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() {
                    let _ = child.kill().await;
                    if let Some(handle) = stderr_task.take() {
                        handle.abort();
                    }
                    let _ = child.wait().await;
                    break;
                }
                child.wait().await.ok()
            }
            res = child.wait() => res.ok(),
        };

        let stderr_text = if let Some(mut handle) = stderr_task.take() {
            if *cancel_rx.borrow() {
                handle.abort();
                break;
            }
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        handle.abort();
                        break;
                    }
                    handle.await.unwrap_or_default()
                }
                res = &mut handle => res.unwrap_or_default(),
            }
        } else {
            String::new()
        };

        let last_error = if !stderr_text.is_empty() {
            Some(stderr_text)
        } else {
            status.map(|s| format!("adb logcat exited with {s}"))
        };

        attempt = attempt.saturating_add(1);
        if tx
            .send(LogcatStreamEvent::State(ConnectionState::Reconnecting {
                serial: config.serial.clone(),
                attempt,
                last_error,
            }))
            .await
            .is_err()
        {
            break;
        }

        if wait_or_cancel(reconnect_backoff(attempt), &mut cancel_rx).await {
            break;
        }
    }
}

/// Sleeps for `dur`, returning `true` if cancellation was signalled before the sleep elapsed.
async fn wait_or_cancel(dur: Duration, cancel_rx: &mut watch::Receiver<bool>) -> bool {
    if *cancel_rx.borrow() {
        return true;
    }
    tokio::select! {
        _ = sleep(dur) => false,
        _ = cancel_rx.changed() => *cancel_rx.borrow(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes tests that write and execute temporary fake-`adb` shell scripts so
    /// concurrent `fork()` + `execve()` calls on Linux never hit `ETXTBSY (os error 26)`.
    #[cfg(unix)]
    static FAKE_ADB_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[test]
    fn build_logcat_args_validates_timestamp_and_appends_verbose_filter() {
        let args = build_logcat_args(
            "emulator-5554",
            &["-b".into(), "main".into()],
            Some("01-15 12:34:56.789"),
        );
        assert_eq!(
            args,
            vec![
                "-s",
                "emulator-5554",
                "logcat",
                "-v",
                "threadtime",
                "-b",
                "main",
                "-T",
                "01-15 12:34:56.789",
                "*:V",
            ]
        );

        // Invalid timestamp is silently omitted by build_logcat_args as defense-in-depth.
        let args_bad_ts = build_logcat_args("emulator-5554", &[], Some("-c; rm -rf /"));
        assert_eq!(
            args_bad_ts,
            vec!["-s", "emulator-5554", "logcat", "-v", "threadtime", "*:V"]
        );
    }

    #[test]
    fn exponential_backoff_is_bounded() {
        assert_eq!(reconnect_backoff(1), Duration::from_millis(250));
        assert_eq!(reconnect_backoff(2), Duration::from_millis(500));
        assert_eq!(reconnect_backoff(3), Duration::from_secs(1));
        assert_eq!(reconnect_backoff(4), Duration::from_secs(2));
        assert_eq!(reconnect_backoff(5), Duration::from_secs(4));
        assert_eq!(reconnect_backoff(6), Duration::from_secs(8));
        assert_eq!(reconnect_backoff(7), MAX_RECONNECT_BACKOFF);
        assert_eq!(reconnect_backoff(100), MAX_RECONNECT_BACKOFF);
    }

    #[tokio::test]
    async fn spawn_logcat_stream_rejects_bad_inputs() {
        let client = RealAdbClient::new("adb");

        let empty_serial = client.spawn_logcat_stream(LogcatStreamConfig {
            serial: "".into(),
            extra_args: vec![],
            since_timestamp: None,
        });
        assert!(empty_serial.is_err());

        let bad_ts = client.spawn_logcat_stream(LogcatStreamConfig {
            serial: "emulator-5554".into(),
            extra_args: vec![],
            since_timestamp: Some("not-a-timestamp".into()),
        });
        assert!(bad_ts.is_err());

        let bad_arg = client.spawn_logcat_stream(LogcatStreamConfig {
            serial: "emulator-5554".into(),
            extra_args: vec!["-b\nmain".into()],
            since_timestamp: None,
        });
        assert!(bad_arg.is_err());
    }

    #[tokio::test]
    async fn resolve_package_pids_rejects_invalid_package() {
        let client = RealAdbClient::new("adb");
        let err = client
            .resolve_package_pids("emulator-5554", "com.bad; rm -rf /")
            .await;
        assert!(err.is_err());
    }

    #[test]
    fn boundary_deduper_skips_replayed_lines_and_keeps_new_ones() {
        let mut parser = LogcatLineParser::new();
        let mut deduper = BoundaryDeduper::new(None);

        let l1 = parser.parse_line("01-15 12:34:56.789  100  200 E TagA: crash", 1);
        let l2 = parser.parse_line("\tat com.example.Foo.run(Foo.java:10)", 2);
        let l3 = parser.parse_line("01-15 12:34:56.789  100  200 E TagA: crash", 3);
        assert!(!deduper.should_skip_and_record(&l1));
        assert!(!deduper.should_skip_and_record(&l2));
        assert!(!deduper.should_skip_and_record(&l3));
        assert_eq!(deduper.last_valid_ts(), Some("01-15 12:34:56.789"));

        // Simulate reconnect with `-T 01-15 12:34:56.789`.
        parser.reset();
        deduper.begin_reconnect();

        // Banner does not clear pending skips.
        let banner = parser.parse_line("--------- beginning of main", 4);
        assert!(!deduper.should_skip_and_record(&banner));

        // Exact boundary replays (including the 2 identical lines and continuation) are skipped.
        let r1 = parser.parse_line("01-15 12:34:56.789  100  200 E TagA: crash", 4);
        let r2 = parser.parse_line("\tat com.example.Foo.run(Foo.java:10)", 4);
        let r3 = parser.parse_line("01-15 12:34:56.789  100  200 E TagA: crash", 4);
        assert!(deduper.should_skip_and_record(&r1));
        assert!(deduper.should_skip_and_record(&r2));
        assert!(deduper.should_skip_and_record(&r3));

        // A 3rd identical line at the same ms (genuinely new!) is NOT skipped.
        let new_same_ms = parser.parse_line("01-15 12:34:56.789  100  200 E TagA: crash", 4);
        assert!(!deduper.should_skip_and_record(&new_same_ms));

        // Moving to a newer timestamp clears pending skips and advances `last_valid_ts`.
        let next = parser.parse_line("01-15 12:34:57.000  100  200 I TagB: next", 5);
        assert!(!deduper.should_skip_and_record(&next));
        assert_eq!(deduper.last_valid_ts(), Some("01-15 12:34:57.000"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn real_adb_client_subprocess_and_reconnect_flow() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = FAKE_ADB_TEST_LOCK.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let fake_adb = dir.path().join("fake-adb");
        let reconnect_marker = dir.path().join("reconnect_args.txt");
        let count_file = dir.path().join("logcat_count.txt");

        let script = format!(
            r#"#!/bin/sh
if [ "$1" = "version" ]; then
    echo "Android Debug Bridge version 1.0.41"
    exit 0
fi
if [ "$1" = "devices" ] && [ "$2" = "-l" ]; then
    echo "List of devices attached"
    echo "SER123 device product:panther model:Pixel_7 transport_id:1"
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "shell" ] && [ "$4" = "getprop" ]; then
    case "$5" in
        ro.product.model) echo "Pixel 7 Pro" ;;
        ro.build.version.sdk) echo "35" ;;
        ro.build.fingerprint) echo "google/cheetah/cheetah:15/AP3A/123:user/release-keys" ;;
        ro.product.vendor.name) echo "cheetah" ;;
        ro.product.vendor.device) echo "cheetah" ;;
    esac
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "shell" ] && [ "$4" = "dumpsys" ]; then
    echo "  versionName=24.15.14"
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "shell" ] && [ "$4" = "pidof" ]; then
    if [ "$5" = "com.example.app" ]; then
        echo "1234 5678"
        exit 0
    fi
    exit 1
fi
if [ "$1" = "-s" ] && [ "$3" = "shell" ]; then
    # Echo the exact raw 4th argument without evaluating it.
    printf 'ARG:%s\n' "$4"
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "logcat" ] && [ "$4" = "-c" ]; then
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "bugreport" ]; then
    echo "fake-zip" > "$4"
    exit 0
fi
if [ "$1" = "-s" ] && [ "$3" = "logcat" ]; then
    count=0
    if [ -f "{count}" ]; then
        count=$(cat "{count}")
    fi
    count=$((count + 1))
    echo "$count" > "{count}"
    if [ "$count" -eq 1 ]; then
        echo "01-15 12:34:56.789  100  200 E FirstTag: first line"
        printf '\tat com.example.App.crash(App.java:10)\n'
        exit 1
    else
        printf '%s\n' "$@" > "{marker}"
        # Simulate inclusive `-T 01-15 12:34:56.789` replaying the boundary lines before new ones.
        echo "--------- beginning of main"
        echo "01-15 12:34:56.789  100  200 E FirstTag: first line"
        printf '\tat com.example.App.crash(App.java:10)\n'
        echo "01-15 12:34:56.789  100  200 I SameMsNewTag: new line at boundary ms"
        echo "01-15 12:34:57.000  100  200 W SecondTag: resumed line"
        sleep 30
    fi
fi
exit 1
"#,
            count = count_file.display(),
            marker = reconnect_marker.display(),
        );

        std::fs::write(&fake_adb, script).unwrap();
        let mut perms = std::fs::metadata(&fake_adb).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_adb, perms).unwrap();

        let client = RealAdbClient::new(&fake_adb);

        assert!(client.version().await.unwrap().contains("1.0.41"));

        let devices = client.list_devices().await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].serial, "SER123");

        let info = client.get_device_info("SER123").await.unwrap();
        assert_eq!(info.model.as_deref(), Some("Pixel 7 Pro"));
        assert_eq!(info.sdk.as_deref(), Some("35"));
        assert_eq!(info.gms_version.as_deref(), Some("24.15.14"));

        // Verify shell metacharacters are NOT evaluated on the host!
        let shell_res = client
            .run_shell_command("SER123", "$(echo PWNED)")
            .await
            .unwrap();
        assert_eq!(shell_res.exit_code, 0);
        assert_eq!(shell_res.stdout_lines, vec!["ARG:$(echo PWNED)"]);

        client.clear_logcat("SER123").await.unwrap();

        let pids = client
            .resolve_package_pids("SER123", "com.example.app")
            .await
            .unwrap();
        assert_eq!(pids, vec![1234, 5678]);
        let no_pids = client
            .resolve_package_pids("SER123", "com.not.running")
            .await
            .unwrap();
        assert!(no_pids.is_empty());

        let br_dir = dir.path().join("bugreports");
        let br_path = client.capture_bugreport("SER123", &br_dir).await.unwrap();
        assert!(br_path.exists());
        assert!(br_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("bugreport_Pixel_7_Pro_SER123_"));

        // Verify logcat stream receives first line + continuation, auto-reconnects with -T,
        // deduplicates the replayed boundary lines, emits new same-ms & resumed lines,
        // and terminates cleanly on stop().
        let mut handle = client
            .spawn_logcat_stream(LogcatStreamConfig {
                serial: "SER123".into(),
                extra_args: vec![],
                since_timestamp: None,
            })
            .unwrap();

        let mut first_count = 0usize;
        let mut cont_count = 0usize;
        let mut saw_same_ms_new = false;
        let mut saw_reconnecting = false;
        let mut saw_second = false;

        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_second {
            let ev = tokio::time::timeout(Duration::from_secs(2), handle.rx.recv())
                .await
                .expect("timed out waiting for logcat stream event")
                .expect("stream closed unexpectedly");
            match ev {
                LogcatStreamEvent::Batch(entries) => {
                    for e in entries {
                        if e.tag == "FirstTag" && !e.is_continuation {
                            first_count += 1;
                        }
                        if e.tag == "FirstTag" && e.is_continuation {
                            cont_count += 1;
                            assert_eq!(e.level, crate::model::LogLevel::Error);
                            assert_eq!(e.pid, Some(100));
                        }
                        if e.tag == "SameMsNewTag" {
                            saw_same_ms_new = true;
                        }
                        if e.tag == "SecondTag" {
                            saw_second = true;
                        }
                    }
                }
                LogcatStreamEvent::State(ConnectionState::Reconnecting { attempt, .. }) => {
                    assert!(attempt >= 1);
                    saw_reconnecting = true;
                }
                _ => {}
            }
        }

        assert_eq!(
            first_count, 1,
            "replayed boundary FirstTag line must be deduplicated"
        );
        assert_eq!(
            cont_count, 1,
            "replayed boundary stack frame must be deduplicated"
        );
        assert!(saw_reconnecting, "expected Reconnecting state after EOF");
        assert!(
            saw_same_ms_new,
            "expected genuinely new line at boundary ms to be emitted"
        );
        assert!(saw_second, "expected SecondTag entry after reconnect");

        let reconnect_args = std::fs::read_to_string(&reconnect_marker).unwrap();
        assert!(
            reconnect_args.contains("-T\n01-15 12:34:56.789\n"),
            "expected reconnect to resume with -T last_ts, got:\n{reconnect_args}"
        );

        handle.stop();
        // Stream should close promptly after stop() kills the sleeping fake-adb child.
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while handle.rx.recv().await.is_some() {}
        })
        .await;
        assert!(closed.is_ok(), "stream did not close promptly after stop()");
    }

    #[test]
    fn boundary_deduper_monotonic_timestamp_never_regresses() {
        let mut parser = LogcatLineParser::new();
        let mut deduper = BoundaryDeduper::new(None);

        let newer = parser.parse_line("01-15 12:35:00.000500  100  200 I Tag: newer usec", 1);
        let older_same_ms =
            parser.parse_line("01-15 12:35:00.000100  100  200 I Tag: older usec", 2);
        let older_min = parser.parse_line("01-15 12:34:00.000000  100  200 I Tag: older min", 3);
        let even_newer =
            parser.parse_line("01-15 12:35:00.000900  100  200 I Tag: even newer usec", 4);
        assert!(!deduper.should_skip_and_record(&newer));
        assert!(!deduper.should_skip_and_record(&older_same_ms));
        assert!(!deduper.should_skip_and_record(&older_min));
        assert_eq!(deduper.last_valid_ts(), Some("01-15 12:35:00.000500"));
        assert!(!deduper.should_skip_and_record(&even_newer));
        assert_eq!(deduper.last_valid_ts(), Some("01-15 12:35:00.000900"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn logcat_stream_drains_large_stderr_without_deadlock_and_respects_waiting() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = FAKE_ADB_TEST_LOCK.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let fake_adb = dir.path().join("fake-adb-stderr");

        // Emit >200 KiB on stderr (exceeding typical 64 KiB OS pipe buffer) BEFORE writing stdout.
        // Without concurrent stderr draining this would deadlock forever.
        let script = r#"#!/bin/sh
if [ "$1" = "-s" ] && [ "$3" = "logcat" ]; then
    echo "- waiting for device -" >&2
    i=0
    while [ "$i" -lt 4000 ]; do
        echo "012345678901234567890123456789012345678901234567890123456789" >&2
        i=$((i + 1))
    done
    echo "01-15 12:34:56.789  100  200 I AfterStderr: alive"
    sleep 30
fi
exit 0
"#;
        std::fs::write(&fake_adb, script).unwrap();
        let mut perms = std::fs::metadata(&fake_adb).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_adb, perms).unwrap();

        let client = RealAdbClient::new(&fake_adb);
        let mut handle = client
            .spawn_logcat_stream(LogcatStreamConfig {
                serial: "SER999".into(),
                extra_args: vec![],
                since_timestamp: None,
            })
            .unwrap();

        let mut saw_connected = false;
        let mut saw_line = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline && !saw_line {
            let ev = tokio::time::timeout(Duration::from_secs(3), handle.rx.recv())
                .await
                .expect("deadlock or timeout draining large stderr")
                .expect("stream closed unexpectedly");
            match ev {
                LogcatStreamEvent::State(ConnectionState::Connected(s)) => {
                    assert_eq!(s, "SER999");
                    saw_connected = true;
                }
                LogcatStreamEvent::Batch(entries)
                    if entries.iter().any(|e| e.tag == "AfterStderr") =>
                {
                    saw_line = true;
                }
                _ => {}
            }
        }

        assert!(saw_connected, "expected Connected once stdout arrived");
        assert!(saw_line, "expected AfterStderr line after >200 KiB stderr");
        handle.stop();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn capture_bugreport_collision_safe_and_verifies_output_exists() {
        use std::os::unix::fs::PermissionsExt;
        let _guard = FAKE_ADB_TEST_LOCK.lock().await;

        let dir = tempfile::tempdir().unwrap();
        let fake_adb = dir.path().join("fake-adb-br");
        let script = r#"#!/bin/sh
if [ "$3" = "shell" ] && [ "$4" = "getprop" ]; then
    echo "Pixel 9"
    exit 0
fi
if [ "$3" = "bugreport" ]; then
    if [ "$2" = "MISSING_FILE" ]; then
        echo "wrote nothing"
        exit 0
    fi
    if [ "$2" = "EMPTY_FILE" ]; then
        : > "$4"
        exit 0
    fi
    echo "zip-bytes" > "$4"
    exit 0
fi
exit 1
"#;
        std::fs::write(&fake_adb, script).unwrap();
        let mut perms = std::fs::metadata(&fake_adb).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&fake_adb, perms).unwrap();

        let client = RealAdbClient::new(&fake_adb);
        let out_dir = dir.path().join("br");

        let p1 = client.capture_bugreport("SER1", &out_dir).await.unwrap();
        let p2 = client.capture_bugreport("SER1", &out_dir).await.unwrap();
        assert!(p1.exists());
        assert!(p2.exists());
        assert_ne!(p1, p2, "same-second bugreport captures must not collide");

        let missing = client.capture_bugreport("MISSING_FILE", &out_dir).await;
        assert!(
            missing.is_err(),
            "bugreport exiting 0 without creating target file must error"
        );

        let empty = client.capture_bugreport("EMPTY_FILE", &out_dir).await;
        assert!(
            empty.is_err(),
            "bugreport producing 0-byte output file must error"
        );
    }
}
