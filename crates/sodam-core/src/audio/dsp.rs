//! 实时音频回调 DSP 包装器：淡入淡出、响度均衡增益与参数均衡器（PEQ）。
//!
//! 全部在音频回调线程上零锁、零分配运行。

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::Arc;

/// 暂停/恢复淡入淡出时长（ms）。
pub(super) const PAUSE_FADE_MS: u32 = 150;
/// 切歌与 Seek 淡入时长（ms）。
pub(super) const TRACK_FADE_IN_MS: u32 = 80;

pub(super) const FADE_STEADY: u8 = 0;
pub(super) const FADE_IN: u8 = 1;
pub(super) const FADE_OUT_TO_PAUSE: u8 = 2;

/// 跨线程无锁淡入淡出控制器。
pub(super) struct FadeControl {
    mode: AtomicU8,
    duration_ms: AtomicU32,
    fade_out_done: AtomicBool,
}

impl FadeControl {
    pub(super) fn new(initial_mode: u8, duration_ms: u32) -> Arc<Self> {
        Arc::new(Self {
            mode: AtomicU8::new(initial_mode),
            duration_ms: AtomicU32::new(duration_ms.max(1)),
            fade_out_done: AtomicBool::new(false),
        })
    }

    pub(super) fn start_fade_in(&self, duration_ms: u32) {
        self.duration_ms
            .store(duration_ms.max(1), Ordering::Relaxed);
        self.fade_out_done.store(false, Ordering::Release);
        self.mode.store(FADE_IN, Ordering::Release);
    }

    pub(super) fn start_fade_out(&self, duration_ms: u32) {
        self.duration_ms
            .store(duration_ms.max(1), Ordering::Relaxed);
        self.fade_out_done.store(false, Ordering::Release);
        self.mode.store(FADE_OUT_TO_PAUSE, Ordering::Release);
    }

    pub(super) fn is_fade_out_done(&self) -> bool {
        self.fade_out_done.load(Ordering::Acquire)
    }
}

/// 音频淡入淡出包装器：在实时回调中零锁应用 smoothstep 曲线，
/// 用于暂停/恢复（150ms）与切歌/Seek（80ms）的柔和过渡，消除咔哒声与断崖感。
pub(super) struct FadeSource<S> {
    inner: S,
    control: Arc<FadeControl>,
    gain: f32,
    samples_per_ms: f32,
}

impl<S: rodio::Source<Item = f32>> FadeSource<S> {
    pub(super) fn new(inner: S, control: Arc<FadeControl>, start_gain: f32) -> Self {
        let rate = inner.sample_rate().get() as f32;
        let channels = inner.channels().get() as f32;
        let samples_per_ms = (rate * channels / 1000.0).max(1.0);
        Self {
            inner,
            control,
            gain: start_gain.clamp(0.0, 1.0),
            samples_per_ms,
        }
    }
}

impl<S: rodio::Source<Item = f32>> Iterator for FadeSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        let mode = self.control.mode.load(Ordering::Acquire);
        match mode {
            FADE_STEADY if self.gain >= 0.9999 => Some(sample),
            FADE_IN | FADE_STEADY => {
                let dur_ms = self.control.duration_ms.load(Ordering::Relaxed).max(1) as f32;
                let step = 1.0 / (self.samples_per_ms * dur_ms);
                self.gain = (self.gain + step).min(1.0);
                if self.gain >= 1.0 {
                    let _ = self.control.mode.compare_exchange(
                        FADE_IN,
                        FADE_STEADY,
                        Ordering::Release,
                        Ordering::Relaxed,
                    );
                    return Some(sample);
                }
                let g = self.gain;
                let eased = g * g * (3.0 - 2.0 * g);
                Some(sample * eased)
            }
            FADE_OUT_TO_PAUSE => {
                let dur_ms = self.control.duration_ms.load(Ordering::Relaxed).max(1) as f32;
                let step = 1.0 / (self.samples_per_ms * dur_ms);
                self.gain = (self.gain - step).max(0.0);
                if self.gain <= 0.0 {
                    self.control.fade_out_done.store(true, Ordering::Release);
                    return Some(0.0);
                }
                let g = self.gain;
                let eased = g * g * (3.0 - 2.0 * g);
                Some(sample * eased)
            }
            _ => Some(sample),
        }
    }
}

impl<S: rodio::Source<Item = f32>> rodio::Source for FadeSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: std::time::Duration) -> Result<(), rodio::source::SeekError> {
        let res = self.inner.try_seek(pos);
        if res.is_ok() {
            self.gain = 0.0;
            self.control.start_fade_in(TRACK_FADE_IN_MS);
        }
        res
    }
}

/// 响度均衡增益包装器：在实时音频回调中零锁、零分配地应用固定增益，
/// 并在目标增益变化时执行约 100ms 的线性平滑渐变，避免切歌或开关切换时突变。
pub(super) struct LoudnessSource<S> {
    inner: S,
    target_bits: Arc<AtomicU32>,
    current_gain: f32,
    ramp_samples: f32,
}

impl<S: rodio::Source> LoudnessSource<S> {
    pub(super) fn new(inner: S, target_bits: Arc<AtomicU32>, initial_gain: f32) -> Self {
        let rate = inner.sample_rate().get() as f32;
        let channels = inner.channels().get() as f32;
        let ramp_samples = (rate * channels * 0.1).max(1.0);
        Self {
            inner,
            target_bits,
            current_gain: initial_gain,
            ramp_samples,
        }
    }
}

impl<S: rodio::Source> Iterator for LoudnessSource<S> {
    type Item = S::Item;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        let target = f32::from_bits(self.target_bits.load(Ordering::Relaxed));
        let diff = target - self.current_gain;
        if diff.abs() > 1e-5 {
            let step = (diff.abs() / self.ramp_samples).max(1e-5);
            if diff > 0.0 {
                self.current_gain = (self.current_gain + step).min(target);
            } else {
                self.current_gain = (self.current_gain - step).max(target);
            }
        } else {
            self.current_gain = target;
        }
        Some(sample * self.current_gain)
    }
}

impl<S: rodio::Source> rodio::Source for LoudnessSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: std::time::Duration) -> Result<(), rodio::source::SeekError> {
        self.inner.try_seek(pos)
    }
}

/// 耳机参数均衡器包装器：在实时音频回调中零锁读取目标预设，切换时自动 30ms 平滑交叉淡化。
pub(super) struct EqSource<S> {
    inner: S,
    shared: Arc<crate::eq::EqShared>,
    seen_revision: u64,
    processor: crate::eq::EqProcessor,
}

impl<S: rodio::Source<Item = f32>> EqSource<S> {
    pub(super) fn new(inner: S, shared: Arc<crate::eq::EqShared>) -> Self {
        let seen_revision = shared.revision();
        let initial = shared.snapshot();
        let processor = crate::eq::EqProcessor::new(
            inner.sample_rate().get(),
            inner.channels().get(),
            &initial,
        );
        Self {
            inner,
            shared,
            seen_revision,
            processor,
        }
    }
}

impl<S: rodio::Source<Item = f32>> Iterator for EqSource<S> {
    type Item = f32;

    fn next(&mut self) -> Option<Self::Item> {
        let sample = self.inner.next()?;
        let rev = self.shared.revision();
        if rev != self.seen_revision {
            if let Some(config) = self.shared.try_snapshot() {
                self.processor.apply_config(&config);
                self.seen_revision = rev;
            }
        }
        Some(self.processor.process_sample(sample))
    }
}

impl<S: rodio::Source<Item = f32>> rodio::Source for EqSource<S> {
    fn current_span_len(&self) -> Option<usize> {
        self.inner.current_span_len()
    }

    fn channels(&self) -> rodio::ChannelCount {
        self.inner.channels()
    }

    fn sample_rate(&self) -> rodio::SampleRate {
        self.inner.sample_rate()
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        self.inner.total_duration()
    }

    fn try_seek(&mut self, pos: std::time::Duration) -> Result<(), rodio::source::SeekError> {
        let res = self.inner.try_seek(pos);
        if res.is_ok() {
            self.processor.reset();
        }
        res
    }
}
