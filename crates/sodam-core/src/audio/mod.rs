//! 播放引擎：用 rodio 播放本地音频文件。
//!
//! 设计：`OutputStream` 在 rodio 0.20 里是 `!Send`，所以**音频对象全部留在专属线程**，
//! UI 侧只通过命令通道操作、通过 `Arc<Mutex<PlaybackSnapshot>>` 读状态。
//!
//! 没有可用音频设备时**不 panic**：把错误写进快照，界面照常能跑（用户可能没接耳机）。
//!
//! **跟随系统默认输出设备**：Windows(WASAPI)、macOS(CoreAudio) 下流在创建时就跟设备
//! 绑死，切换默认设备（音响 → USB 耳机）对已开的流无效，必须重建；否则要重启应用才生效。
//! 播放线程每 2 秒探测一次默认设备 ID，变化时换新输出并从原位置续播。
//! Linux 的 cpal ALSA 后端恒返回 `default` 单一设备，且 PipeWire/WirePlumber 会把现有流
//! 自动迁到新的默认节点，因此探测天然不触发 —— 行为与修复前一致。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

use crate::log_outlet::{log_event, LogLevel, LogTopic};
use crate::models::TrackItem;

mod device;
mod dsp;
mod thread;

pub use device::list_output_devices;

use device::{open_output_for_device, probe_default_output_id, OutputErrors, OutputResult};
#[cfg(test)]
use device::{record_stream_error, DeviceWatcher, OutputWatchdog, DEVICE_POLL_TICKS};
use thread::audio_thread;

/// 引擎能给出的用户说法只有这两种：它们描述「用户现在能做什么」，不复述驱动/解码器原文。
///
/// 技术原文一律进 `log_engine_failure`。文案不许承诺引擎没在做的事——「正在重新获取」
/// 就不实：本地文件失效之后没有任何自动重取，要用户按下播放才会重新打开。
pub(super) const TRACK_FILE_UNREADABLE: &str = "这首歌的文件读不出来，请重新播放。";
pub(super) const AUDIO_DEVICE_UNAVAILABLE: &str = "音频设备不可用，请重新播放。";

/// 播放器状态快照（UI 每帧读这个，加锁时间极短）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaybackSnapshot {
    pub track_id: String,
    pub title: String,
    pub playing: bool,
    pub position_seconds: f64,
    /// `position_seconds` 被采样时的单调时钟时刻，UI 据此补齐跨线程轮询间隔，
    /// 避免把几十毫秒前的旧位置当成「此刻」外推导致歌词整体慢半拍。
    pub position_captured_at: Option<std::time::Instant>,
    pub duration_seconds: f64,
    pub volume: f32,
    /// 最近一次错误（设备不可用、解码失败…），UI 直接展示
    pub error: String,
    /// 当前曲目是否已播完（UI 据此自动切下一首）
    pub finished: bool,
    /// 播完序号：每播完一次 +1。UI 用它做「处理过了吗」的判断 ——
    /// 之前用 track_id 比较，遇到循环同一首或 id 重复就会漏切。
    pub finished_seq: u64,
    /// 跳转序号：每次 seek 请求 +1。UI 用它丢弃 seek 之前积压的完成事件。
    pub seek_seq: u64,
    /// seek 请求已被登记、但音频线程还没处理完。此窗口内不能上报播完，
    /// 否则会消费一个完成后又自动切到下一首。
    pub(crate) seek_pending: bool,
    /// 最近处理完的装载请求（成功/失败都会更新），UI 不再只用 track_id 判断完成。
    pub load_seq: u64,
}

impl PlaybackSnapshot {
    /// 总时长 `mm:ss`。
    pub fn duration_label(&self) -> String {
        format_seconds(self.duration_seconds)
    }

    /// 结合采集时刻把 `position_seconds` 推进到 `now`，消除音频线程轮询间隔造成的滞后。
    pub fn interpolated_position_seconds(&self, now: std::time::Instant) -> f64 {
        if !self.playing {
            return self.position_seconds;
        }
        let extra = self.position_captured_at.map_or(0.0, |at| {
            now.saturating_duration_since(at).as_secs_f64().min(0.5)
        });
        let pos = self.position_seconds + extra;
        if self.duration_seconds > 0.0 {
            pos.min(self.duration_seconds)
        } else {
            pos
        }
    }
}

pub(super) enum Command {
    Load {
        track: Box<TrackItem>,
        path: PathBuf,
        sequence: u64,
        /// 从这一秒开始（0 = 从头）。
        position_seconds: f64,
        /// 装载完成后保持暂停（恢复上次进度用）。
        paused: bool,
    },
    Toggle,
    SetVolume(f32),
    /// 跳转到指定秒数
    Seek {
        sequence: u64,
        seconds: f64,
        track_id: String,
    },
    /// 切换指定输出设备（`None` = 自动跟随系统默认设备）。
    SetOutputDevice(Option<String>),
}

/// 播放引擎句柄（可以在任意线程调用，内部只有发命令与读快照）。
pub struct PlaybackEngine {
    tx: Sender<Command>,
    snapshot: Arc<Mutex<PlaybackSnapshot>>,
    next_load: AtomicU64,
    active_load_seq: Arc<AtomicU64>,
    loudness: crate::loudness::LoudnessManager,
    loudness_gain_bits: Arc<AtomicU32>,
    eq_shared: Arc<crate::eq::EqShared>,
}

impl PlaybackEngine {
    pub fn with_volume(saved_volume: f32) -> Self {
        Self::with_output(
            saved_volume,
            open_output_for_device,
            probe_default_output_id,
        )
    }

    // 单测注入故障输出与设备探测，不触碰硬件/COM；正式运行始终使用上面的真实实现。
    fn with_output(
        saved_volume: f32,
        open_output: impl FnMut(Option<&str>, OutputErrors) -> OutputResult + Send + 'static,
        probe: impl FnMut() -> Option<String> + Send + 'static,
    ) -> Self {
        let (tx, rx) = channel();
        // 显式环境覆盖仍优先（静音开发测试），无覆盖时恢复用户保存的值。
        let initial_volume =
            initial_volume(saved_volume, std::env::var("SODAM_VOLUME").ok().as_deref());
        let snapshot = Arc::new(Mutex::new(PlaybackSnapshot {
            volume: initial_volume,
            ..Default::default()
        }));
        let loudness =
            crate::loudness::LoudnessManager::new(crate::loudness::default_cache_path(), false);
        let loudness_gain_bits = Arc::new(AtomicU32::new(1.0_f32.to_bits()));
        let eq_shared = crate::eq::EqShared::new(crate::eq::EqConfig::default());
        let active_load_seq = Arc::new(AtomicU64::new(0));
        let worker_loudness = loudness.clone();
        let worker_gain_bits = Arc::clone(&loudness_gain_bits);
        let worker_eq_shared = Arc::clone(&eq_shared);
        let worker_load_seq = Arc::clone(&active_load_seq);
        let state = snapshot.clone();
        let spawned = std::thread::Builder::new()
            .name("sodam-audio".to_string())
            .spawn(move || {
                audio_thread(
                    rx,
                    state,
                    worker_loudness,
                    worker_gain_bits,
                    worker_eq_shared,
                    worker_load_seq,
                    open_output,
                    probe,
                )
            });
        if let Err(err) = spawned {
            let detail = err.to_string();
            log_event(
                LogLevel::Error,
                LogTopic::Audio,
                "thread_spawn_failed",
                &[("detail", detail.as_str())],
            );
            snapshot
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .error = "音频播放没能启动，请重启应用。".to_string();
        }
        Self {
            tx,
            snapshot,
            next_load: AtomicU64::new(1),
            active_load_seq,
            loudness,
            loudness_gain_bits,
            eq_shared,
        }
    }

    pub fn loudness(&self) -> &crate::loudness::LoudnessManager {
        &self.loudness
    }

    /// 切换耳机参数均衡器（PEQ）配置，实时无爆音生效。
    pub fn set_eq_config(&self, config: crate::eq::EqConfig) {
        self.eq_shared.update(config);
    }

    /// 切换音频输出设备（`None` = 自动跟随系统默认设备），播放中无缝续播。
    pub fn set_output_device(&self, device: Option<String>) {
        let normalized = device.and_then(|name| {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });
        self.send(Command::SetOutputDevice(normalized));
    }

    pub fn set_loudness_equalization(&self, enabled: bool) {
        self.loudness.set_enabled(enabled);
        if !enabled {
            self.loudness_gain_bits
                .store(1.0_f32.to_bits(), Ordering::Relaxed);
            return;
        }
        let (track_id, load_seq) = {
            let snap = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            (snap.track_id.clone(), snap.load_seq)
        };
        if let Some(raw_path) = track_id.strip_prefix("local:") {
            if self.active_load_seq.load(Ordering::Acquire) == load_seq {
                let path = PathBuf::from(raw_path);
                spawn_loudness_analysis(
                    self.loudness.clone(),
                    Arc::clone(&self.loudness_gain_bits),
                    Arc::clone(&self.active_load_seq),
                    load_seq,
                    track_id,
                    path,
                );
            }
        }
    }

    pub fn snapshot(&self) -> PlaybackSnapshot {
        self.snapshot
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    /// 播放本地音频文件。
    pub fn load(&self, track: TrackItem, path: PathBuf) -> u64 {
        self.load_at(track, path, 0.0, false)
    }

    /// 从 `position_seconds` 开始装载；`paused` 为 true 时不自动播放。
    pub fn load_at(
        &self,
        track: TrackItem,
        path: PathBuf,
        position_seconds: f64,
        paused: bool,
    ) -> u64 {
        let sequence = self.next_load.fetch_add(1, Ordering::Relaxed);
        self.send(Command::Load {
            track: Box::new(track),
            path,
            sequence,
            position_seconds: if position_seconds.is_finite() {
                position_seconds.max(0.0)
            } else {
                0.0
            },
            paused,
        });
        sequence
    }

    fn send(&self, command: Command) {
        if let Err(err) = self.tx.send(command) {
            let message = "音频线程已退出，请重启应用".to_string();
            if let Command::Load {
                track, sequence, ..
            } = err.0
            {
                load_failed(&self.snapshot, &track, sequence, message);
            } else {
                set_error(&self.snapshot, message);
            }
        }
    }

    pub fn toggle(&self) {
        self.send(Command::Toggle);
    }

    pub fn set_volume(&self, volume: f32) {
        if volume.is_finite() {
            self.send(Command::SetVolume(volume.clamp(0.0, 1.0)));
        }
    }

    /// 跳转到指定秒数（越界会被引擎裁剪到 [0, 时长]）。
    pub fn seek(&self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        // 在发命令前同步失效完成事件。音频线程最多要等 100ms 才取到命令，
        // UI 心跳可能先看到旧曲目的 finished=true，因此不能只在音频线程里清。
        let (sequence, target_seconds, track_id) = {
            let mut snap = self
                .snapshot
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if snap.track_id.is_empty() {
                return;
            }
            let clamped = if snap.duration_seconds > 0.0 {
                seconds.clamp(0.0, snap.duration_seconds)
            } else {
                seconds.max(0.0)
            };
            snap.seek_seq = snap.seek_seq.wrapping_add(1);
            snap.seek_pending = true;
            snap.finished = false;
            snap.position_seconds = clamped;
            snap.position_captured_at = Some(std::time::Instant::now());
            (snap.seek_seq, clamped, snap.track_id.clone())
        };
        self.send(Command::Seek {
            sequence,
            seconds: target_seconds,
            track_id,
        });
    }
}

pub(super) fn set_error(state: &Arc<Mutex<PlaybackSnapshot>>, message: String) {
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        snap.error = message;
        snap.playing = false;
        snap.finished = false;
    }
}

/// 引擎侧的技术原文只进日志（`audio` 话题），
/// 界面拿到的 `message` 必须是不带驱动/解码器术语的一句人话。
pub(super) fn log_engine_failure(context: &str, detail: impl std::fmt::Display) {
    let detail = detail.to_string();
    log_event(
        LogLevel::Warn,
        LogTopic::Audio,
        "engine_failure",
        &[("context", context), ("detail", detail.as_str())],
    );
}

fn initial_volume(saved: f32, override_value: Option<&str>) -> f32 {
    override_value
        .and_then(|value| value.trim().parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .unwrap_or(if saved.is_finite() { saved } else { 1.0 })
        .clamp(0.0, 1.0)
}

pub(super) fn spawn_loudness_analysis(
    loudness: crate::loudness::LoudnessManager,
    gain_bits: Arc<AtomicU32>,
    active_load_seq: Arc<AtomicU64>,
    expected_seq: u64,
    track_id: String,
    path: PathBuf,
) {
    std::thread::Builder::new()
        .name("sodam-loudness-current".into())
        .spawn(move || {
            let gain = loudness.get_or_analyze_gain(&track_id, &path);
            if loudness.is_enabled() && active_load_seq.load(Ordering::Acquire) == expected_seq {
                gain_bits.store(gain.to_bits(), Ordering::Relaxed);
            }
        })
        .ok();
}

pub(super) fn load_failed(
    state: &Arc<Mutex<PlaybackSnapshot>>,
    track: &TrackItem,
    sequence: u64,
    message: String,
) {
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        snap.track_id = track.id.clone();
        snap.title = track.title.clone();
        snap.load_seq = sequence;
        snap.position_seconds = 0.0;
        snap.position_captured_at = None;
        snap.duration_seconds = track.duration_seconds.max(0) as f64;
        snap.error = message;
        snap.playing = false;
        snap.finished = false;
        snap.seek_pending = false;
    }
}

pub(super) fn sync_progress(
    state: &Arc<Mutex<PlaybackSnapshot>>,
    player: &rodio::Player,
    pending_pause: bool,
) {
    // 不拿快照锁调用 rodio，避免设备/解码器锁等待传染到 UI 的 snapshot()。
    let captured_at = std::time::Instant::now();
    let position = player.get_pos().as_secs_f64();
    let playing = !pending_pause && !player.is_paused() && !player.empty();
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        if !snap.seek_pending {
            snap.position_seconds = position;
            snap.position_captured_at = Some(captured_at);
        }
        snap.playing = playing;
    }
}

pub(super) fn should_report_completion(
    empty: bool,
    finished_reported: bool,
    seek_pending: bool,
) -> bool {
    empty && !finished_reported && !seek_pending
}

pub(super) fn mark_seek_succeeded(
    state: &Arc<Mutex<PlaybackSnapshot>>,
    sequence: u64,
    seconds: f64,
    playing: bool,
) {
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        if snap.seek_seq != sequence {
            return;
        }
        snap.seek_pending = false;
        snap.finished = false;
        snap.error.clear();
        snap.position_seconds = seconds;
        snap.position_captured_at = Some(std::time::Instant::now());
        snap.playing = playing;
    }
}

pub(super) fn mark_seek_failed(
    state: &Arc<Mutex<PlaybackSnapshot>>,
    sequence: u64,
    message: String,
) {
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        if snap.seek_seq != sequence {
            return;
        }
        snap.seek_pending = false;
        snap.finished = false;
        snap.error = message;
        snap.playing = false;
    }
}

/// 秒 → `mm:ss`（超过 1 小时输出 `hh:mm:ss`）。
pub fn format_seconds(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "00:00".to_string();
    }
    let total = seconds as u64;
    let hours = total / 3600;
    let minutes = (total % 3600) / 60;
    let secs = total % 60;
    if hours > 0 {
        format!("{hours:02}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes:02}:{secs:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 跑满一个轮询周期，返回每个 tick 的 `poll` 结果。
    fn advance(
        watcher: &mut DeviceWatcher,
        probe: &mut impl FnMut() -> Option<String>,
    ) -> Vec<bool> {
        (0..DEVICE_POLL_TICKS)
            .map(|_| watcher.poll(probe))
            .collect()
    }

    #[test]
    fn pending_seek_suppresses_completion_until_it_finishes() {
        // 音频线程还没取到 Seek 时，旧的空 Player 不能再次上报完成；
        // 否则 UI 会消费新事件并自动下一首，正是 issue #50 的复现路径。
        assert!(!should_report_completion(true, false, true));
        assert!(should_report_completion(true, false, false));
        assert!(!should_report_completion(true, true, false));
        assert!(!should_report_completion(false, false, false));
    }

    #[test]
    fn seek_immediately_invalidates_finished_before_audio_thread_runs() {
        let (tx, rx) = channel();
        let engine = PlaybackEngine {
            tx,
            snapshot: Arc::new(Mutex::new(PlaybackSnapshot {
                track_id: "track".into(),
                finished: true,
                finished_seq: 4,
                position_seconds: 120.0,
                ..Default::default()
            })),
            next_load: AtomicU64::new(1),
            active_load_seq: Arc::new(AtomicU64::new(0)),
            loudness: crate::loudness::LoudnessManager::new(
                std::env::temp_dir().join("sodam-test-loudness-1.json"),
                false,
            ),
            loudness_gain_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            eq_shared: crate::eq::EqShared::new(crate::eq::EqConfig::default()),
        };

        engine.seek(10.0);

        let snap = engine.snapshot();
        assert!(!snap.finished);
        assert!(snap.seek_pending);
        assert_eq!(snap.seek_seq, 1);
        assert_eq!(snap.position_seconds, 10.0);
        assert!(matches!(
            rx.try_recv(),
            Ok(Command::Seek {
                sequence: 1,
                seconds: 10.0,
                ref track_id,
            }) if track_id == "track"
        ));
    }

    #[test]
    fn seek_completion_updates_snapshot_without_replaying_finished_event() {
        let state = Arc::new(Mutex::new(PlaybackSnapshot {
            track_id: "track".into(),
            error: "old".into(),
            finished: true,
            seek_pending: true,
            ..Default::default()
        }));

        mark_seek_succeeded(&state, 0, 42.0, true);

        let snap = state.lock().unwrap();
        assert!(!snap.seek_pending);
        assert!(!snap.finished);
        assert!(snap.error.is_empty());
        assert!(snap.playing);
        assert_eq!(snap.position_seconds, 42.0);
    }

    #[test]
    fn failed_seek_does_not_leave_a_completion_to_be_reported_again() {
        let state = Arc::new(Mutex::new(PlaybackSnapshot {
            seek_pending: true,
            playing: true,
            ..Default::default()
        }));

        mark_seek_failed(&state, 0, "cannot rebuild".into());

        let snap = state.lock().unwrap();
        assert!(!snap.seek_pending);
        assert!(!snap.finished);
        assert!(!snap.playing);
        assert_eq!(snap.error, "cannot rebuild");
    }

    #[test]
    fn device_watcher_reports_each_switch_exactly_once() {
        let device = std::rc::Rc::new(std::cell::RefCell::new(Some("wasapi:speakers".to_string())));
        let mut watcher = DeviceWatcher::new(device.borrow().clone());
        let mut probe = || device.borrow().clone();

        // 没换设备：一个周期内一次都不报。
        assert!(advance(&mut watcher, &mut probe)
            .iter()
            .all(|changed| !changed));

        // 切到 USB 耳机：只在真正探测的那一个 tick 报一次。
        *device.borrow_mut() = Some("wasapi:usb-headset".to_string());
        let ticks = advance(&mut watcher, &mut probe);
        assert_eq!(ticks.iter().filter(|changed| **changed).count(), 1);
        assert!(ticks.last().copied().unwrap_or(false));

        // 之后不再重复报（否则会持续重建输出）。
        assert!(advance(&mut watcher, &mut probe)
            .iter()
            .all(|changed| !changed));
    }

    #[test]
    fn device_watcher_ignores_unknown_start_and_transient_failures() {
        let device: std::rc::Rc<std::cell::RefCell<Option<String>>> =
            std::rc::Rc::new(std::cell::RefCell::new(None));
        // 启动时没有默认设备：首次探测到设备只做采纳，不算切换。
        let mut watcher = DeviceWatcher::new(None);
        let mut probe = || device.borrow().clone();
        *device.borrow_mut() = Some("coreaudio:builtin".to_string());
        assert!(advance(&mut watcher, &mut probe)
            .iter()
            .all(|changed| !changed));

        // 探测失败（一瞬间拿不到默认设备）不能把正在播的歌打断。
        *device.borrow_mut() = None;
        assert!(advance(&mut watcher, &mut probe)
            .iter()
            .all(|changed| !changed));

        // 设备回来且没变：不报切换。
        *device.borrow_mut() = Some("coreaudio:builtin".to_string());
        assert!(advance(&mut watcher, &mut probe)
            .iter()
            .all(|changed| !changed));

        // 真正换成 AirPods 才报。
        *device.borrow_mut() = Some("coreaudio:airpods".to_string());
        assert_eq!(
            advance(&mut watcher, &mut probe)
                .iter()
                .filter(|changed| **changed)
                .count(),
            1
        );
    }

    #[test]
    fn watchdog_reports_stalls_but_not_pauses_or_normal_progress() {
        let now = std::time::Instant::now();
        let mut watchdog = OutputWatchdog::new(now);
        assert!(!watchdog.stalled(0.0, true, now + std::time::Duration::from_secs(14)));
        assert!(watchdog.stalled(0.0, true, now + std::time::Duration::from_secs(15)));
        assert!(!watchdog.stalled(0.0, false, now + std::time::Duration::from_secs(100)));
        assert!(!watchdog.stalled(0.0, true, now + std::time::Duration::from_secs(101)));
        assert!(!watchdog.stalled(2.0, true, now + std::time::Duration::from_secs(115)));
        assert!(!watchdog.stalled(3.0, true, now + std::time::Duration::from_secs(129)));
    }

    #[test]
    fn saved_volume_and_explicit_override_are_sanitized() {
        assert_eq!(initial_volume(0.37, None), 0.37);
        assert_eq!(initial_volume(0.0, None), 0.0);
        assert_eq!(initial_volume(0.37, Some("0")), 0.0);
        assert_eq!(initial_volume(0.37, Some("NaN")), 0.37);
        assert_eq!(initial_volume(0.37, Some("bad")), 0.37);
        assert_eq!(initial_volume(3.0, None), 1.0);
    }

    #[test]
    fn audio_thread_acknowledges_failed_loads_and_accepts_retries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("invalid.m4a");
        std::fs::write(&path, b"not an audio file").unwrap();
        let opens = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let worker_opens = opens.clone();
        let engine = PlaybackEngine::with_output(
            0.0,
            move |_, _| {
                worker_opens.fetch_add(1, Ordering::SeqCst);
                Err(rodio::DeviceSinkError::NoDevice)
            },
            || None,
        );
        for _ in 0..2 {
            let seq = engine.load(
                TrackItem {
                    id: "invalid".into(),
                    ..Default::default()
                },
                path.clone(),
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while engine.snapshot().load_seq != seq && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let snap = engine.snapshot();
            assert_eq!(snap.load_seq, seq);
            assert!(!snap.error.is_empty());
            assert!(!snap.playing && !snap.finished);
        }
        // 启动一次、两次装载各重试一次，失败没有把设备恢复永久锁死。
        assert_eq!(opens.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn disconnected_worker_acknowledges_loads() {
        let (tx, rx) = channel();
        drop(rx);
        let engine = PlaybackEngine {
            tx,
            snapshot: Arc::new(Mutex::new(PlaybackSnapshot::default())),
            next_load: AtomicU64::new(1),
            active_load_seq: Arc::new(AtomicU64::new(0)),
            loudness: crate::loudness::LoudnessManager::new(
                std::env::temp_dir().join("sodam-test-loudness-1.json"),
                false,
            ),
            loudness_gain_bits: Arc::new(AtomicU32::new(1.0_f32.to_bits())),
            eq_shared: crate::eq::EqShared::new(crate::eq::EqConfig::default()),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cached.m4a");
        std::fs::write(&path, b"cached").unwrap();
        let seq = engine.load(
            TrackItem {
                id: "failed".into(),
                ..Default::default()
            },
            path.clone(),
        );
        let snap = engine.snapshot();
        assert_eq!(snap.load_seq, seq);
        assert_eq!(snap.track_id, "failed");
        assert!(!snap.playing && !snap.finished && !snap.error.is_empty());
    }

    #[test]
    fn load_failure_acknowledges_the_request_and_clears_finished() {
        let state = Arc::new(Mutex::new(PlaybackSnapshot {
            finished: true,
            playing: true,
            seek_pending: true,
            ..Default::default()
        }));
        let track = TrackItem {
            id: "failed-track".into(),
            ..Default::default()
        };
        load_failed(&state, &track, 42, "device unavailable".into());
        let snap = state.lock().unwrap();
        assert_eq!(snap.load_seq, 42);
        assert_eq!(snap.track_id, track.id);
        assert!(!snap.playing && !snap.finished && !snap.seek_pending);
        assert!(!snap.error.is_empty());
    }

    #[test]
    fn buffer_underrun_does_not_stop_playback_but_device_loss_does() {
        // 回归：ALSA 欠载只是一次抖动，cpal 会 try_recover 接着播；
        // 写成致命错误会让界面停在「音频输出中断了。」（蓝牙 A2DP 下实测踩过）。
        let errors: OutputErrors = Arc::new(Mutex::new(None));
        assert_eq!(
            record_stream_error(&rodio::cpal::StreamError::BufferUnderrun, &errors),
            "underrun"
        );
        assert!(
            errors.lock().unwrap().is_none(),
            "欠载不能写致命错误，否则整首会停住"
        );

        // 设备真的没了，仍然要停机报错。
        assert_eq!(
            record_stream_error(&rodio::cpal::StreamError::DeviceNotAvailable, &errors),
            "device_lost"
        );
        assert_eq!(
            errors.lock().unwrap().as_deref(),
            Some("音频输出中断了。"),
            "设备丢失必须写致命错误"
        );
    }

    #[test]
    fn engine_starts_without_audio_device_and_reports_state() {
        // 确定性模拟没有音频设备：不依赖 runner 恰好未安装声卡。
        let engine =
            PlaybackEngine::with_output(1.0, |_, _| Err(rodio::DeviceSinkError::NoDevice), || None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while engine.snapshot().error.is_empty() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let snap = engine.snapshot();
        assert_eq!(snap.volume, 1.0);
        assert!(!snap.playing);
        assert!(!snap.error.is_empty());
    }
}
