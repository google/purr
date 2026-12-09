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

//! Configurable in-memory [`AdbClient`] mock for unit, integration, and TUI tests.

use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use tokio::sync::{mpsc, watch};

use crate::adb::parser::parse_logcat_line;
use crate::adb::sanitize::{
    sanitize_filename_component, validate_extra_logcat_args, validate_logcat_timestamp,
    validate_package_name,
};
use crate::adb::{
    AdbClient, BoxFuture, LogcatStreamConfig, LogcatStreamEvent, LogcatStreamHandle,
};
use crate::model::{AdbCommandResult, ConnectionState, DeviceInfo};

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

impl AdbClient for MockAdbClient {
    fn list_devices(&self) -> BoxFuture<'_, Result<Vec<DeviceInfo>>> {
        let devices = self.devices.clone();
        Box::pin(async move { Ok(devices) })
    }

    fn get_device_info<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<DeviceInfo>> {
        let found = self.devices.iter().find(|d| d.serial == serial).cloned();
        Box::pin(async move {
            found.ok_or_else(|| anyhow!("mock device {serial:?} not found"))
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

        let lines = self.log_lines.clone();
        let serial = config.serial;
        let (tx, rx) = mpsc::channel(64);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            if tx
                .send(LogcatStreamEvent::State(ConnectionState::Connected(serial)))
                .await
                .is_err()
            {
                return;
            }

            if !lines.is_empty() {
                let entries = lines
                    .iter()
                    .enumerate()
                    .map(|(idx, raw)| parse_logcat_line(raw, (idx as u64) + 1))
                    .collect();
                if tx.send(LogcatStreamEvent::Batch(entries)).await.is_err() {
                    return;
                }
            }

            // Keep stream open until explicitly stopped or handle is dropped.
            while !*cancel_rx.borrow() {
                if cancel_rx.changed().await.is_err() {
                    break;
                }
            }
        });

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
            Ok(AdbCommandResult {
                command: command.to_owned(),
                stdout_lines: vec![format!("[mock {serial}] {command}")],
                stderr_lines: Vec::new(),
                exit_code: 0,
            })
        })
    }

    fn clear_logcat<'a>(&'a self, serial: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }
            Ok(())
        })
    }

    fn capture_bugreport<'a>(
        &'a self,
        serial: &'a str,
        output_dir: &'a Path,
    ) -> BoxFuture<'a, Result<PathBuf>> {
        let model = self
            .devices
            .iter()
            .find(|d| d.serial == serial)
            .and_then(|d| d.model.clone())
            .unwrap_or_else(|| "mock_device".to_owned());

        Box::pin(async move {
            if serial.trim().is_empty() {
                bail!("device serial must not be empty");
            }
            let safe_model = sanitize_filename_component(&model);
            let safe_serial = sanitize_filename_component(serial);
            let filename = format!("bugreport_{safe_model}_{safe_serial}_mock.zip");

            tokio::fs::create_dir_all(output_dir)
                .await
                .with_context(|| {
                    format!(
                        "failed to create mock bugreport directory {}",
                        output_dir.display()
                    )
                })?;

            let path = output_dir.join(filename);
            tokio::fs::write(&path, b"mock-bugreport")
                .await
                .with_context(|| format!("failed to write mock bugreport {}", path.display()))?;
            Ok(path)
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
                bail!("invalid Android package name: {package:?}");
            }
            Ok(Vec::new())
        })
    }

    fn version(&self) -> BoxFuture<'_, Result<String>> {
        Box::pin(async { Ok("Android Debug Bridge version 1.0.41 (mock)".to_owned()) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeviceState, LogLevel};

    #[tokio::test]
    async fn mock_client_end_to_end() {
        let mut dev = DeviceInfo::new("emulator-5554", DeviceState::Device);
        dev.model = Some("../Pixel 9 Pro".into());
        dev.sdk = Some("35".into());

        let mock = MockAdbClient::new(
            vec![dev.clone()],
            vec![
                "01-15 12:34:56.789  100  200 I ActivityManager: Start proc".into(),
                "01-15 12:34:57.001  100  201 E CrashTag: boom".into(),
            ],
        );

        let devices = mock.list_devices().await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(mock.get_device_info("emulator-5554").await.unwrap(), dev);
        assert!(mock.get_device_info("missing").await.is_err());

        // Logcat stream emits Connected + Batch and stops cleanly.
        let mut handle = mock
            .spawn_logcat_stream(LogcatStreamConfig {
                serial: "emulator-5554".into(),
                extra_args: vec![],
                since_timestamp: Some("01-15 12:34:00.000".into()),
            })
            .unwrap();

        match handle.rx.recv().await.unwrap() {
            LogcatStreamEvent::State(ConnectionState::Connected(s)) => {
                assert_eq!(s, "emulator-5554");
            }
            other => panic!("expected Connected, got {other:?}"),
        }

        match handle.rx.recv().await.unwrap() {
            LogcatStreamEvent::Batch(entries) => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[0].id, 1);
                assert_eq!(entries[0].level, LogLevel::Info);
                assert_eq!(entries[1].id, 2);
                assert_eq!(entries[1].level, LogLevel::Error);
            }
            other => panic!("expected Batch, got {other:?}"),
        }

        handle.stop();
        assert!(handle.rx.recv().await.is_none());

        // Shell command
        let res = mock
            .run_shell_command("emulator-5554", "getprop ro.build.version.sdk")
            .await
            .unwrap();
        assert_eq!(res.exit_code, 0);
        assert_eq!(res.command, "getprop ro.build.version.sdk");
        assert!(!res.stdout_lines.is_empty());

        // Clear logcat
        mock.clear_logcat("emulator-5554").await.unwrap();

        // Bugreport sanitizes untrusted model name
        let tmp = tempfile::tempdir().unwrap();
        let br_path = mock
            .capture_bugreport("emulator-5554", tmp.path())
            .await
            .unwrap();
        assert!(br_path.exists());
        assert_eq!(br_path.parent().unwrap(), tmp.path());
        let fname = br_path.file_name().unwrap().to_string_lossy();
        assert!(!fname.contains(".."));
        assert!(fname.ends_with(".zip"));

        // Package PIDs
        assert!(mock
            .resolve_package_pids("emulator-5554", "com.google.android.gms")
            .await
            .unwrap()
            .is_empty());
        assert!(mock
            .resolve_package_pids("emulator-5554", "bad;pkg")
            .await
            .is_err());

        // Version
        assert!(mock.version().await.unwrap().contains("mock"));
    }
}
