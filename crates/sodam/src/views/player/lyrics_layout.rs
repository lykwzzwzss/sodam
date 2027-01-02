//! 歌词排版缓存：平衡式动态规划断句、动态行高与累计偏移。

use std::ops::Range;

use gpui::{px, Window};
use sodam_core::lyrics::Lyrics;

use crate::app::{lyric_tokens, LyricToken, Root};
use crate::ui::theme;

use super::{LyricTypography, LYRIC_BLOCK_GAP, LYRIC_ROW_PAD};

pub(super) struct LyricTextLine {
    pub(super) text: gpui::SharedString,
    pub(super) width: f32,
    pub(super) tokens: Vec<LyricToken>,
    /// 与 `tokens` 一一对应的真实 `(start_ms, end_ms)`（仅逐字 `.ttml` 行提供）。
    pub(super) token_times: Option<Vec<(u64, u64)>>,
    /// 与 `tokens` 一一对应的累计前缀整形像素宽度（仅逐字 `.ttml` 行提供，消除宽窄字母错位）。
    pub(super) token_ends: Option<Vec<f32>>,
}

/// 一行歌词的预计算排版。
pub(super) struct LyricsRow {
    /// 主歌词按平衡断句拆成若干行，保留整行整形宽度用于扫色。
    pub(super) english: Vec<LyricTextLine>,
    /// 译文按面板宽度拆行；没有译文时是空串占位（高度仍然保留）。
    pub(super) translation: Vec<String>,
    /// 整行高度（含上下内边距）。
    pub(super) height: f32,
    /// 英文文本块高度。
    pub(super) english_h: f32,
    /// 译文块高度；没有译文时为 0。
    pub(super) translation_h: f32,
    /// 行首相对歌词内容顶部的累计偏移。
    pub(super) offset: f32,
}

/// 整首歌的歌词排版缓存。滚动锚点、行高、断句都从这里读。
pub(crate) struct LyricsLayout {
    key: (u64, u32, u16, u16),
    pub(super) rows: Vec<LyricsRow>,
    pub(super) has_translation: bool,
}

impl LyricsLayout {
    fn build(
        lyrics: &Lyrics,
        width: f32,
        typo: LyricTypography,
        window: &Window,
        key: (u64, u32, u16, u16),
    ) -> Self {
        let available = (width - theme::space::SM * 2.0).max(120.0);
        let has_translation = lyrics.lines.iter().any(|line| {
            line.translation
                .as_deref()
                .is_some_and(|translation| !translation.trim().is_empty())
        });
        let style = window.text_style();
        let system = window.text_system();
        let measure = |text: &str, size: f32, weight: gpui::FontWeight| -> f32 {
            let mut run = style.to_run(text.len());
            run.font.weight = weight;
            f32::from(system.layout_line(text, px(size), &[run], None).width)
        };

        let active_size = typo.active_size();
        let active_weight = typo.weight();
        let trans_size = typo.translation_size();
        let english_line_h = typo.english_line_h();
        let trans_line_h = typo.translation_line_h();

        let mut rows = Vec::with_capacity(lyrics.lines.len());
        let mut offset = 0.0;
        for line in &lyrics.lines {
            let word_chars: Option<Vec<(u64, u64)>> = line.words.as_deref().and_then(|words| {
                let mut out = Vec::new();
                for w in words {
                    let non_ws = w.text.chars().filter(|ch| !ch.is_whitespace()).count();
                    for _ in 0..non_ws {
                        out.push((w.start_ms, w.end_ms));
                    }
                }
                (!out.is_empty()).then_some(out)
            });
            let mut word_cursor = 0usize;

            let english_tokens = split_overlong(lyric_tokens(&line.text), available, |text| {
                measure(text, active_size, active_weight)
            });
            let english_ranges = wrap_tokens(&english_tokens, available, &|text| {
                measure(text, active_size, active_weight)
            });
            let english: Vec<_> = english_ranges
                .into_iter()
                .map(|range| {
                    let tokens = english_tokens[range].to_vec();
                    let text: String = tokens.iter().map(|token| token.text.as_str()).collect();
                    let line_width = measure(&text, active_size, active_weight);
                    let (token_times, token_ends) = if let Some(ref wc) = word_chars {
                        let mut times = Vec::with_capacity(tokens.len());
                        let mut ends = Vec::with_capacity(tokens.len());
                        let mut byte_end = 0usize;
                        for token in &tokens {
                            let n_chars =
                                token.text.chars().filter(|ch| !ch.is_whitespace()).count();
                            let span = if n_chars > 0 && word_cursor < wc.len() {
                                let start_idx = word_cursor;
                                let end_idx = (word_cursor + n_chars).min(wc.len());
                                word_cursor = end_idx;
                                (wc[start_idx].0, wc[end_idx - 1].1)
                            } else if word_cursor > 0 && word_cursor <= wc.len() {
                                let prev = wc[word_cursor - 1];
                                (prev.1, prev.1)
                            } else {
                                (wc[0].0, wc[0].0)
                            };
                            times.push(span);
                            byte_end += token.text.len();
                            ends.push(measure(&text[..byte_end], active_size, active_weight));
                        }
                        (Some(times), Some(ends))
                    } else {
                        (None, None)
                    };
                    LyricTextLine {
                        width: line_width,
                        text: text.into(),
                        tokens,
                        token_times,
                        token_ends,
                    }
                })
                .collect();

            let translation: Vec<String> = if has_translation {
                let raw = line.translation.clone().unwrap_or_default();
                let tokens = split_overlong(lyric_tokens(&raw), available, |text| {
                    measure(text, trans_size, gpui::FontWeight::NORMAL)
                });
                wrap_tokens(&tokens, available, &|text| {
                    measure(text, trans_size, gpui::FontWeight::NORMAL)
                })
                .into_iter()
                .map(|range| {
                    tokens[range]
                        .iter()
                        .map(|token| token.text.as_str())
                        .collect()
                })
                .collect()
            } else {
                Vec::new()
            };

            let english_h = english.len().max(1) as f32 * english_line_h;
            let translation_h = if has_translation {
                translation.len().max(1) as f32 * trans_line_h
            } else {
                0.0
            };
            let height = LYRIC_ROW_PAD * 2.0
                + english_h
                + if has_translation {
                    LYRIC_BLOCK_GAP + translation_h
                } else {
                    0.0
                };
            rows.push(LyricsRow {
                english,
                translation,
                height,
                english_h,
                translation_h,
                offset,
            });
            offset += height;
        }

        Self {
            key,
            rows,
            has_translation,
        }
    }

    /// 当前英文文本块中心相对歌词内容顶部的偏移。
    pub(crate) fn anchor_offset(&self, index: usize) -> Option<f32> {
        self.rows
            .get(index)
            .map(|row| row.offset + LYRIC_ROW_PAD + row.english_h * 0.5)
    }
}

/// 歌词或面板宽度/字体设置变化时重建排版；同一份配置只算一次。
pub(super) fn ensure_lyrics_layout(
    root: &mut Root,
    lyrics: &Lyrics,
    seq: u64,
    width: f32,
    typo: LyricTypography,
    window: &Window,
) {
    let key = (seq, (width * 2.0).round() as u32, typo.size, typo.weight);
    if root
        .lyrics
        .layout
        .as_ref()
        .is_some_and(|layout| layout.key == key)
    {
        return;
    }
    root.lyrics.layout = Some(LyricsLayout::build(lyrics, width, typo, window, key));
}

/// 一行歌词的平衡式断句：先测量每个 token，再在合法单词边界上做动态规划。
///
/// 两端都慢的平衡不是目标而是手段：两行宽度尽量接近，同时在逗号/连词等
/// 自然停顿处断句；只有实在放不下才增加行数。
fn wrap_tokens(
    tokens: &[LyricToken],
    max_width: f32,
    measure: &dyn Fn(&str) -> f32,
) -> Vec<Range<usize>> {
    let count = tokens.len();
    if count == 0 {
        return std::iter::once(0..0).collect();
    }
    let widths: Vec<f32> = tokens
        .iter()
        .map(|token| measure(token.text.as_str()))
        .collect();
    let total: f32 = widths.iter().sum();
    if total <= max_width {
        return std::iter::once(0..count).collect();
    }

    // 贪心得到最少行数；行数定了再平衡每一行的宽度，避免把一句拆成很多碎行。
    let mut line_count = 1usize;
    let mut line_width = 0.0;
    for width in &widths {
        if line_width > 0.0 && line_width + width > max_width {
            line_count += 1;
            line_width = 0.0;
        }
        line_width += width;
    }

    let mut prefix = vec![0.0f32; count + 1];
    for (index, width) in widths.iter().enumerate() {
        prefix[index + 1] = prefix[index] + width;
    }
    let target = total / line_count as f32;
    let mut cost = vec![vec![f32::INFINITY; count + 1]; line_count + 1];
    let mut previous = vec![vec![usize::MAX; count + 1]; line_count + 1];
    cost[0][0] = 0.0;
    for line in 1..=line_count {
        for end in line..=count {
            for start in (line - 1)..end {
                if !cost[line - 1][start].is_finite() {
                    continue;
                }
                let width = prefix[end] - prefix[start];
                let overflow = (width - max_width).max(0.0);
                // 平衡项占主导；溢出只作为兜底，正常断句不会触发。
                let mut score = ((width - target) / max_width).powi(2) * 6.0;
                score += overflow * 1000.0;
                if start > 0 {
                    score += break_penalty(tokens, start);
                }
                if line == line_count && end == count && count > 1 {
                    let ratio = width / target.max(1.0);
                    if ratio < 0.55 {
                        score += (0.55 - ratio) * 10.0;
                    }
                }
                let next = cost[line - 1][start] + score;
                if next < cost[line][end] {
                    cost[line][end] = next;
                    previous[line][end] = start;
                }
            }
        }
    }

    if !cost[line_count][count].is_finite() {
        return greedy_ranges(&widths, max_width);
    }

    let mut ranges = Vec::with_capacity(line_count);
    let mut end = count;
    for line in (1..=line_count).rev() {
        let start = previous[line][end];
        if start == usize::MAX {
            return greedy_ranges(&widths, max_width);
        }
        ranges.push(start..end);
        end = start;
    }
    ranges.reverse();
    ranges
}

/// 单个 token 比整行还宽（长 URL、没有空格的超长单词）时，按 Unicode 字符拆开。
fn split_overlong(
    tokens: Vec<LyricToken>,
    max_width: f32,
    measure: impl Fn(&str) -> f32,
) -> Vec<LyricToken> {
    let mut out = Vec::with_capacity(tokens.len());
    for token in tokens {
        if measure(token.text.as_str()) <= max_width {
            out.push(token);
            continue;
        }
        for ch in token.text.chars() {
            out.push(LyricToken {
                text: ch.to_string(),
                weight: 1.0,
            });
        }
    }
    out
}

fn greedy_ranges(widths: &[f32], max_width: f32) -> Vec<Range<usize>> {
    let mut ranges = Vec::new();
    let mut start = 0usize;
    let mut width = 0.0;
    for (index, token_width) in widths.iter().enumerate() {
        if width > 0.0 && width + token_width > max_width {
            ranges.push(start..index);
            start = index;
            width = 0.0;
        }
        width += token_width;
    }
    ranges.push(start..widths.len());
    ranges
}

/// 断句位置的语感代价：逗号后最好断，冠词/介词后最差。
fn break_penalty(tokens: &[LyricToken], next: usize) -> f32 {
    let previous = tokens[next - 1].text.trim_end();
    let following = tokens[next].text.trim_start();
    let mut penalty = 0.15;
    if previous.ends_with(|ch: char| {
        matches!(
            ch,
            ',' | ';' | ':' | '!' | '?' | '，' | '；' | '：' | '！' | '？' | '—' | '–'
        )
    }) {
        // 标点后的停顿最自然，给一点负代价主动吸引断点。
        penalty = -0.3;
    }
    if following.starts_with(|ch: char| {
        matches!(
            ch,
            ',' | '.'
                | ';'
                | ':'
                | '!'
                | '?'
                | ')'
                | ']'
                | '}'
                | '，'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '、'
        )
    }) {
        penalty += 4.0;
    }
    let word = previous
        .trim_matches(|ch: char| !ch.is_alphanumeric() && ch != '\'' && ch != '’')
        .to_lowercase();
    if matches!(
        word.as_str(),
        "the"
            | "a"
            | "an"
            | "of"
            | "in"
            | "on"
            | "at"
            | "to"
            | "with"
            | "and"
            | "but"
            | "or"
            | "for"
            | "from"
            | "by"
            | "as"
            | "my"
            | "your"
            | "his"
            | "her"
            | "their"
            | "our"
            | "that"
            | "when"
            | "while"
            | "if"
            | "until"
            | "because"
    ) {
        penalty += 1.2;
    }
    penalty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mono(text: &str) -> f32 {
        text.chars().count() as f32 * 10.0
    }

    #[test]
    fn wrap_balances_two_lines_at_word_boundaries() {
        let tokens = lyric_tokens("I kept the windows open until the morning came");
        let ranges = wrap_tokens(&tokens, 240.0, &mono);
        assert_eq!(ranges.len(), 2, "两行足够时不要拆成三行");
        for range in &ranges {
            let width: f32 = tokens[range.clone()].iter().map(|t| mono(&t.text)).sum();
            assert!(width <= 240.0, "断行后不能溢出");
        }
        let first: String = tokens[ranges[0].clone()]
            .iter()
            .map(|token| token.text.as_str())
            .collect();
        let second: String = tokens[ranges[1].clone()]
            .iter()
            .map(|token| token.text.as_str())
            .collect();
        assert!(first.contains("windows"));
        assert!(second.trim_end().ends_with("came"));
        // 两行不能一边倒：短行至少占长行的一半。
        let first_w: f32 = tokens[ranges[0].clone()]
            .iter()
            .map(|t| mono(&t.text))
            .sum();
        let second_w: f32 = tokens[ranges[1].clone()]
            .iter()
            .map(|t| mono(&t.text))
            .sum();
        assert!(first_w.min(second_w) / first_w.max(second_w) > 0.5);
    }

    #[test]
    fn short_line_stays_single() {
        let tokens = lyric_tokens("Hold on");
        assert_eq!(wrap_tokens(&tokens, 240.0, &mono), vec![0..tokens.len()]);
    }
}
