//! 耳机参数均衡器（Parametric EQ，简称 PEQ）。
//!
//! 使用双精度（`f64`）Direct Form II Transposed 双二阶滤波器（Biquad）实现，
//! 滤波公式遵循 RBJ Audio EQ Cookbook（与 Equalizer APO / oratory1990 的 Q-factor 定义一致），
//! 并在切换预设时执行 ~30ms 线性交叉淡化（crossfade），实时切换无爆音。

use serde::{Deserialize, Deserializer, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// 内置与自定义耳机均衡器预设。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EqPreset {
    /// 关闭（原始直通）。
    #[default]
    Off,
    /// 水月雨 Old Fashioned · 温和日常（方案 A）：保留中频人声，适度补足低频与 4.5 kHz 细节。
    MoondropOldFashionedMild,
    /// 水月雨 Old Fashioned · Harman 校正（方案 B，基于 oratory1990 实测预设）。
    MoondropOldFashionedHarman,
    /// 用户导入的 AutoEQ / Equalizer APO 自定义配置。
    Custom,
}

impl<'de> Deserialize<'de> for EqPreset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = Option::<String>::deserialize(deserializer)?;
        Ok(match raw.as_deref().map(str::trim) {
            Some("moondrop_old_fashioned_mild") => Self::MoondropOldFashionedMild,
            Some("moondrop_old_fashioned_harman") => Self::MoondropOldFashionedHarman,
            Some("custom") => Self::Custom,
            _ => Self::Off,
        })
    }
}

impl EqPreset {
    /// 预设的整体前级增益（dB），用于预留 headroom 防止正向均衡引发削波。
    pub const fn preamp_db(self) -> f64 {
        match self {
            Self::Off | Self::Custom => 0.0,
            Self::MoondropOldFashionedMild => -6.0,
            Self::MoondropOldFashionedHarman => -14.5,
        }
    }

    /// 预设包含的滤波段列表。
    pub const fn bands(self) -> &'static [EqBand] {
        match self {
            Self::Off | Self::Custom => &[],
            Self::MoondropOldFashionedMild => &MOONDROP_OLD_FASHIONED_MILD_BANDS,
            Self::MoondropOldFashionedHarman => &MOONDROP_OLD_FASHIONED_HARMAN_BANDS,
        }
    }
}

/// 滤波器类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    /// 低频搁架滤波（Low Shelf，Equalizer APO `LSC`）。
    LowShelf,
    /// 高频搁架滤波（High Shelf，Equalizer APO `HSC`）。
    HighShelf,
    /// 峰值/参量滤波（Peaking EQ，Equalizer APO `PK`）。
    Peaking,
}

/// 单个参量均衡频段。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub kind: FilterKind,
    pub freq_hz: f64,
    pub gain_db: f64,
    pub q: f64,
}

/// 用户导入的自定义 PEQ 配置文件（兼容 AutoEQ / Equalizer APO `.txt`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomEqProfile {
    pub name: String,
    pub preamp_db: f64,
    pub bands: Vec<EqBand>,
}

/// 解析 AutoEQ / Equalizer APO `.txt` 参量均衡文本。
///
/// 支持标准格式：
/// - `Preamp: -6.2 dB`
/// - `Filter 1: ON PK Fc 105 Hz Gain 4.5 dB Q 0.71`
/// - `Filter 2: ON LSC Fc 85 Hz Gain 3.0 dB Q 0.71`（也兼容 `LS` / `HSC` / `HS`）
/// - `Filter 3: OFF ...`（忽略）
pub fn parse_autoeq_txt(default_name: &str, text: &str) -> Result<CustomEqProfile, String> {
    let mut preamp_db = 0.0_f64;
    let mut has_preamp = false;
    let mut bands = Vec::new();

    for raw_line in text.lines() {
        let line = raw_line.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') || line.starts_with("//") {
            continue;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(rest) = lower.strip_prefix("preamp:") {
            let token = rest.split_whitespace().next().unwrap_or("");
            if let Ok(val) = token.trim_end_matches("db").parse::<f64>() {
                if val.is_finite() {
                    preamp_db = val.clamp(-30.0, 12.0);
                    has_preamp = true;
                }
            }
            continue;
        }
        if lower.starts_with("filter") {
            let Some((_, after_colon)) = line.split_once(':') else {
                continue;
            };
            let tokens: Vec<&str> = after_colon.split_whitespace().collect();
            if tokens.len() < 2 {
                continue;
            }
            if !tokens[0].eq_ignore_ascii_case("ON") {
                continue;
            }
            let kind = match tokens[1].to_ascii_uppercase().as_str() {
                "PK" | "PEAK" | "PEAKING" => FilterKind::Peaking,
                "LSC" | "LS" | "LSQ" | "LOWSHELF" => FilterKind::LowShelf,
                "HSC" | "HS" | "HSQ" | "HIGHSHELF" => FilterKind::HighShelf,
                _ => continue,
            };
            let mut freq_hz: Option<f64> = None;
            let mut gain_db: Option<f64> = None;
            let mut q: Option<f64> = None;
            let mut i = 2;
            while i + 1 < tokens.len() {
                let key = tokens[i].to_ascii_lowercase();
                let val_str = tokens[i + 1];
                match key.as_str() {
                    "fc" => {
                        if let Ok(v) = val_str
                            .trim_end_matches("Hz")
                            .trim_end_matches("hz")
                            .parse::<f64>()
                        {
                            freq_hz = Some(v);
                        }
                        i += 2;
                    }
                    "gain" => {
                        if let Ok(v) = val_str
                            .trim_end_matches("dB")
                            .trim_end_matches("db")
                            .parse::<f64>()
                        {
                            gain_db = Some(v);
                        }
                        i += 2;
                    }
                    "q" => {
                        if let Ok(v) = val_str.parse::<f64>() {
                            q = Some(v);
                        }
                        i += 2;
                    }
                    _ => {
                        i += 1;
                    }
                }
            }
            if let (Some(f), Some(g)) = (freq_hz, gain_db) {
                let q_val = q.unwrap_or(0.707);
                if f.is_finite()
                    && g.is_finite()
                    && q_val.is_finite()
                    && (10.0..=24_000.0).contains(&f)
                    && q_val > 0.05
                    && q_val <= 50.0
                {
                    bands.push(EqBand {
                        kind,
                        freq_hz: f,
                        gain_db: g.clamp(-30.0, 30.0),
                        q: q_val,
                    });
                }
            }
        }
    }

    if bands.is_empty() && !has_preamp {
        return Err("未在文件中找到有效的 AutoEQ / Equalizer APO 频段配置".to_string());
    }
    let name = default_name.trim();
    Ok(CustomEqProfile {
        name: if name.is_empty() {
            "Custom PEQ".to_string()
        } else {
            name.to_string()
        },
        preamp_db,
        bands,
    })
}

/// 生效中的完整均衡器配置（预设 + 可选自定义曲线）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EqConfig {
    pub preset: EqPreset,
    pub custom: Option<CustomEqProfile>,
}

/// 跨线程共享的均衡器目标配置：音频线程每样本只做一次 Relaxed 原子读，
/// 仅在配置版本号变更时才 `try_lock()` 同步新曲线，保证实时音频回调零阻塞。
pub struct EqShared {
    revision: AtomicU64,
    config: Mutex<EqConfig>,
}

impl EqShared {
    pub fn new(config: EqConfig) -> Arc<Self> {
        Arc::new(Self {
            revision: AtomicU64::new(1),
            config: Mutex::new(config),
        })
    }

    pub fn update(&self, config: EqConfig) {
        let mut guard = self.config.lock().unwrap_or_else(|e| e.into_inner());
        if *guard != config {
            *guard = config;
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn snapshot(&self) -> EqConfig {
        self.config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn try_snapshot(&self) -> Option<EqConfig> {
        self.config.try_lock().ok().map(|guard| guard.clone())
    }
}

/// 方案 A：水月雨 Old Fashioned · 温和日常。
/// 保留宽松人声底色，针对开放式压耳的低频滚降与 4–5 kHz 凹陷做温和补偿，留足动态余量。
const MOONDROP_OLD_FASHIONED_MILD_BANDS: [EqBand; 4] = [
    EqBand {
        kind: FilterKind::LowShelf,
        freq_hz: 85.0,
        gain_db: 4.5,
        q: 0.71,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 180.0,
        gain_db: -1.5,
        q: 0.80,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 4500.0,
        gain_db: 3.5,
        q: 1.40,
    },
    EqBand {
        kind: FilterKind::HighShelf,
        freq_hz: 10000.0,
        gain_db: 1.0,
        q: 0.71,
    },
];

/// 方案 B：水月雨 Old Fashioned · Harman 校正（基于 oratory1990 GRAS 实测 10 段 PEQ）。
const MOONDROP_OLD_FASHIONED_HARMAN_BANDS: [EqBand; 10] = [
    EqBand {
        kind: FilterKind::LowShelf,
        freq_hz: 55.0,
        gain_db: 9.0,
        q: 0.71,
    },
    EqBand {
        kind: FilterKind::LowShelf,
        freq_hz: 105.0,
        gain_db: 5.5,
        q: 0.71,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 180.0,
        gain_db: -4.0,
        q: 0.65,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 3050.0,
        gain_db: -8.0,
        q: 0.90,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 3300.0,
        gain_db: -2.3,
        q: 5.00,
    },
    EqBand {
        kind: FilterKind::HighShelf,
        freq_hz: 4500.0,
        gain_db: -1.0,
        q: 0.71,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 4650.0,
        gain_db: -5.0,
        q: 6.00,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 4700.0,
        gain_db: 9.5,
        q: 1.20,
    },
    EqBand {
        kind: FilterKind::Peaking,
        freq_hz: 7500.0,
        gain_db: -2.0,
        q: 3.00,
    },
    EqBand {
        kind: FilterKind::HighShelf,
        freq_hz: 10000.0,
        gain_db: 0.5,
        q: 0.71,
    },
];

/// 归一化后的双二阶滤波器系数。
#[derive(Debug, Clone, Copy)]
struct BiquadCoeffs {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
}

impl BiquadCoeffs {
    fn from_band(band: EqBand, sample_rate: f64) -> Option<Self> {
        if !sample_rate.is_finite() || sample_rate <= 0.0 || !band.q.is_finite() || band.q <= 0.0 {
            return None;
        }
        // 频率必须严格低于 Nyquist，避免高频段在低采样率音频上发散。
        let nyquist = sample_rate * 0.49;
        if !band.freq_hz.is_finite() || band.freq_hz <= 0.0 || band.freq_hz >= nyquist {
            return None;
        }
        if band.gain_db.abs() < 1e-6 {
            return None;
        }

        let a = 10.0_f64.powf(band.gain_db / 40.0);
        let w0 = std::f64::consts::TAU * band.freq_hz / sample_rate;
        let cos_w0 = w0.cos();
        let sin_w0 = w0.sin();
        // Equalizer APO / oratory1990 的 PK / LSC / HSC 均使用 Q-factor 定义。
        let alpha = sin_w0 / (2.0 * band.q);
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;

        let (b0, b1, b2, a0, a1, a2) = match band.kind {
            FilterKind::Peaking => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            FilterKind::LowShelf => (
                a * ((a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                a * ((a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                (a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                (a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
            ),
            FilterKind::HighShelf => (
                a * ((a + 1.0) + (a - 1.0) * cos_w0 + two_sqrt_a_alpha),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                a * ((a + 1.0) + (a - 1.0) * cos_w0 - two_sqrt_a_alpha),
                (a + 1.0) - (a - 1.0) * cos_w0 + two_sqrt_a_alpha,
                2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                (a + 1.0) - (a - 1.0) * cos_w0 - two_sqrt_a_alpha,
            ),
        };

        if !a0.is_finite() || a0.abs() < 1e-12 {
            return None;
        }
        Some(Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
        })
    }
}

/// 单声道单段 Direct Form II Transposed 状态。
#[derive(Debug, Clone, Copy, Default)]
struct BiquadState {
    z1: f64,
    z2: f64,
}

impl BiquadState {
    #[inline]
    fn process(&mut self, x: f64, c: &BiquadCoeffs) -> f64 {
        let y = c.b0 * x + self.z1;
        self.z1 = c.b1 * x - c.a1 * y + self.z2;
        self.z2 = c.b2 * x - c.a2 * y;
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

/// 一整套预设在指定采样率与声道数下的滤波器组。
#[derive(Debug, Clone)]
struct FilterBank {
    preamp_linear: f64,
    coeffs: Vec<BiquadCoeffs>,
    /// 展平存储 `[channel * bands + band]`，避免音频回调里多层指针跳转。
    states: Vec<BiquadState>,
}

impl FilterBank {
    fn from_config(config: &EqConfig, sample_rate: f64, channels: usize) -> Option<Self> {
        let (preamp_db, bands): (f64, &[EqBand]) = match config.preset {
            EqPreset::Off => return None,
            EqPreset::MoondropOldFashionedMild | EqPreset::MoondropOldFashionedHarman => {
                (config.preset.preamp_db(), config.preset.bands())
            }
            EqPreset::Custom => {
                let profile = config.custom.as_ref()?;
                (profile.preamp_db, profile.bands.as_slice())
            }
        };
        if bands.is_empty() && preamp_db.abs() < 1e-6 {
            return None;
        }
        let coeffs: Vec<BiquadCoeffs> = bands
            .iter()
            .filter_map(|band| BiquadCoeffs::from_band(*band, sample_rate))
            .collect();
        let preamp_linear = 10.0_f64.powf(preamp_db / 20.0);
        let states = vec![BiquadState::default(); channels.max(1) * coeffs.len()];
        Some(Self {
            preamp_linear,
            coeffs,
            states,
        })
    }

    #[inline]
    fn process_channel(&mut self, sample: f64, channel: usize) -> f64 {
        let mut x = sample * self.preamp_linear;
        let band_count = self.coeffs.len();
        let offset = channel * band_count;
        for (idx, coeff) in self.coeffs.iter().enumerate() {
            x = self.states[offset + idx].process(x, coeff);
        }
        x
    }

    fn reset(&mut self) {
        for state in &mut self.states {
            state.reset();
        }
    }
}

/// 实时音频流 PEQ 处理器：按交错多声道样本流逐样处理，支持零爆音预设切换。
pub struct EqProcessor {
    channels: usize,
    sample_rate: f64,
    active: Option<FilterBank>,
    previous: Option<FilterBank>,
    crossfade_pos: usize,
    crossfade_len: usize,
    channel_idx: usize,
}

impl EqProcessor {
    pub fn new(sample_rate: u32, channels: u16, initial: &EqConfig) -> Self {
        let channels = usize::from(channels).max(1);
        let sample_rate = f64::from(sample_rate.max(1));
        // 30ms 交叉淡化窗口（按交错样本数计），切预设时完全消除咔哒声。
        let crossfade_len = ((sample_rate * 0.03) as usize * channels).max(channels);
        let active = FilterBank::from_config(initial, sample_rate, channels);
        Self {
            channels,
            sample_rate,
            active,
            previous: None,
            crossfade_pos: crossfade_len,
            crossfade_len,
            channel_idx: 0,
        }
    }

    /// 应用新的目标配置并开启平滑交叉淡化。
    pub fn apply_config(&mut self, config: &EqConfig) {
        self.previous = self.active.take();
        self.active = FilterBank::from_config(config, self.sample_rate, self.channels);
        self.crossfade_pos = 0;
    }

    /// 处理下一个交错采样。
    #[inline]
    pub fn process_sample(&mut self, sample: f32) -> f32 {
        let ch = self.channel_idx;
        self.channel_idx += 1;
        if self.channel_idx >= self.channels {
            self.channel_idx = 0;
        }

        let fading = self.crossfade_pos < self.crossfade_len;
        if !fading && self.active.is_none() {
            return sample;
        }

        let input = f64::from(sample);
        let curr = match self.active.as_mut() {
            Some(bank) => bank.process_channel(input, ch),
            None => input,
        };

        let out = if fading {
            let prev = match self.previous.as_mut() {
                Some(bank) => bank.process_channel(input, ch),
                None => input,
            };
            let t = self.crossfade_pos as f64 / self.crossfade_len as f64;
            self.crossfade_pos += 1;
            if self.crossfade_pos >= self.crossfade_len {
                self.previous = None;
            }
            prev * (1.0 - t) + curr * t
        } else {
            curr
        };

        if out.is_finite() {
            (out as f32).clamp(-1.0, 1.0)
        } else {
            sample
        }
    }

    /// seek 跳转后清零滤波器延时状态，避免上一位置的残余能量带入新位置。
    pub fn reset(&mut self) {
        if let Some(bank) = self.active.as_mut() {
            bank.reset();
        }
        self.previous = None;
        self.crossfade_pos = self.crossfade_len;
        self.channel_idx = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 用正弦波测出处理器在某频点的稳态增益（dB）。
    fn measure_gain_db(preset: EqPreset, freq_hz: f64, sample_rate: u32) -> f64 {
        let config = EqConfig {
            preset,
            custom: None,
        };
        let mut proc = EqProcessor::new(sample_rate, 1, &config);
        let total = sample_rate as usize; // 1 秒，前 0.5 秒让滤波器稳定
        let settle = total / 2;
        let mut in_sq = 0.0_f64;
        let mut out_sq = 0.0_f64;
        for n in 0..total {
            let x =
                (std::f64::consts::TAU * freq_hz * n as f64 / f64::from(sample_rate)).sin() * 0.25;
            let y = f64::from(proc.process_sample(x as f32));
            if n >= settle {
                in_sq += x * x;
                out_sq += y * y;
            }
        }
        10.0 * (out_sq / in_sq).log10()
    }

    #[test]
    fn off_preset_is_exact_passthrough() {
        let mut proc = EqProcessor::new(48_000, 2, &EqConfig::default());
        for &sample in &[0.0_f32, 0.25, -0.75, 0.99, -0.5] {
            assert_eq!(proc.process_sample(sample), sample);
        }
    }

    #[test]
    fn mild_preset_boosts_bass_and_4500hz_relative_to_1khz() {
        let g_40 = measure_gain_db(EqPreset::MoondropOldFashionedMild, 40.0, 48_000);
        let g_1k = measure_gain_db(EqPreset::MoondropOldFashionedMild, 1_000.0, 48_000);
        let g_4k5 = measure_gain_db(EqPreset::MoondropOldFashionedMild, 4_500.0, 48_000);

        // 1 kHz 接近 Preamp (-6 dB)
        assert!((g_1k - (-6.0)).abs() < 0.6, "1kHz gain = {g_1k:.2} dB");
        // 40 Hz 相对 1 kHz 明显抬升（约 +4.5 dB 低频搁架）
        assert!(
            g_40 - g_1k > 3.5 && g_40 - g_1k < 5.5,
            "40Hz rel = {:.2} dB",
            g_40 - g_1k
        );
        // 4.5 kHz 相对 1 kHz 明显抬升（约 +3.5 dB）
        assert!(
            g_4k5 - g_1k > 2.5 && g_4k5 - g_1k < 4.5,
            "4.5kHz rel = {:.2} dB",
            g_4k5 - g_1k
        );
    }

    #[test]
    fn harman_preset_matches_expected_curve_shape() {
        let g_35 = measure_gain_db(EqPreset::MoondropOldFashionedHarman, 35.0, 48_000);
        let g_1k = measure_gain_db(EqPreset::MoondropOldFashionedHarman, 1_000.0, 48_000);
        let g_3k = measure_gain_db(EqPreset::MoondropOldFashionedHarman, 3_050.0, 48_000);

        // 35 Hz 相对 1 kHz 有约 +13..+15 dB 极低频补偿（LSC 55Hz +9 & 105Hz +5.5）
        assert!(
            g_35 - g_1k > 11.0 && g_35 - g_1k < 16.0,
            "35Hz rel = {:.2} dB",
            g_35 - g_1k
        );
        // 3050 Hz 处有显著人声前凸压制
        assert!(g_3k < g_1k - 4.0, "3kHz = {g_3k:.2}, 1kHz = {g_1k:.2}");
    }

    #[test]
    fn stereo_channels_do_not_crosstalk() {
        let config = EqConfig {
            preset: EqPreset::MoondropOldFashionedMild,
            custom: None,
        };
        let mut proc = EqProcessor::new(48_000, 2, &config);
        for n in 0..2_000 {
            let left = (std::f64::consts::TAU * 80.0 * n as f64 / 48_000.0).sin() as f32 * 0.5;
            let _out_l = proc.process_sample(left);
            let out_r = proc.process_sample(0.0);
            assert_eq!(out_r, 0.0, "right channel leaked at frame {n}");
        }
    }

    #[test]
    fn switching_presets_mid_stream_stays_finite_and_bounded() {
        let mut proc = EqProcessor::new(48_000, 2, &EqConfig::default());
        let presets = [
            EqPreset::Off,
            EqPreset::MoondropOldFashionedMild,
            EqPreset::MoondropOldFashionedHarman,
            EqPreset::Off,
        ];
        for (stage, &preset) in presets.iter().enumerate() {
            proc.apply_config(&EqConfig {
                preset,
                custom: None,
            });
            for i in 0..4_000 {
                let sample = ((stage * 4_000 + i) as f32 * 0.02).sin() * 0.6;
                let out = proc.process_sample(sample);
                assert!(out.is_finite() && (-1.0..=1.0).contains(&out));
            }
        }
    }

    #[test]
    fn parse_autoeq_txt_parses_standard_equalizer_apo_file() {
        let sample = "\
# AutoEQ ParametricEQ
Preamp: -6.4 dB
Filter 1: ON LSC Fc 105 Hz Gain 5.5 dB Q 0.71
Filter 2: ON PK Fc 2500 Hz Gain -3.2 dB Q 2.40
Filter 3: OFF PK Fc 5000 Hz Gain 4.0 dB Q 1.00
Filter 4: ON HSC Fc 10000 Hz Gain 1.5 dB Q 0.71
";
        let profile = parse_autoeq_txt("HD600 Harman", sample).unwrap();
        assert_eq!(profile.name, "HD600 Harman");
        assert!((profile.preamp_db - (-6.4)).abs() < 1e-6);
        assert_eq!(profile.bands.len(), 3);
        assert_eq!(profile.bands[0].kind, FilterKind::LowShelf);
        assert_eq!(profile.bands[1].kind, FilterKind::Peaking);
        assert_eq!(profile.bands[2].kind, FilterKind::HighShelf);
    }

    #[test]
    fn serde_unknown_preset_falls_back_to_off() {
        let parsed: EqPreset = serde_json::from_str("\"unknown_future_preset\"").unwrap();
        assert_eq!(parsed, EqPreset::Off);
        let mild: EqPreset = serde_json::from_str("\"moondrop_old_fashioned_mild\"").unwrap();
        assert_eq!(mild, EqPreset::MoondropOldFashionedMild);
        let harman: EqPreset = serde_json::from_str("\"moondrop_old_fashioned_harman\"").unwrap();
        assert_eq!(harman, EqPreset::MoondropOldFashionedHarman);
        let custom: EqPreset = serde_json::from_str("\"custom\"").unwrap();
        assert_eq!(custom, EqPreset::Custom);
    }
}
