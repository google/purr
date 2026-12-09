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

//! ADB subprocess interface, threadtime logcat parser, streaming reader with auto-reconnect,
//! safe `adb shell` execution, bugreport capture, and package PID resolution.
//!
//! Owned by the `adb` worker.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use anyhow::Result;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::model::{AdbCommandResult, ConnectionState, DeviceInfo, LogEntry};

/// Object-safe boxed future alias used by [`AdbClient`].
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Configuration for spawning a single-stream `adb logcat` reader.
#[derive(Debug, Clone)]
pub struct LogcatStreamConfig {
    pub serial: String,
    pub extra_args: Vec<String>,
    pub since_timestamp: Option<String>,
}

/// Events emitted by a running logcat stream task.
#[derive(Debug)]
pub enum LogcatStreamEvent {
    Batch(Vec<LogEntry>),
    State(ConnectionState),
    Error(String),
}

/// Handle to a background logcat streaming task. Dropping or calling `stop()` cancels it.
pub struct LogcatStreamHandle {
    pub rx: mpsc::Receiver<LogcatStreamEvent>,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl LogcatStreamHandle {
    pub fn new(
        rx: mpsc::Receiver<LogcatStreamEvent>,
        cancel_tx: watch::Sender<bool>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            rx,
            cancel_tx,
            task,
        }
    }

    /// Signals the background logcat stream to stop cleanly.
    pub fn stop(&self) {
        let _ = self.cancel_tx.send(true);
    }

    /// Signals stop and aborts the underlying task handle.
    pub fn abort(self) {
        let _ = self.cancel_tx.send(true);
        self.task.abort();
    }
}

/// Async abstraction over `adb` operations, allowing seamless mocking in tests.
pub trait AdbClient: Send + Sync {
    /// Lists connected devices (`adb devices -l`).
    fn list_devices(&self) -> BoxFuture<'_, Result<Vec<DeviceInfo>>>;

    /// Fetches detailed device properties (`getprop`, GMS version) for `serial`.
    fn get_device_info<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<DeviceInfo>>;

    /// Spawns a single-stream `adb logcat -v threadtime` reader with automatic reconnect.
    fn spawn_logcat_stream(&self, config: LogcatStreamConfig) -> Result<LogcatStreamHandle>;

    /// Executes an `adb -s <serial> shell <command>` with zero host shell interpretation.
    fn run_shell_command<'a>(
        &'a self,
        serial: &'a str,
        command: &'a str,
    ) -> BoxFuture<'a, Result<AdbCommandResult>>;

    /// Clears the device logcat ring buffer (`adb -s <serial> logcat -c`).
    fn clear_logcat<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<()>>;

    /// Captures a bugreport asynchronously into `output_dir` with sanitized filenames.
    fn capture_bugreport<'a>(
        &'a self,
        serial: &'a str,
        output_dir: &'a Path,
    ) -> BoxFuture<'a, Result<PathBuf>>;

    /// Resolves running PIDs for an Android package name (`pidof <package>`).
    fn resolve_package_pids<'a>(
        &'a self,
        serial: &'a str,
        package: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u32>>>;

    /// Queries `adb version`.
    fn version(&self) -> BoxFuture<'_, Result<String>>;
}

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
}

#[allow(unused_variables)]
impl AdbClient for RealAdbClient {
    fn list_devices(&self) -> BoxFuture<'_, Result<Vec<DeviceInfo>>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::list_devices") })
    }

    fn get_device_info<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<DeviceInfo>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::get_device_info") })
    }

    fn spawn_logcat_stream(&self, config: LogcatStreamConfig) -> Result<LogcatStreamHandle> {
        todo!("adb worker: implement RealAdbClient::spawn_logcat_stream")
    }

    fn run_shell_command<'a>(
        &'a self,
        serial: &'a str,
        command: &'a str,
    ) -> BoxFuture<'a, Result<AdbCommandResult>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::run_shell_command") })
    }

    fn clear_logcat<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::clear_logcat") })
    }

    fn capture_bugreport<'a>(
        &'a self,
        serial: &'a str,
        output_dir: &'a Path,
    ) -> BoxFuture<'a, Result<PathBuf>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::capture_bugreport") })
    }

    fn resolve_package_pids<'a>(
        &'a self,
        serial: &'a str,
        package: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u32>>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::resolve_package_pids") })
    }

    fn version(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async { todo!("adb worker: implement RealAdbClient::version") })
    }
}

/// In-memory mock [`AdbClient`] for unit, integration, and TUI tests.
#[derive(Debug, Default, Clone)]
pub struct MockAdbClient {
    pub devices: Vec<DeviceInfo>,
    pub log_lines: Vec<String>,
}

impl MockAdbClient {
    pub fn new(devices: Vec<DeviceInfo>, log_lines: Vec<String>) -> Self {
        Self { devices, log_lines }
    }
}

#[allow(unused_variables)]
impl AdbClient for MockAdbClient {
    fn list_devices(&self) -> BoxFuture<'_, Result<Vec<DeviceInfo>>> {
        let devices = self.devices.clone();
        Box::pin(async move { Ok(devices) })
    }

    fn get_device_info<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<DeviceInfo>> {
        todo!("adb worker: implement MockAdbClient::get_device_info")
    }

    fn spawn_logcat_stream(&self, config: LogcatStreamConfig) -> Result<LogcatStreamHandle> {
        todo!("adb worker: implement MockAdbClient::spawn_logcat_stream")
    }

    fn run_shell_command<'a>(
        &'a self,
        serial: &'a str,
        command: &'a str,
    ) -> BoxFuture<'a, Result<AdbCommandResult>> {
        todo!("adb worker: implement MockAdbClient::run_shell_command")
    }

    fn clear_logcat<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn capture_bugreport<'a>(
        &'a self,
        serial: &'a str,
        output_dir: &'a Path,
    ) -> BoxFuture<'a, Result<PathBuf>> {
        todo!("adb worker: implement MockAdbClient::capture_bugreport")
    }

    fn resolve_package_pids<'a>(
        &'a self,
        serial: &'a str,
        package: &'a str,
    ) -> BoxFuture<'a, Result<Vec<u32>>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn version(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async { Ok("Android Debug Bridge version 1.0.41 (mock)".to_owned()) })
    }
}

/// Parses a single Android `logcat -v threadtime` (or `year`) line into a [`LogEntry`].
/// Falls back to [`LogEntry::raw_line`] for non-threadtime lines.
#[allow(unused_variables)]
pub fn parse_logcat_line(raw: &str, id: u64) -> LogEntry {
    todo!("adb worker: implement parse_logcat_line")
}

/// Sanitizes an untrusted string (e.g. from `getprop`) into a safe filename component,
/// preventing path traversal (`..`, `/`, `\`) and shell/control characters.
#[allow(unused_variables)]
pub fn sanitize_filename_component(input: &str) -> String {
    todo!("adb worker: implement sanitize_filename_component")
}

/// Validates that a logcat timestamp strictly matches `MM-DD HH:MM:SS.mmm` (or with `YYYY-`)
/// so it can never be abused for flag injection when passed to `adb logcat -T`.
#[allow(unused_variables)]
pub fn validate_logcat_timestamp(ts: &str) -> bool {
    todo!("adb worker: implement validate_logcat_timestamp")
}
