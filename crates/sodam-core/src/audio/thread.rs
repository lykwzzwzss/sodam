//! 专属音频播放线程：命令循环、播放器重建与无缝设备热切换。

use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use super::device::{DeviceWatcher, OutputErrors, OutputResult, OutputWatchdog};
use super::dsp::{
    EqSource, FadeControl, FadeSource, LoudnessSource, FADE_IN, PAUSE_FADE_MS, TRACK_FADE_IN_MS,
};
use super::{
    load_failed, log_engine_failure, mark_seek_failed, mark_seek_succeeded, set_error,
    should_report_completion, spawn_loudness_analysis, sync_progress, Command, PlaybackSnapshot,
    AUDIO_DEVICE_UNAVAILABLE, TRACK_FILE_UNREADABLE,
};

/// 从文件重新建立播放器，并恢复到指定位置。
///
/// 已播完的 rodio source 是不可逆的：`try_seek()` 会返回 `Ok` 但不会移动。
/// 所以 seek 失败/源已结束时必须重新打开解码器，不能继续复用旧 `Player`。
#[allow(clippy::too_many_arguments)]
pub(super) fn rebuild_player_at(
    mixer: &rodio::mixer::Mixer,
    path: &std::path::Path,
    position: std::time::Duration,
    volume: f32,
    paused: bool,
    loudness_gain_bits: Arc<AtomicU32>,
    initial_gain: f32,
    eq_shared: Arc<crate::eq::EqShared>,
) -> Result<(rodio::Player, Arc<FadeControl>), String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) => {
            log_engine_failure("重新打开音频文件失败", &err);
            return Err(TRACK_FILE_UNREADABLE.to_string());
        }
    };
    // 使用 TryFrom<File>，让 rodio 知道 byte length，后退 seek 才可靠。
    let decoder = match rodio::Decoder::try_from(file) {
        Ok(decoder) => decoder,
        Err(err) => {
            log_engine_failure("重新解码音频失败", &err);
            return Err(TRACK_FILE_UNREADABLE.to_string());
        }
    };
    let (player, source) = rodio::Player::new();
    let fade = FadeControl::new(FADE_IN, TRACK_FADE_IN_MS);
    player.set_volume(volume);
    player.append(FadeSource::new(
        EqSource::new(
            LoudnessSource::new(decoder, loudness_gain_bits, initial_gain),
            eq_shared,
        ),
        Arc::clone(&fade),
        0.0,
    ));
    // 先暂停并挂到 mixer，再执行 try_seek：rodio 的 try_seek 需要音频回调驱动才会返回，
    // 挂入前已 pause()，不会从旧起点漏出声音。
    player.pause();
    mixer.add(source);
    if position > std::time::Duration::ZERO && player.try_seek(position).is_err() {
        return Err("音频源不支持后退/跳转".to_string());
    }
    if !paused {
        player.play();
    }
    Ok((player, fade))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn audio_thread(
    rx: Receiver<Command>,
    state: Arc<Mutex<PlaybackSnapshot>>,
    loudness: crate::loudness::LoudnessManager,
    loudness_gain_bits: Arc<AtomicU32>,
    eq_shared: Arc<crate::eq::EqShared>,
    active_load_seq: Arc<AtomicU64>,
    mut open_output: impl FnMut(Option<&str>, OutputErrors) -> OutputResult,
    mut probe: impl FnMut() -> Option<String>,
) {
    let stream_error = Arc::new(Mutex::new(None));
    let mut preferred_device: Option<String> = None;
    // 失效的输出会在下一次装载时重新打开，不把启动时/休眠后的失败永久锁死。
    let mut output = match open_output(preferred_device.as_deref(), stream_error.clone()) {
        Ok(device) => Some(device),
        Err(err) => {
            log_engine_failure("音频设备不可用", &err);
            set_error(&state, "找不到可用的音频设备。".to_string());
            None
        }
    };

    let mut player: Option<rodio::Player> = None;
    let mut fade_control: Option<Arc<FadeControl>> = None;
    // 是否正在执行 150ms 淡出暂停：期间 UI 已显示为暂停，等淡出归零后再真正调用 player.pause()。
    let mut pending_pause = false;
    // 重建输出时要从原位置续播，必须记住当前曲目的文件路径。
    let mut current_path: Option<PathBuf> = None;
    let mut device_watcher = DeviceWatcher::new(probe());
    let mut watchdog = OutputWatchdog::new(std::time::Instant::now());
    // 当前曲目是否已经上报过「播完」；换曲时重置
    let mut finished_reported = false;
    loop {
        let stream_failure = stream_error
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take();
        if let Some(error) = stream_failure {
            if let Some(previous) = player.take() {
                previous.stop();
            }
            fade_control = None;
            pending_pause = false;
            current_path = None;
            output = None;
            set_error(&state, error);
            finished_reported = true;
        }
        // 为什么要超时 recv：进度必须**持续**更新（UI 的进度条与逐字歌词依赖它）。
        // 25ms 一拍配合采集时间戳，既不占 CPU，又能把跨线程时钟误差压到几毫秒内。
        let command = match rx.recv_timeout(std::time::Duration::from_millis(25)) {
            Ok(command) => Some(command),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let Some(command) = command else {
            if let Some(current) = &player {
                if pending_pause
                    && fade_control
                        .as_ref()
                        .is_none_or(|fade| fade.is_fade_out_done())
                {
                    current.pause();
                    pending_pause = false;
                }
                if watchdog.stalled(
                    current.get_pos().as_secs_f64(),
                    !pending_pause && !current.is_paused() && !current.empty(),
                    std::time::Instant::now(),
                ) {
                    if let Some(previous) = player.take() {
                        previous.stop();
                    }
                    fade_control = None;
                    pending_pause = false;
                    current_path = None;
                    output = None;
                    set_error(&state, "音频输出长时间无响应，请重试播放".to_string());
                    finished_reported = true;
                    continue;
                }
                sync_progress(&state, current, pending_pause);
                // 播完：置 finished，UI 会据此自动切下一首
                // 注意：sync_progress 会把 playing 置 false，所以这里不能用 playing 判断，
                // 必须用本地的 finished_reported 标志（否则自动下一首永远不触发）。
                let empty = current.empty();
                let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
                if should_report_completion(empty, finished_reported, snap.seek_pending) {
                    finished_reported = true;
                    pending_pause = false;
                    snap.playing = false;
                    snap.finished = true;
                    snap.finished_seq = snap.finished_seq.wrapping_add(1);
                }
            }
            // 设备切换放在「播完」判定**之后**：仅当未锁定特定输出设备时，自动跟随系统默认设备。
            if preferred_device.is_none() && device_watcher.poll(&mut probe) {
                switch_output_device(
                    preferred_device.as_deref(),
                    &mut output,
                    &mut player,
                    &mut fade_control,
                    &mut pending_pause,
                    &mut current_path,
                    &mut watchdog,
                    &state,
                    &stream_error,
                    &mut open_output,
                    &loudness_gain_bits,
                    &eq_shared,
                );
            }
            continue;
        };
        match command {
            Command::Load {
                track,
                path,
                sequence,
                position_seconds,
                paused,
            } => {
                // 立即更新装载序号，让上一首仍在跑的响度分析线程失效。
                active_load_seq.store(sequence, Ordering::Release);
                if let Some(previous) = player.take() {
                    previous.stop();
                }
                fade_control = None;
                pending_pause = false;
                if output.is_none() {
                    match open_output(preferred_device.as_deref(), stream_error.clone()) {
                        Ok(device) => output = Some(device),
                        Err(err) => {
                            log_engine_failure("装载时重开音频设备失败", &err);
                            current_path = None;
                            finished_reported = true;
                            load_failed(
                                &state,
                                &track,
                                sequence,
                                "找不到可用的音频设备。".to_string(),
                            );
                            continue;
                        }
                    }
                }
                let Some(device) = &output else {
                    continue;
                };
                let file = match std::fs::File::open(&path) {
                    Ok(file) => file,
                    Err(err) => {
                        log_engine_failure("打开音频文件失败", &err);
                        // 旧路径必须清掉：否则之后拖进度条会用上一首的文件重建播放，
                        // 界面显示新曲目、实际播的是旧音频。
                        current_path = None;
                        let message = TRACK_FILE_UNREADABLE.to_string();
                        load_failed(&state, &track, sequence, message);
                        continue;
                    }
                };
                let decoder = match rodio::Decoder::try_from(file) {
                    Ok(decoder) => decoder,
                    Err(err) => {
                        log_engine_failure("解码失败（文件可能是坏的音频文件）", &err);
                        current_path = None;
                        let message = TRACK_FILE_UNREADABLE.to_string();
                        load_failed(&state, &track, sequence, message);
                        continue;
                    }
                };
                let (new_player, source) = rodio::Player::new();
                let new_fade = FadeControl::new(FADE_IN, TRACK_FADE_IN_MS);
                let volume = state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .volume;
                let (target_gain, needs_analysis) = if loudness.is_enabled() {
                    match loudness.get_valid_gain(&track.id, &path) {
                        Some(gain) => (gain, false),
                        None => (1.0, true),
                    }
                } else {
                    (1.0, false)
                };
                loudness_gain_bits.store(target_gain.to_bits(), Ordering::Relaxed);
                new_player.set_volume(volume);
                new_player.append(FadeSource::new(
                    EqSource::new(
                        LoudnessSource::new(decoder, Arc::clone(&loudness_gain_bits), target_gain),
                        Arc::clone(&eq_shared),
                    ),
                    Arc::clone(&new_fade),
                    0.0,
                ));
                // 先暂停再接到 mixer：恢复上次进度时不会先漏出一小段开头。
                new_player.pause();
                device.mixer().add(source);
                let mut start_position = 0.0;
                if position_seconds > 0.0 {
                    let target = std::time::Duration::from_secs_f64(position_seconds);
                    match new_player.try_seek(target) {
                        Ok(()) => start_position = position_seconds,
                        Err(err) => log_engine_failure("恢复播放位置失败", &err),
                    }
                }
                if !paused {
                    new_player.play();
                }
                {
                    let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
                    snap.load_seq = sequence;
                    snap.track_id = track.id.clone();
                    snap.title = track.title.clone();
                    snap.playing = !paused;
                    snap.position_seconds = start_position;
                    snap.position_captured_at = Some(std::time::Instant::now());
                    snap.duration_seconds = track.duration_seconds.max(0) as f64;
                    snap.error.clear();
                    snap.finished = false;
                    snap.seek_pending = false;
                    finished_reported = false;
                }
                if needs_analysis {
                    spawn_loudness_analysis(
                        loudness.clone(),
                        Arc::clone(&loudness_gain_bits),
                        Arc::clone(&active_load_seq),
                        sequence,
                        track.id.clone(),
                        path.clone(),
                    );
                }
                player = Some(new_player);
                fade_control = Some(new_fade);
                current_path = Some(path);
                watchdog = OutputWatchdog::new(std::time::Instant::now());
            }
            Command::Toggle => {
                if let Some(current) = &player {
                    if current.is_paused() || pending_pause {
                        pending_pause = false;
                        if let Some(fade) = &fade_control {
                            fade.start_fade_in(PAUSE_FADE_MS);
                        }
                        current.play();
                    } else if let Some(fade) = &fade_control {
                        fade.start_fade_out(PAUSE_FADE_MS);
                        pending_pause = true;
                    } else {
                        current.pause();
                    }
                    sync_progress(&state, current, pending_pause);
                } else {
                    set_error(&state, "还没有可播放的曲目".to_string());
                }
            }
            Command::Seek {
                sequence,
                seconds,
                track_id,
            } => {
                let current_track = state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .track_id
                    .clone();
                // 排队期间已切到别的曲目：这次 seek 已经过期。
                if current_track != track_id {
                    continue;
                }

                let target = std::time::Duration::from_secs_f64(seconds);
                let volume = state
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .volume;
                let paused = pending_pause || player.as_ref().is_some_and(rodio::Player::is_paused);
                if pending_pause {
                    if let Some(current) = &player {
                        current.pause();
                    }
                    pending_pause = false;
                }
                let in_place = player
                    .as_ref()
                    .filter(|current| !current.empty())
                    .is_some_and(|current| current.try_seek(target).is_ok() && !current.empty());
                if in_place {
                    mark_seek_succeeded(&state, sequence, seconds, !paused);
                    finished_reported = false;
                    watchdog = OutputWatchdog::new(std::time::Instant::now());
                    continue;
                }

                if let Some(previous) = player.take() {
                    previous.stop();
                }
                fade_control = None;
                if output.is_none() {
                    match open_output(preferred_device.as_deref(), stream_error.clone()) {
                        Ok(device) => output = Some(device),
                        Err(err) => {
                            finished_reported = true;
                            log_engine_failure("重开音频输出失败", &err);
                            let message = AUDIO_DEVICE_UNAVAILABLE.to_string();
                            mark_seek_failed(&state, sequence, message);
                            continue;
                        }
                    }
                }
                let Some(path) = current_path.clone() else {
                    finished_reported = true;
                    mark_seek_failed(&state, sequence, "当前曲目没有可重新打开的文件".to_string());
                    continue;
                };
                let Some(device) = output.as_ref() else {
                    finished_reported = true;
                    let message = AUDIO_DEVICE_UNAVAILABLE.to_string();
                    mark_seek_failed(&state, sequence, message);
                    continue;
                };
                let initial_gain = f32::from_bits(loudness_gain_bits.load(Ordering::Relaxed));
                match rebuild_player_at(
                    device.mixer(),
                    &path,
                    target,
                    volume,
                    paused,
                    Arc::clone(&loudness_gain_bits),
                    initial_gain,
                    Arc::clone(&eq_shared),
                ) {
                    Ok((rebuilt, rebuilt_fade)) => {
                        player = Some(rebuilt);
                        fade_control = Some(rebuilt_fade);
                        watchdog = OutputWatchdog::new(std::time::Instant::now());
                        mark_seek_succeeded(&state, sequence, seconds, !paused);
                        finished_reported = false;
                    }
                    Err(err) => {
                        // 绝不能把空 player 留在“尚未上报完成”的状态：
                        // 下一个 tick 会重新上报 finished，UI 仍会自动下一首。
                        finished_reported = true;
                        mark_seek_failed(&state, sequence, err);
                    }
                }
            }
            Command::SetVolume(volume) => {
                if let Some(current) = &player {
                    current.set_volume(volume);
                }
                {
                    let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
                    snap.volume = volume;
                }
            }
            Command::SetOutputDevice(next_device) => {
                if preferred_device != next_device {
                    preferred_device = next_device;
                    switch_output_device(
                        preferred_device.as_deref(),
                        &mut output,
                        &mut player,
                        &mut fade_control,
                        &mut pending_pause,
                        &mut current_path,
                        &mut watchdog,
                        &state,
                        &stream_error,
                        &mut open_output,
                        &loudness_gain_bits,
                        &eq_shared,
                    );
                }
            }
        }
        if let Some(current) = &player {
            sync_progress(&state, current, pending_pause);
        }
    }
}

/// 切换输出设备（手动选择或跟随系统默认变更）后把输出重建到新设备，并从原位置继续播放。
#[allow(clippy::too_many_arguments)]
fn switch_output_device(
    preferred: Option<&str>,
    output: &mut Option<rodio::MixerDeviceSink>,
    player: &mut Option<rodio::Player>,
    fade_control: &mut Option<Arc<FadeControl>>,
    pending_pause: &mut bool,
    current_path: &mut Option<PathBuf>,
    watchdog: &mut OutputWatchdog,
    state: &Arc<Mutex<PlaybackSnapshot>>,
    stream_error: &Arc<Mutex<Option<String>>>,
    open_output: &mut impl FnMut(Option<&str>, OutputErrors) -> OutputResult,
    loudness_gain_bits: &Arc<AtomicU32>,
    eq_shared: &Arc<crate::eq::EqShared>,
) {
    // 先把续播信息取出来，再去动旧流。
    let resume = player
        .as_ref()
        .filter(|current| !current.empty())
        .map(|current| (current.get_pos(), *pending_pause || current.is_paused()));
    let volume = state
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .volume;

    let new_output = match open_output(preferred, stream_error.clone()) {
        Ok(new_output) => new_output,
        Err(err) => {
            log_engine_failure("切换音频输出设备失败", &err);
            return;
        }
    };
    if let Some(previous) = player.take() {
        previous.stop();
    }
    *fade_control = None;
    *pending_pause = false;
    *output = Some(new_output);

    let Some((position, paused)) = resume else {
        // 没在播（已停止 / 已播完）：换好输出即可，下一次装载直接用新设备。
        *current_path = None;
        return;
    };
    let Some(path) = current_path.clone() else {
        return;
    };

    let Some(device) = output.as_ref() else {
        return;
    };
    let initial_gain = f32::from_bits(loudness_gain_bits.load(Ordering::Relaxed));
    let (new_player, new_fade) = match rebuild_player_at(
        device.mixer(),
        &path,
        position,
        volume,
        paused,
        Arc::clone(loudness_gain_bits),
        initial_gain,
        Arc::clone(eq_shared),
    ) {
        Ok(rebuilt) => rebuilt,
        Err(err) => {
            log_engine_failure("切换音频设备后重新打开失败", &err);
            set_error(state, "切换音频设备后没能继续播放。".to_string());
            return;
        }
    };
    *player = Some(new_player);
    *fade_control = Some(new_fade);
    *watchdog = OutputWatchdog::new(std::time::Instant::now());
    {
        let mut snap = state.lock().unwrap_or_else(|error| error.into_inner());
        snap.position_seconds = position.as_secs_f64();
        snap.position_captured_at = Some(std::time::Instant::now());
        snap.playing = !paused;
        snap.error.clear();
    }
}
