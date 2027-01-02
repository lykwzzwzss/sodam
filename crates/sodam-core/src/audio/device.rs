//! 音频输出设备枚举、打开、错误分类、卡死看门狗与默认设备变化探测。

use std::sync::{Arc, Mutex};

use crate::log_outlet::{log_event, LogLevel, LogTopic};

use super::log_engine_failure;

pub(super) type OutputErrors = Arc<Mutex<Option<String>>>;
pub(super) type OutputResult = Result<rodio::MixerDeviceSink, rodio::DeviceSinkError>;

/// 处理 cpal 的流错误。
///
/// 缓冲区欠载（ALSA XRUN / EPIPE）是偶发抖动，cpal 自己会 `try_recover` 接着播，
/// 所以只记日志；其余错误才算输出失效，写进 `errors` 让播放线程拆掉输出。
/// 返回写出的日志事件名，测试据此区分两条路径。
pub(super) fn record_stream_error(
    err: &rodio::cpal::StreamError,
    errors: &OutputErrors,
) -> &'static str {
    let detail = err.to_string();
    let recoverable = matches!(err, rodio::cpal::StreamError::BufferUnderrun);
    let event = if recoverable {
        "underrun"
    } else {
        "device_lost"
    };
    log_event(
        LogLevel::Warn,
        LogTopic::Audio,
        event,
        &[("detail", detail.as_str())],
    );
    if !recoverable {
        *errors.lock().unwrap_or_else(|error| error.into_inner()) =
            Some("音频输出中断了。".to_string());
    }
    event
}

/// 枚举当前系统可用的音频输出设备名称（去重排序）。
pub fn list_output_devices() -> Vec<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let host = rodio::cpal::default_host();
    let Ok(devices) = host.output_devices() else {
        return Vec::new();
    };
    let mut names: Vec<String> = devices
        .filter_map(|dev| {
            dev.description()
                .ok()
                .map(|desc| desc.name().trim().to_string())
        })
        .filter(|name| !name.is_empty())
        .collect();
    names.sort();
    names.dedup();
    names
}

pub(super) fn open_output_for_device(
    preferred: Option<&str>,
    errors: OutputErrors,
) -> OutputResult {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    if let Some(target_name) = preferred.map(str::trim).filter(|name| !name.is_empty()) {
        let host = rodio::cpal::default_host();
        if let Ok(devices) = host.output_devices() {
            for dev in devices {
                let matches = dev
                    .description()
                    .ok()
                    .is_some_and(|desc| desc.name().trim() == target_name);
                if matches {
                    if let Ok(builder) = rodio::DeviceSinkBuilder::from_device(dev) {
                        let cb_errors = errors.clone();
                        match builder
                            .with_error_callback(move |err| {
                                record_stream_error(&err, &cb_errors);
                            })
                            .open_sink_or_fallback()
                        {
                            Ok(sink) => return Ok(sink),
                            Err(err) => {
                                log_engine_failure("打开指定音频设备失败，回退默认设备", &err);
                            }
                        }
                    }
                    break;
                }
            }
        }
    }
    rodio::DeviceSinkBuilder::from_default_device()?
        .with_error_callback(move |err| {
            record_stream_error(&err, &errors);
        })
        .open_sink_or_fallback()
}

pub(super) struct OutputWatchdog {
    position: f64,
    advanced_at: std::time::Instant,
}

impl OutputWatchdog {
    pub(super) fn new(now: std::time::Instant) -> Self {
        Self {
            position: 0.0,
            advanced_at: now,
        }
    }

    pub(super) fn stalled(
        &mut self,
        position: f64,
        running: bool,
        now: std::time::Instant,
    ) -> bool {
        if !running || (position - self.position).abs() > 0.001 {
            self.position = position;
            self.advanced_at = now;
        }
        running
            && now.saturating_duration_since(self.advanced_at) >= std::time::Duration::from_secs(15)
    }
}

/// 探测系统默认输出设备的稳定 ID（`None` = 现在拿不到默认设备）。
pub(super) fn probe_default_output_id() -> Option<String> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let host = rodio::cpal::default_host();
    let device = host.default_output_device()?;
    device.id().ok().map(|id| id.to_string())
}

/// 默认输出设备轮询节流：播放线程 25ms 一个 tick，80 个 tick ≈ 2 秒。
pub(super) const DEVICE_POLL_TICKS: u8 = 80;

/// 默认输出设备变化检测。
///
/// 初次探测为空（启动时没有设备）不算切换，避免启动瞬间误重建。
/// 探测失败（一瞬间拿不到默认设备）也不算切换，避免把正在播的歌打断。
pub(super) struct DeviceWatcher {
    last: Option<String>,
    ticks: u8,
}

impl DeviceWatcher {
    pub(super) fn new(initial: Option<String>) -> Self {
        Self {
            last: initial,
            ticks: 0,
        }
    }

    /// 每个 tick 调用一次；返回 `true` 表示默认设备确实换了。
    pub(super) fn poll(&mut self, probe: &mut impl FnMut() -> Option<String>) -> bool {
        self.ticks = self.ticks.saturating_add(1);
        if self.ticks < DEVICE_POLL_TICKS {
            return false;
        }
        self.ticks = 0;
        let Some(current) = probe() else {
            return false;
        };
        let changed = match &self.last {
            Some(previous) => *previous != current,
            None => false,
        };
        self.last = Some(current);
        changed
    }
}
