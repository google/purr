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

pub mod client;
pub mod mock;
pub mod parser;
pub mod sanitize;

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use anyhow::Result;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::model::{AdbCommandResult, ConnectionState, DeviceInfo, LogEntry};

pub use client::RealAdbClient;
pub use mock::MockAdbClient;
pub use parser::{
    parse_devices_output, parse_logcat_line, parse_logcat_lines, strip_ansi, LogcatLineParser,
};
pub use sanitize::{
    sanitize_filename_component, validate_logcat_timestamp, validate_package_name,
};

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

impl Drop for LogcatStreamHandle {
    fn drop(&mut self) {
        let _ = self.cancel_tx.send(true);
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
