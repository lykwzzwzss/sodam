//! 歌词加载与播放页状态。
//!
//! 歌词在后台线程读取（内嵌标签 / 侧车 .lrc），回 UI 线程后整体替换。
//! 播放位置由心跳每 200ms 推进一次，这里只负责算当前行并把列表滚到居中。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::{AppContext, Context};

use crate::app::Root;
use crate::ui::motion;
use sodam_core::lyrics::Lyrics;
use sodam_core::models::TrackItem;

impl Root {
    /// 为正在播放的曲目加载歌词。没有歌词时清空，播放页显示空态。
    pub(crate) fn request_lyrics(
        &mut self,
        track: &TrackItem,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let seq = self.lyrics.seq.wrapping_add(1);
        self.lyrics.seq = seq;
        self.lyrics.data = None;
        self.lyrics.layout = None;
        self.lyrics.for_track = Some(track.id.clone());
        self.lyrics.active = None;
        self.lyrics.prev_active = None;
        self.lyrics.switch_at = None;
        self.lyrics.scroll_line = None;
        self.lyrics.scroll_stagger = None;
        self.lyrics.hold_until = None;
        // 切新歌时立即回到歌词顶部并取消旧歌残留的平滑滚动动画。
        self.lyrics
            .scroll
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        self.motion.scroll_anims.remove("lyrics-scroll");
        let track_id = track.id.clone();
        let loaded = cx.background_spawn(async move { sodam_core::lyrics::load(&path) });
        cx.spawn(async move |this, cx| {
            let lyrics = loaded.await;
            let _ = this.update(cx, |root, cx| {
                if root.lyrics.seq != seq
                    || root.lyrics.for_track.as_deref() != Some(track_id.as_str())
                {
                    return;
                }
                root.lyrics.data = lyrics.map(Arc::new);
                root.lyrics.layout = None;
                root.lyrics.active = None;
                root.lyrics.prev_active = None;
                root.lyrics.switch_at = None;
                root.lyrics.scroll_line = None;
                root.sync_lyrics_position(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// 按当前位置更新高亮行（不触发 `cx.notify()`），供 `render()` 调用。
    /// 返回是否发生了高亮行切换。
    pub(crate) fn update_lyrics_position(&mut self) -> bool {
        let Some(lyrics) = self.lyrics.data.as_ref() else {
            self.lyrics.active = None;
            return false;
        };
        let raw_ms = (self.display_position_seconds().max(0.0) * 1000.0).round() as u64;
        #[cfg(debug_assertions)]
        let position_ms = apply_lyrics_offset(raw_ms, self.lyrics.debug_offset_ms);
        #[cfg(not(debug_assertions))]
        let position_ms = raw_ms.saturating_sub(WORD_AUDIO_LATENCY_MS);
        let active = active_line_with_lead(lyrics, position_ms);
        if active == self.lyrics.active {
            return false;
        }
        self.lyrics.prev_growth = self.lyrics.switch_at.map_or(1.0, |at| {
            motion::ease_in_out_cubic(motion::progress(at, motion::duration::LYRIC))
        });
        self.lyrics.prev_active = self.lyrics.active;
        self.lyrics.active = active;
        self.lyrics.anim_seq = self.lyrics.anim_seq.wrapping_add(1);
        self.lyrics.switch_at = Some(std::time::Instant::now());
        // 换行后重新锚定；用户手动翻歌词的暂停时间仍然有效。
        self.lyrics.scroll_line = None;
        true
    }

    /// 按当前位置更新高亮行。滚动居中由渲染帧里的 `tick_lyrics_center` 做，
    /// 这里只改状态，避免在心跳线程里直接跳滚动位置。
    pub(crate) fn sync_lyrics_position(&mut self, cx: &mut Context<Self>) {
        if self.update_lyrics_position() {
            cx.notify();
        }
    }

    /// 点击播放栏封面：展开大封面 + 歌词。
    pub(crate) fn open_player_view(&mut self, cx: &mut Context<Self>) {
        if self.player_view_open {
            return;
        }
        self.player_view_open = true;
        // 播放页是全屏内容，队列侧板让位。
        self.close_queue(cx);
        self.lyrics.active = None;
        self.lyrics.prev_active = None;
        self.lyrics.switch_at = None;
        self.lyrics.scroll_line = None;
        self.lyrics.scroll_stagger = None;
        self.lyrics.hold_until = None;
        // 切新歌时立即回到歌词顶部并取消旧歌残留的平滑滚动动画。
        self.lyrics
            .scroll
            .set_offset(gpui::point(gpui::px(0.0), gpui::px(0.0)));
        self.motion.scroll_anims.remove("lyrics-scroll");
        self.sync_lyrics_position(cx);
        cx.notify();
    }

    /// 返回普通页面。
    pub(crate) fn close_player_view(&mut self, cx: &mut Context<Self>) {
        if !self.player_view_open {
            return;
        }
        self.player_view_open = false;
        self.lyrics.scroll_line = None;
        cx.notify();
    }
}

/// 当前行开始染色后，用行时长的这个比例把整行染完；留一点余量，
/// 避免下一行开口时上一行还在慢慢爬。
const WIPE_PORTION: f32 = 0.92;

#[derive(Clone)]
pub(crate) struct LyricToken {
    pub(crate) text: String,
    pub(crate) weight: f32,
}

pub(crate) fn lyric_tokens(text: &str) -> Vec<LyricToken> {
    let mut tokens: Vec<String> = Vec::new();
    let mut word = String::new();
    for ch in text.chars() {
        if ch.is_whitespace() {
            // 空格归到它前面的那个词。注意必须先结束当前 word：否则
            // `What's the trick? I wish I knew` 里的空格会全部粘到 `?` 后面，
            // 表现为「句子中间空一大块、后面的单词挤在一起」。
            if !word.is_empty() {
                word.push(ch);
                tokens.push(std::mem::take(&mut word));
            } else if let Some(last) = tokens.last_mut() {
                last.push(ch);
            }
        } else if ch.is_ascii_alphanumeric() || ch == '\'' || ch == '’' || ch == '-' {
            word.push(ch);
        } else {
            if !word.is_empty() {
                tokens.push(std::mem::take(&mut word));
            }
            tokens.push(ch.to_string());
        }
    }
    if !word.is_empty() {
        tokens.push(word);
    }

    tokens
        .into_iter()
        .map(|text| {
            let weight = text.chars().filter(|ch| !ch.is_whitespace()).count().max(1) as f32;
            LyricToken { text, weight }
        })
        .collect()
}

/// 逐字/行级歌词的音频输出缓冲延迟补偿（毫秒）。
/// 音频快照已带采集时刻补偿且逐字点亮采用快起缓收曲线，实测 `0ms` 即贴合听感。
#[cfg(any(not(debug_assertions), test))]
pub(crate) const WORD_AUDIO_LATENCY_MS: u64 = 0;

/// 换行滚动/放大提前量（毫秒）：与 260ms 缩放及 k=95 滚动弹簧配对，让新行在首字开口前
/// 基本滑入居中并放大到位；逐字点亮仍严格按真实 `position_ms` 推进，避免首字被切行动画吃掉。
const LINE_SWITCH_LEAD_MS: u64 = 250;
/// 两行紧挨（间隙 < 120ms）时的保守提前量，防止过早抢断上一行尾字。
const LINE_SWITCH_LEAD_TIGHT_MS: u64 = 180;

fn active_line_with_lead(lyrics: &Lyrics, position_ms: u64) -> Option<usize> {
    let cur = lyrics.active_index(position_ms);
    let next_idx = cur.map_or(0, |i| i + 1);
    if let Some(next) = lyrics.lines.get(next_idx) {
        if let Some(next_at) = next.at_ms {
            let cur_line = cur.and_then(|i| lyrics.lines.get(i));
            let cur_at = cur_line.and_then(|l| l.at_ms).unwrap_or(0);
            let cur_end = cur_line.and_then(|l| {
                l.end_ms
                    .or_else(|| l.words.as_deref().and_then(|w| w.last().map(|x| x.end_ms)))
            });
            let lead = match cur_end {
                Some(end) if next_at.saturating_sub(end) < 120 => LINE_SWITCH_LEAD_TIGHT_MS,
                _ => LINE_SWITCH_LEAD_MS,
            };
            if next_at > position_ms
                && next_at.saturating_sub(position_ms) <= lead
                && (cur.is_none() || next_at.saturating_sub(cur_at) > 300)
            {
                return Some(next_idx);
            }
        }
    }
    cur
}

/// 应用歌词延迟补偿：正值表示「高亮延后」（等声音出来再变色），负值表示「高亮提前」。
#[cfg(debug_assertions)]
pub(crate) fn apply_lyrics_offset(position_ms: u64, offset_ms: i64) -> u64 {
    if offset_ms >= 0 {
        position_ms.saturating_sub(offset_ms as u64)
    } else {
        position_ms.saturating_add(offset_ms.unsigned_abs())
    }
}

/// 单个字/词在已补偿的 `position_ms` 下的线性扫光进度（0.0..=1.0）。
pub(crate) fn word_span_linear(start_ms: u64, end_ms: u64, position_ms: u64) -> f32 {
    if position_ms <= start_ms {
        return 0.0;
    }
    if position_ms >= end_ms {
        return 1.0;
    }
    let span = end_ms.saturating_sub(start_ms).max(1) as f32;
    (position_ms.saturating_sub(start_ms) as f32 / span).clamp(0.0, 1.0)
}

/// 单个字/词在已补偿的 `position_ms` 下的快起缓收点亮进度（0.0..=1.0）。
///
/// 采用二次 ease-out（`1 - (1 - t)^2`）：人声一开口字就迅速亮起，避免慢起曲线
/// 带来的「字总比声音慢半拍」观感，同时长音尾部依然柔和收满。
pub(crate) fn word_span_progress(start_ms: u64, end_ms: u64, position_ms: u64) -> f32 {
    let raw = word_span_linear(start_ms, end_ms, position_ms);
    let inv = 1.0 - raw;
    1.0 - inv * inv
}

/// 当前行唱到哪了：0.0 开始、1.0 唱完。
///
/// 若该行包含逐字时间轴（`.ttml`），按真实字起止时间与字符权重精确推进，
/// 停顿时平滑保持、拖长音自然减速、句尾准确收束；否则退回普通行级 LRC 匀速扫色。
pub(crate) fn line_progress(lyrics: &Lyrics, index: usize, position_ms: u64) -> f32 {
    let Some(line) = lyrics.lines.get(index) else {
        return 0.0;
    };
    if let Some(words) = line.words.as_deref() {
        if !words.is_empty() {
            let weights: Vec<f32> = words
                .iter()
                .map(|w| w.text.chars().count().max(1) as f32)
                .collect();
            let total: f32 = weights.iter().sum::<f32>().max(1.0);
            if position_ms <= words[0].start_ms {
                return 0.0;
            }
            let mut acc = 0.0;
            for (word, weight) in words.iter().zip(weights.iter()) {
                if position_ms < word.start_ms {
                    return (acc / total).clamp(0.0, 1.0);
                }
                if position_ms < word.end_ms {
                    let span = word.end_ms.saturating_sub(word.start_ms).max(1) as f32;
                    let frac =
                        (position_ms.saturating_sub(word.start_ms) as f32 / span).clamp(0.0, 1.0);
                    return ((acc + weight * frac) / total).clamp(0.0, 1.0);
                }
                acc += *weight;
            }
            return 1.0;
        }
    }
    let Some(start) = line.at_ms else {
        return 0.0;
    };
    let end = line
        .end_ms
        .or_else(|| lyrics.lines.get(index + 1).and_then(|next| next.at_ms))
        .unwrap_or(start.saturating_add(4_000));
    let span = end.saturating_sub(start).max(1) as f32;
    let elapsed = position_ms.saturating_sub(start) as f32;
    (elapsed / (span * WIPE_PORTION)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::{line_progress, lyric_tokens};

    #[test]
    fn spaces_stay_with_the_preceding_word() {
        // 之前空格会全部粘到 `?` 后面：中间的空白越来越大，后面的单词挤在一起。
        let tokens = lyric_tokens("What's the trick? I wish I knew");
        let text: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
        assert_eq!(
            text,
            vec!["What's ", "the ", "trick", "? ", "I ", "wish ", "I ", "knew"]
        );
    }

    #[test]
    fn tokens_split_chinese_per_character_and_latin_per_word() {
        let tokens = lyric_tokens("一点归鸿 (DJ版)");
        let text: Vec<&str> = tokens.iter().map(|token| token.text.as_str()).collect();
        assert_eq!(text, vec!["一", "点", "归", "鸿 ", "(", "DJ", "版", ")"]);
    }

    #[test]
    fn progress_clamps_to_the_line_span() {
        let lyrics =
            sodam_core::lyrics::parse("[00:01.00]第一句\n[00:03.00]第二句\n").expect("歌词");
        assert_eq!(line_progress(&lyrics, 0, 500), 0.0);
        assert!(line_progress(&lyrics, 0, 2_000) > 0.4);
        assert_eq!(line_progress(&lyrics, 0, 9_000), 1.0);
    }

    #[test]
    fn word_timed_progress_holds_in_pauses_and_ends_precisely() {
        let xml = r#"<tt><body><div>
          <p begin="00:01.000" end="00:05.000">
            <span begin="00:01.000" end="00:02.000">你</span>
            <span begin="00:03.000" end="00:05.000">好</span>
          </p>
        </div></body></tt>"#;
        let lyrics = sodam_core::lyrics::parse_ttml(xml).expect("TTML");
        assert_eq!(line_progress(&lyrics, 0, 900), 0.0);
        assert!((line_progress(&lyrics, 0, 1500) - 0.25).abs() < 0.01);
        // 2.0s–3.0s 停顿期间保持在 0.50，不偷跑。
        assert!((line_progress(&lyrics, 0, 2500) - 0.50).abs() < 0.01);
        assert!((line_progress(&lyrics, 0, 4000) - 0.75).abs() < 0.01);
        assert_eq!(line_progress(&lyrics, 0, 5000), 1.0);
    }

    #[test]
    fn word_span_applies_audio_latency_compensation() {
        let p = |ms: u64| ms.saturating_sub(super::WORD_AUDIO_LATENCY_MS);
        assert_eq!(super::word_span_linear(1000, 2000, p(995)), 0.0);
        assert!((super::word_span_linear(1000, 2000, p(1010)) - 0.01).abs() < 0.001);
        assert_eq!(super::word_span_linear(1000, 2000, p(2000)), 1.0);
        let smooth = super::word_span_progress(1000, 2000, p(1500));
        // ease-out quad at t = 0.5 -> 1 - 0.5^2 = 0.75
        assert!((smooth - 0.75).abs() < 0.001);
    }

    #[test]
    fn active_line_pre_rolls_before_next_line_starts() {
        let lyrics =
            sodam_core::lyrics::parse("[00:01.00]第一句\n[00:04.00]第二句\n").expect("歌词");
        assert_eq!(super::active_line_with_lead(&lyrics, 700), None);
        assert_eq!(super::active_line_with_lead(&lyrics, 760), Some(0));
        assert_eq!(super::active_line_with_lead(&lyrics, 3700), Some(0));
        assert_eq!(super::active_line_with_lead(&lyrics, 3760), Some(1));

        // 紧挨行（gap < 120ms）自动收敛到 180ms 保护上一行尾字。
        let tight_xml = r#"<tt><body><div>
          <p begin="00:01.000" end="00:03.950"><span begin="00:01.000" end="00:03.950">一</span></p>
          <p begin="00:04.000" end="00:06.000"><span begin="00:04.000" end="00:06.000">二</span></p>
        </div></body></tt>"#;
        let tight = sodam_core::lyrics::parse_ttml(tight_xml).expect("TTML");
        assert_eq!(super::active_line_with_lead(&tight, 3760), Some(0));
        assert_eq!(super::active_line_with_lead(&tight, 3830), Some(1));
    }
}
