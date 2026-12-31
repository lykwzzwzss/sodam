//! 歌词：优先读同名 `.ttml`（逐字），其次内嵌歌词，最后同名 `.lrc` 侧车文件。
//!
//! 支持 TTML 逐字时间轴（`<p>` / `<span>` / 翻译）、LRC 时间轴（`[mm:ss.xx]`、一行多个时间戳、翻译行）与纯文本歌词。
//! 解析只做文本处理，不依赖 UI；同步显示、高亮与点击跳转由应用层负责。

use std::path::Path;

use lofty::file::TaggedFileExt;
use lofty::tag::ItemKey;

/// 逐字歌词中的一个字或词。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricWord {
    /// 开始时间（毫秒）。
    pub start_ms: u64,
    /// 结束时间（毫秒）。
    pub end_ms: u64,
    /// 词文本（含紧随其后的空格）。
    pub text: String,
}

/// 一行歌词。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricLine {
    /// 毫秒时间戳；纯文本歌词为 `None`。
    pub at_ms: Option<u64>,
    /// 行结束时间戳（毫秒）；TTML 会提供，普通 LRC 为 `None`。
    pub end_ms: Option<u64>,
    /// 原文。
    pub text: String,
    /// 翻译（同一时间戳的第二行）。
    pub translation: Option<String>,
    /// 逐字时间轴（TTML 等增强格式提供）。
    pub words: Option<Vec<LyricWord>>,
}

/// 一份歌词。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lyrics {
    /// 按时间排序的行；纯文本时保持文件顺序。
    pub lines: Vec<LyricLine>,
    /// 是否有可用的时间轴。
    pub synced: bool,
}

impl Lyrics {
    /// 当前播放位置对应的歌词行下标。
    ///
    /// 二分找「最后一个时间戳 <= position」的行；早于第一行时返回 `None`。
    pub fn active_index(&self, position_ms: u64) -> Option<usize> {
        if !self.synced || self.lines.is_empty() {
            return None;
        }
        let mut low = 0usize;
        let mut high = self.lines.len();
        while low < high {
            let mid = (low + high) / 2;
            match self.lines[mid].at_ms {
                Some(at) if at <= position_ms => low = mid + 1,
                _ => high = mid,
            }
        }
        if low > 0 {
            Some(low - 1)
        } else {
            None
        }
    }
}

/// 读取歌词：同名 `.ttml`（逐字）优先，其次内嵌歌词，最后同名 `.lrc`。
pub fn load(path: &Path) -> Option<Lyrics> {
    let ttml_sidecar = path.with_extension("ttml");
    if let Ok(xml) = std::fs::read_to_string(ttml_sidecar) {
        if let Some(lyrics) = parse_ttml(&xml) {
            return Some(lyrics);
        }
    }
    if let Some(text) = embedded_lyrics(path) {
        if let Some(lyrics) = parse(&text) {
            return Some(lyrics);
        }
    }
    let sidecar = path.with_extension("lrc");
    let text = std::fs::read_to_string(sidecar).ok()?;
    parse(&text)
}

/// 解析 Apple Music / AMLL 风格的 `.ttml` 逐字歌词。
pub fn parse_ttml(xml: &str) -> Option<Lyrics> {
    let xml = xml.trim_start_matches('\u{feff}');
    let mut lines: Vec<LyricLine> = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_start) = xml[cursor..].find("<p") {
        let p_start = cursor + rel_start;
        // 确认标签名是 `<p>` 或 `<p ...>`，避免匹配到 `<param>` 等。
        let next_ch = xml[p_start + 2..].chars().next();
        if !matches!(next_ch, Some('>' | ' ' | '\t' | '\r' | '\n' | '/')) {
            cursor = p_start + 2;
            continue;
        }
        let Some(rel_tag_end) = xml[p_start..].find('>') else {
            break;
        };
        let tag_end = p_start + rel_tag_end;
        let open_tag = &xml[p_start..=tag_end];
        if open_tag.ends_with("/>") {
            cursor = tag_end + 1;
            continue;
        }
        let p_begin = xml_attr(open_tag, "begin").and_then(parse_ttml_time);
        let p_end = xml_attr(open_tag, "end").and_then(parse_ttml_time);

        let body_start = tag_end + 1;
        let Some(rel_close) = xml[body_start..].find("</p>") else {
            break;
        };
        let body_end = body_start + rel_close;
        let inner = &xml[body_start..body_end];
        cursor = body_end + 4;

        let mut words: Vec<LyricWord> = Vec::new();
        let mut translation: Option<String> = None;
        let mut fallback_text = String::new();
        let mut sc = 0usize;

        while let Some(sp_rel) = inner[sc..].find("<span") {
            let sp_start = sc + sp_rel;
            let between = &inner[sc..sp_start];
            if words.is_empty() {
                fallback_text.push_str(&unescape_xml(between));
            }
            let Some(sp_tag_rel_end) = inner[sp_start..].find('>') else {
                break;
            };
            let sp_tag_end = sp_start + sp_tag_rel_end;
            let sp_open = &inner[sp_start..=sp_tag_end];
            let sp_body_start = sp_tag_end + 1;
            let Some(sp_close_rel) = inner[sp_body_start..].find("</span>") else {
                break;
            };
            let sp_body_end = sp_body_start + sp_close_rel;
            let sp_text = unescape_xml(inner[sp_body_start..sp_body_end].trim());
            sc = sp_body_end + 7;

            if sp_text.is_empty() {
                continue;
            }
            let role = xml_attr(sp_open, "ttm:role").or_else(|| xml_attr(sp_open, "role"));
            if role == Some("x-translation") {
                if translation.is_none() {
                    translation = Some(sp_text);
                }
                continue;
            }
            if !words.is_empty()
                && between.contains(' ')
                && !words.last().is_some_and(|w| w.text.ends_with(' '))
            {
                let prev_is_latin = words
                    .last()
                    .and_then(|w| w.text.chars().last())
                    .is_some_and(|ch| ch.is_ascii());
                let next_is_latin = sp_text.chars().next().is_some_and(|ch| ch.is_ascii());
                if prev_is_latin && next_is_latin {
                    if let Some(last) = words.last_mut() {
                        last.text.push(' ');
                    }
                }
            }
            let ws = xml_attr(sp_open, "begin").and_then(parse_ttml_time);
            let we = xml_attr(sp_open, "end").and_then(parse_ttml_time);
            if let (Some(start_ms), Some(end_ms)) = (ws, we) {
                words.push(LyricWord {
                    start_ms,
                    end_ms: end_ms.max(start_ms),
                    text: sp_text,
                });
            } else {
                fallback_text.push_str(&sp_text);
            }
        }
        if words.is_empty() {
            fallback_text.push_str(&unescape_xml(&inner[sc..]));
        }

        let (text, line_words, at_ms, end_ms) = if !words.is_empty() {
            let joined: String = words.iter().map(|w| w.text.as_str()).collect();
            let text = joined.trim().to_string();
            let first = words[0].start_ms;
            let last = words.last().map(|w| w.end_ms).unwrap_or(first);
            (
                text,
                Some(words),
                p_begin.or(Some(first)),
                p_end.or(Some(last)),
            )
        } else {
            let text = fallback_text.trim().to_string();
            (text, None, p_begin, p_end)
        };

        if text.is_empty() {
            continue;
        }
        lines.push(LyricLine {
            at_ms,
            end_ms,
            text,
            translation,
            words: line_words,
        });
    }

    lines.retain(|line| !is_non_lyric_marker(&line.text));
    if lines.is_empty() {
        return None;
    }
    let synced = lines.iter().any(|l| l.at_ms.is_some());
    if synced {
        lines.sort_by_key(|l| l.at_ms.unwrap_or(u64::MAX));
        sanitize_ttml_word_bounds(&mut lines);
    }
    Some(Lyrics { lines, synced })
}

/// 过滤孤立的段落/人声标记行（如「童声」「合」「间奏」「小序」「Rap」等），
/// 避免它们抢占高亮焦点或打断上一句主歌词。
fn is_non_lyric_marker(text: &str) -> bool {
    let trimmed = text.trim().trim_end_matches([':', '：']);
    if trimmed.is_empty() {
        return false;
    }
    matches!(
        trimmed,
        "合" | "男"
            | "女"
            | "童声"
            | "合唱"
            | "独唱"
            | "齐唱"
            | "戏腔"
            | "念白"
            | "旁白"
            | "间奏"
            | "尾奏"
            | "前奏"
            | "小序"
            | "序"
            | "尾声"
            | "和声"
    ) || matches!(
        trimmed.to_ascii_lowercase().as_str(),
        "rap" | "chorus" | "verse" | "bridge" | "intro" | "outro"
    )
}

/// 修正对齐器在相邻句叠词处把上一句尾字吸附到下一句起点的畸形时间戳
/// （例如「碗底便是天涯」的「涯」被吸到下一句「天涯远…」之后，导致整句一直卡在「天」）。
fn sanitize_ttml_word_bounds(lines: &mut [LyricLine]) {
    for i in 0..lines.len().saturating_sub(1) {
        let Some(next_at) = lines[i + 1].at_ms else {
            continue;
        };
        let Some(words) = lines[i].words.as_mut() else {
            continue;
        };
        if words.is_empty() {
            continue;
        }
        let last_idx = words.len() - 1;
        if words[last_idx].start_ms >= next_at {
            if last_idx > 0 {
                let prev_start = words[last_idx - 1].start_ms;
                let prev_end = words[last_idx - 1].end_ms.min(next_at);
                let prev_span = prev_end.saturating_sub(prev_start);
                if prev_span > 500 {
                    // 前一字被拉长吞掉了尾字的拖音：给前一字留自然时长，余下归尾字。
                    let keep = ((prev_span as f32) * 0.35).round() as u64;
                    let split =
                        prev_start + keep.clamp(300, 900).min(prev_span.saturating_sub(200));
                    words[last_idx - 1].end_ms = split;
                    words[last_idx].start_ms = split;
                    words[last_idx].end_ms = prev_end;
                } else {
                    let target_start = next_at.saturating_sub(220);
                    let start = if prev_end > target_start {
                        // 前一字也紧贴下一句：在不把前一字压扁(<120ms)的前提下回退一点，
                        // 给尾字留出可见的点亮窗口。
                        let adjusted_prev_end = target_start.max(prev_start.saturating_add(120));
                        words[last_idx - 1].end_ms = adjusted_prev_end;
                        adjusted_prev_end
                    } else {
                        target_start
                    };
                    words[last_idx].start_ms = start;
                    words[last_idx].end_ms = next_at.max(start.saturating_add(50));
                }
            } else {
                let start = next_at.saturating_sub(220);
                words[last_idx].start_ms = start;
                words[last_idx].end_ms = next_at;
            }
            lines[i].end_ms = Some(words[last_idx].end_ms);
        } else if words[last_idx].end_ms > next_at {
            words[last_idx].end_ms = next_at.max(words[last_idx].start_ms.saturating_add(50));
            if let Some(end) = lines[i].end_ms.as_mut() {
                *end = (*end).min(words[last_idx].end_ms);
            }
        }
    }
}

fn xml_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = tag;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0
            || rest[..pos]
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace());
        let after = &rest[pos + name.len()..];
        if before_ok {
            if let Some(after_eq) = after.trim_start().strip_prefix('=') {
                let after_eq = after_eq.trim_start();
                let quote = after_eq.chars().next()?;
                if quote == '"' || quote == '\'' {
                    let val_start = 1;
                    let val_end = after_eq[val_start..].find(quote)?;
                    return Some(&after_eq[val_start..val_start + val_end]);
                }
            }
        }
        rest = after;
    }
    None
}

fn parse_ttml_time(raw: &str) -> Option<u64> {
    let raw = raw.trim();
    if let Some(secs) = raw.strip_suffix('s') {
        let s: f64 = secs.trim().parse().ok()?;
        if !s.is_finite() || s < 0.0 {
            return None;
        }
        return Some((s * 1000.0).round() as u64);
    }
    let mut parts = raw.split(':');
    let first = parts.next()?;
    let second = parts.next()?;
    let third = parts.next();
    match third {
        Some(sec_str) => {
            let h: u64 = first.trim().parse().ok()?;
            let m: u64 = second.trim().parse().ok()?;
            let s: f64 = sec_str.trim().parse().ok()?;
            if !s.is_finite() || s < 0.0 {
                return None;
            }
            let ms = (s * 1000.0).round().max(0.0) as u64;
            Some(
                h.saturating_mul(3_600_000)
                    .saturating_add(m.saturating_mul(60_000))
                    .saturating_add(ms),
            )
        }
        None => {
            let m: u64 = first.trim().parse().ok()?;
            let s: f64 = second.trim().parse().ok()?;
            if !s.is_finite() || s < 0.0 {
                return None;
            }
            let ms = (s * 1000.0).round().max(0.0) as u64;
            Some(m.saturating_mul(60_000).saturating_add(ms))
        }
    }
}

fn unescape_xml(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        if let Some(semi) = after.find(';') {
            let entity = &after[..semi];
            let decoded = match entity {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                }
                _ if entity.starts_with('#') => {
                    entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                }
                _ => None,
            };
            if let Some(ch) = decoded {
                out.push(ch);
                rest = &after[semi + 1..];
                continue;
            }
        }
        out.push('&');
        rest = after;
    }
    out.push_str(rest);
    out
}

fn embedded_lyrics(path: &Path) -> Option<String> {
    let tagged = lofty::read_from_path(path).ok()?;
    let tag = tagged.primary_tag().or_else(|| tagged.first_tag())?;
    // ID3v2 的 USLT 在 lofty 里映射到 UnsyncLyrics；Vorbis/MP4 的 LYRICS 映射到 Lyrics。
    tag.get_string(ItemKey::Lyrics)
        .or_else(|| tag.get_string(ItemKey::UnsyncLyrics))
        .map(str::to_owned)
}

/// 解析 LRC 或纯文本歌词。
///
/// 返回 `None` 表示没有任何可用内容（空文件、只有元信息）。
pub fn parse(text: &str) -> Option<Lyrics> {
    let text = text.trim_start_matches('\u{feff}');
    let mut offset_ms: i64 = 0;
    let mut timed: Vec<LyricLine> = Vec::new();
    let mut plain: Vec<String> = Vec::new();

    for raw in text.lines() {
        let raw = raw.trim_end_matches('\r').trim();
        if raw.is_empty() {
            // 纯文本歌词保留空行作为段落间隔；LRC 的空行没有意义。
            continue;
        }
        let (timestamps, body, meta) = split_timestamps(raw);
        if let Some(offset) = meta_offset(raw) {
            offset_ms = offset;
        }
        if timestamps.is_empty() {
            if meta || is_credit_line(body) {
                continue;
            }
            // 没有任何时间戳的行先当作纯文本候选；如果整份文件有 LRC 行，它们会被忽略。
            plain.push(body.to_string());
            continue;
        }
        let body = body.trim();
        if body.is_empty() || is_credit_line(body) {
            continue;
        }
        // 显式的「原文 // 译文」优先；没有就整行当原文，稍后再按时间戳/行内规则拆分。
        let (text, translation) = match split_explicit_translation(body) {
            Some((text, translation)) => (text, Some(translation)),
            None => (body.to_string(), None),
        };
        for timestamp in timestamps {
            timed.push(LyricLine {
                at_ms: Some(timestamp),
                end_ms: None,
                text: text.clone(),
                translation: translation.clone(),
                words: None,
            });
        }
    }

    if timed.is_empty() {
        let lines: Vec<LyricLine> = plain
            .into_iter()
            .filter(|line| !line.is_empty())
            .map(|text| {
                let mut line = LyricLine {
                    at_ms: None,
                    end_ms: None,
                    text,
                    translation: None,
                    words: None,
                };
                split_inline_translation(&mut line);
                line
            })
            .collect();
        if lines.is_empty() {
            return None;
        }
        return Some(Lyrics {
            lines,
            synced: false,
        });
    }

    if offset_ms != 0 {
        for line in &mut timed {
            if let Some(at) = line.at_ms {
                line.at_ms = Some(if offset_ms >= 0 {
                    at.saturating_add(offset_ms as u64)
                } else {
                    at.saturating_sub(offset_ms.unsigned_abs())
                });
            }
        }
    }

    timed.sort_by_key(|line| line.at_ms);

    // 同一时间戳的第二行视为翻译。有的 LRC 一行原文、一行翻译，时间戳完全相同；
    // 也有的把翻译放在原文后面、用 `//` 分隔（前面已处理）。
    let mut merged: Vec<LyricLine> = Vec::new();
    for line in timed {
        let same_time = merged
            .last()
            .is_some_and(|last| last.at_ms == line.at_ms && last.at_ms.is_some());
        if same_time && merged.last().is_some_and(|last| last.text != line.text) {
            let last = merged.last_mut().expect("刚刚判过非空");
            // 两边都已经各自带译文时不再合并，避免把第三种文本塞进同一行。
            if last.translation.is_none() && line.translation.is_none() {
                last.translation = Some(line.text);
                continue;
            }
        }
        merged.push(line);
    }

    // 第三层：时间戳非常接近、但语言不同的相邻两行，视为原文 + 译文。
    // 只靠时间差会把快速连唱的两句英文并成一句，所以这里必须语言类型也相反。
    let mut merged = merge_near_translations(merged);

    // 最后才走行内拆分：很多双语 LRC 把「英文原文 中文翻译」写在同一行，用空格分隔。
    // 这里按第一个 CJK 字符拆成两行：原文留在正文，翻译进入 translation。
    for line in &mut merged {
        split_inline_translation(line);
    }

    Some(Lyrics {
        lines: merged,
        synced: true,
    })
}

/// 显式的「原文 // 译文」写法。
fn split_explicit_translation(text: &str) -> Option<(String, String)> {
    let (main, translation) = text.split_once("//")?;
    let main = main.trim();
    let translation = translation.trim();
    if main.is_empty() || translation.is_empty() {
        return None;
    }
    if latin_count(main) < 3 || cjk_count(translation) < 2 {
        return None;
    }
    Some((main.to_string(), translation.to_string()))
}

/// 时间戳相差不超过这个值时，才考虑把相邻两行当成一对原文/译文。
const NEAR_TRANSLATION_MS: u64 = 300;

/// 把「英文一行、中文紧接着一行」的双语 LRC 合并成原文 + 译文。
///
/// 只处理语言明显相反的一对；同一语言的近时间行（快速连唱）保持独立。
fn merge_near_translations(lines: Vec<LyricLine>) -> Vec<LyricLine> {
    let mut out = Vec::with_capacity(lines.len());
    let mut iter = lines.into_iter().peekable();
    while let Some(mut line) = iter.next() {
        let pairs = line.translation.is_none()
            && iter.peek().is_some_and(|next| {
                next.translation.is_none()
                    && match (line.at_ms, next.at_ms) {
                        (Some(left), Some(right)) => {
                            right >= left
                                && right - left <= NEAR_TRANSLATION_MS
                                && languages_differ(&line.text, &next.text)
                        }
                        _ => false,
                    }
            });
        if pairs {
            line.translation = iter.next().map(|next| next.text);
        }
        out.push(line);
    }
    out
}

/// 两边是否明显是不同语言（一侧以拉丁字母为主，另一侧以 CJK 为主）。
fn languages_differ(left: &str, right: &str) -> bool {
    let (left_latin, left_cjk) = (latin_count(left), cjk_count(left));
    let (right_latin, right_cjk) = (latin_count(right), cjk_count(right));
    let is_latin = |latin: usize, cjk: usize| latin >= 3 && latin > cjk * 2;
    let is_cjk = |latin: usize, cjk: usize| cjk >= 2 && cjk > latin * 2;
    (is_latin(left_latin, left_cjk) && is_cjk(right_latin, right_cjk))
        || (is_cjk(left_latin, left_cjk) && is_latin(right_latin, right_cjk))
}

fn latin_count(text: &str) -> usize {
    text.chars().filter(char::is_ascii_alphabetic).count()
}

fn cjk_count(text: &str) -> usize {
    text.chars().filter(|ch| is_cjk(*ch)).count()
}

/// 作词/作曲/制作这类元信息：不是歌词，不参与高亮、翻译和行内拆分。
fn is_credit_line(text: &str) -> bool {
    const LABELS: &[&str] = &[
        "作词",
        "作曲",
        "编曲",
        "制作",
        "监制",
        "混音",
        "母带",
        "录音",
        "和声",
        "出品",
        "发行",
        "版权",
        "著作权",
        "lyricist",
        "composer",
        "producer",
        "arranger",
        "mixing",
        "mastering",
        "copyright",
    ];
    if let Some((label, _)) = text.split_once([':', '：']) {
        let label = label.trim().to_lowercase();
        let compact: String = label.chars().filter(|ch| !ch.is_whitespace()).collect();
        // OP/SP 是唱片公司的版权行，不是歌词；两种冒号、空格写法都认。
        if matches!(compact.as_str(), "op" | "sp" | "op/sp" | "op&sp") {
            return true;
        }
        if LABELS.iter().any(|key| label.contains(key)) {
            return true;
        }
    }
    let lower = text.trim().to_lowercase();
    if lower.starts_with("copyright")
        || lower.starts_with("all rights reserved")
        || lower.starts_with('©')
        || lower.starts_with('℗')
    {
        return true;
    }
    // 常见的「未经授权不得翻唱/使用」版权声明，通常整行在括号里。
    let restricted = lower.contains("未经授权")
        || lower.contains("未经许可")
        || lower.contains("未经著作")
        || lower.contains("版权所有");
    let usage = lower.contains("翻唱")
        || lower.contains("翻录")
        || lower.contains("使用")
        || lower.contains("转载")
        || lower.contains("复制");
    if restricted && usage {
        return true;
    }
    lower.starts_with("written by ")
        || lower.starts_with("lyrics by ")
        || lower.starts_with("music by ")
}

/// 把「English lyric 中文翻译」这种同一行的双语歌词拆开。
///
/// 只在英文部分足够长（至少 3 个字母）且中文部分至少 2 个汉字时拆分，
/// 避免把 `DJ制作：DJ东东`、`词 Lyricist : ...` 这类制作信息拆坏。
fn split_inline_translation(line: &mut LyricLine) {
    if line.translation.is_some() {
        return;
    }
    let mut latin = 0usize;
    let mut split_at = None;
    for (index, ch) in line.text.char_indices() {
        if is_cjk(ch) {
            split_at = Some(index);
            break;
        }
        if ch.is_ascii_alphabetic() {
            latin += 1;
        }
    }
    let Some(index) = split_at else {
        return;
    };
    if latin < 3 {
        return;
    }
    let (main, translation) = line.text.split_at(index);
    let main = main
        .trim_end_matches(|ch: char| {
            ch.is_whitespace()
                || matches!(
                    ch,
                    ',' | '.'
                        | '-'
                        | '–'
                        | '/'
                        | '|'
                        | '·'
                        | ':'
                        | '：'
                        | '('
                        | '（'
                        | '['
                        | '【'
                        | '《'
                )
        })
        .trim()
        .to_string();
    // 英文原文后常见「(中文翻译)」写法：括号不属于译文内容。
    let translation = translation
        .trim_matches(|ch: char| ch.is_whitespace() || matches!(ch, ')' | '）' | ']' | '】' | '》'))
        .to_string();
    if main.is_empty() || translation.chars().filter(|ch| is_cjk(*ch)).count() < 2 {
        return;
    }
    line.text = main;
    line.translation = Some(translation);
}

fn is_cjk(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3040..=0x30FF | 0x3400..=0x9FFF | 0xAC00..=0xD7AF | 0xF900..=0xFAFF
    )
}

/// 拆出前缀时间戳与正文。`[ti:xxx]` 这类元信息单独标记。
fn split_timestamps(line: &str) -> (Vec<u64>, &str, bool) {
    let mut timestamps = Vec::new();
    let mut rest = line;
    let mut meta = false;
    while let Some(stripped) = rest.strip_prefix('[') {
        let Some(end) = stripped.find(']') else {
            break;
        };
        let tag = &stripped[..end];
        if let Some(ms) = parse_timestamp(tag) {
            timestamps.push(ms);
        } else {
            // 不是时间戳的 `[...]` 是元信息（ti/ar/al/by/offset），整行跳过。
            meta = true;
            return (timestamps, rest, meta);
        }
        rest = &stripped[end + 1..];
    }
    (timestamps, rest, meta)
}

fn parse_timestamp(tag: &str) -> Option<u64> {
    let tag = tag.trim();
    let (minutes, seconds) = tag.split_once(':')?;
    let minutes: u64 = minutes.trim().parse().ok()?;
    // 秒可以带小数（两位或三位），也允许 `12` 这种整秒。
    let seconds: f64 = seconds.trim().parse().ok()?;
    if !seconds.is_finite() || !(0.0..60.0).contains(&seconds) {
        return None;
    }
    let ms = (seconds * 1000.0).round().clamp(0.0, 60_000.0) as u64;
    Some(minutes.saturating_mul(60_000).saturating_add(ms))
}

fn meta_offset(line: &str) -> Option<i64> {
    let inner = line.strip_prefix("[offset:")?;
    let value = inner.strip_suffix(']')?;
    value.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn parses_timestamps_and_translations() {
        let lyrics = parse(
            "[ti:测试]\n\
             [offset:0]\n\
             [00:01.00]第一句\n\
             [00:01.00]First line\n\
             [00:03.50]第二句\n\
             [00:05.25][00:07.25]重复句\n",
        )
        .expect("歌词");
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines.len(), 4);
        assert_eq!(lyrics.lines[0].at_ms, Some(1000));
        assert_eq!(lyrics.lines[0].text, "第一句");
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("First line"));
        assert_eq!(lyrics.lines[1].at_ms, Some(3500));
        assert_eq!(lyrics.lines[2].at_ms, Some(5250));
        assert_eq!(lyrics.lines[3].at_ms, Some(7250));
        assert_eq!(lyrics.lines[2].text, "重复句");
        assert_eq!(lyrics.active_index(0), None);
        assert_eq!(lyrics.active_index(999), None);
        assert_eq!(lyrics.active_index(1000), Some(0));
        assert_eq!(lyrics.active_index(3000), Some(0));
        assert_eq!(lyrics.active_index(3500), Some(1));
        assert_eq!(lyrics.active_index(99_999), Some(3));
    }

    #[test]
    fn splits_inline_english_and_chinese_translation() {
        let lyrics = parse(
            "[00:03.00]What's the trick? I wish I knew 爱的诀窍是什么 真希望我能懂\n\
             [00:04.00]You crossed the line and it's time to say  F U 你越过了界 所以是时候对你说不\n",
        )
        .expect("歌词");
        assert_eq!(lyrics.lines[0].text, "What's the trick? I wish I knew");
        assert_eq!(
            lyrics.lines[0].translation.as_deref(),
            Some("爱的诀窍是什么 真希望我能懂")
        );
        // 英文末尾的感叹词保留在正文，翻译从第一个汉字开始。
        assert_eq!(
            lyrics.lines[1].text,
            "You crossed the line and it's time to say  F U"
        );
        assert_eq!(
            lyrics.lines[1].translation.as_deref(),
            Some("你越过了界 所以是时候对你说不")
        );
    }

    #[test]
    fn filters_credits_and_keeps_chinese_first_lines() {
        let lyrics = parse(
            "[00:00.00]作词 : Pablo Bowman/Daniel Boyle\n\
             [00:00.10]DJ制作：DJ东东\n\
             [00:00.20]你好 hello\n",
        )
        .expect("歌词");
        assert_eq!(lyrics.lines.len(), 1, "作词/制作信息不是歌词");
        assert_eq!(lyrics.lines[0].text, "你好 hello");
        assert_eq!(lyrics.lines[0].translation, None);
    }

    #[test]
    fn filters_op_sp_and_copyright_notice() {
        let lyrics = parse(
            "[00:00.00]OP/SP：青风音乐 Cheerful Music\n\
             [00:00.00]（未经授权不得翻唱或使用）\n\
             [00:01.00]第一句\n",
        )
        .expect("歌词");
        assert_eq!(lyrics.lines.len(), 1, "OP/SP 与版权声明不是歌词");
        assert_eq!(lyrics.lines[0].text, "第一句");
        assert_eq!(lyrics.lines[0].translation, None);
    }

    #[test]
    fn parenthesized_translation_loses_its_brackets() {
        let lyrics = parse("[00:01.00]I love you（我爱你）\n").expect("歌词");
        assert_eq!(lyrics.lines[0].text, "I love you");
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("我爱你"));
    }

    #[test]
    fn merges_near_timestamp_translation_only_across_languages() {
        let lyrics = parse(
            "[00:01.00]Walking beneath the stars\n\
             [00:01.18]漫步在星空之下\n\
             [00:02.00]The night feels so alive\n\
             [00:02.10]And dreams are all around\n",
        )
        .expect("歌词");
        assert_eq!(lyrics.lines.len(), 3);
        assert_eq!(lyrics.lines[0].text, "Walking beneath the stars");
        assert_eq!(
            lyrics.lines[0].translation.as_deref(),
            Some("漫步在星空之下")
        );
        // 同语言的近时间行是快速连唱，不能当翻译吞掉。
        assert_eq!(lyrics.lines[1].text, "The night feels so alive");
        assert_eq!(lyrics.lines[1].translation, None);
        assert_eq!(lyrics.lines[2].text, "And dreams are all around");
        assert_eq!(lyrics.lines[2].translation, None);
    }

    #[test]
    fn explicit_slash_translation_takes_priority() {
        let lyrics = parse("[00:01.00]Hold on // 坚持下去\n").expect("歌词");
        assert_eq!(lyrics.lines[0].text, "Hold on");
        assert_eq!(lyrics.lines[0].translation.as_deref(), Some("坚持下去"));
    }

    #[test]
    fn splits_inline_translation_in_plain_lyrics_too() {
        let lyrics = parse("I'll be fine 我也会安然无恙\n").expect("歌词");
        assert_eq!(lyrics.lines[0].text, "I'll be fine");
        assert_eq!(
            lyrics.lines[0].translation.as_deref(),
            Some("我也会安然无恙")
        );
    }

    #[test]
    fn parses_plain_lyrics_without_timestamps() {
        let lyrics = parse("第一行\n\n第二行\n").expect("歌词");
        assert!(!lyrics.synced);
        assert_eq!(lyrics.lines.len(), 2);
        assert_eq!(lyrics.lines[0].text, "第一行");
        assert_eq!(lyrics.lines[1].text, "第二行");
        assert_eq!(lyrics.active_index(10_000), None);
    }

    #[test]
    fn offset_shifts_timestamps() {
        let lyrics = parse("[offset:500]\n[00:01.00]延迟\n").expect("歌词");
        assert_eq!(lyrics.lines[0].at_ms, Some(1500));
    }

    #[test]
    fn negative_offset_subtracts_safely() {
        let lyrics = parse("[offset:-200]\n[00:00.10]提前\n").expect("歌词");
        assert_eq!(lyrics.lines[0].at_ms, Some(0));
    }

    #[test]
    fn huge_minute_timestamp_saturates_without_overflow() {
        let lyrics = parse("[999999999999999:01.00]lyric\n").expect("歌词");
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines.len(), 1);
        assert_eq!(lyrics.lines[0].at_ms, Some(u64::MAX));
        assert_eq!(lyrics.lines[0].text, "lyric");
    }

    #[test]
    fn empty_or_metadata_only_returns_none() {
        assert!(parse("").is_none());
        assert!(parse("[ti:标题]\n[ar:歌手]\n").is_none());
    }

    #[test]
    fn sidecar_lrc_is_used_when_no_embedded_lyrics() {
        let dir = std::env::temp_dir().join(format!("sodam-lyrics-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("临时目录");
        let lrc = dir.join("song.lrc");
        let mut file = std::fs::File::create(&lrc).expect("写 lrc");
        writeln!(file, "[00:02.00]侧车歌词").expect("写内容");
        drop(file);
        let parsed = load(&dir.join("song.flac")).expect("应回退到侧车");
        assert_eq!(parsed.lines[0].text, "侧车歌词");
        assert_eq!(parsed.lines[0].at_ms, Some(2000));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_ttml_word_timing_and_translation() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<tt xmlns="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata" xmlns:itunes="http://music.apple.com/lyric-ttml-internal" itunes:timing="Word" xml:lang="en">
  <body dur="00:05.000">
    <div begin="00:01.000" end="00:05.000">
      <p begin="00:01.000" end="00:03.200" ttm:agent="v1">
        <span begin="00:01.000" end="00:01.600">What&apos;s</span> <span begin="00:01.600" end="00:02.100">the</span> <span begin="00:02.100" end="00:03.200">trick</span>
        <span ttm:role="x-translation" xml:lang="zh">诀窍是什么</span>
      </p>
      <p begin="00:03.500" end="00:04.500" ttm:agent="v1">
        <span begin="00:03.500" end="00:04.000">你</span>
        <span begin="00:04.000" end="00:04.500">好</span>
      </p>
    </div>
  </body>
</tt>"#;
        let parsed = parse_ttml(xml).expect("TTML");
        assert!(parsed.synced);
        assert_eq!(parsed.lines.len(), 2);
        assert_eq!(parsed.lines[0].text, "What's the trick");
        assert_eq!(parsed.lines[0].at_ms, Some(1000));
        assert_eq!(parsed.lines[0].end_ms, Some(3200));
        assert_eq!(parsed.lines[0].translation.as_deref(), Some("诀窍是什么"));
        let words0 = parsed.lines[0].words.as_ref().expect("words");
        assert_eq!(words0.len(), 3);
        assert_eq!(words0[0].text, "What's ");
        assert_eq!(words0[0].start_ms, 1000);
        assert_eq!(words0[0].end_ms, 1600);
        assert_eq!(words0[2].text, "trick");
        assert_eq!(parsed.lines[1].text, "你好");
        assert_eq!(parsed.lines[1].words.as_ref().unwrap().len(), 2);
    }

    #[test]
    fn sidecar_ttml_takes_priority_over_lrc() {
        let dir = std::env::temp_dir().join(format!("sodam-ttml-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("临时目录");
        std::fs::write(dir.join("song.lrc"), "[00:01.00]普通LRC\n").expect("写 lrc");
        std::fs::write(
            dir.join("song.ttml"),
            r#"<tt><body><div><p begin="00:01.000" end="00:02.000"><span begin="00:01.000" end="00:01.500">逐</span><span begin="00:01.500" end="00:02.000">字</span></p></div></body></tt>"#,
        )
        .expect("写 ttml");
        let parsed = load(&dir.join("song.flac")).expect("应优先读 ttml");
        assert_eq!(parsed.lines[0].text, "逐字");
        assert!(parsed.lines[0].words.is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ttml_sanitizes_trailing_word_past_next_line() {
        let xml = r#"<tt><body><div>
            <p begin="00:46.059" end="00:51.130">
                <span begin="00:47.379" end="00:50.169">天</span>
                <span begin="00:50.959" end="00:51.130">涯</span>
            </p>
            <p begin="00:50.930" end="00:53.940">
                <span begin="00:50.930" end="00:51.077">天</span>
                <span begin="00:51.089" end="00:51.472">涯</span>
            </p>
        </div></body></tt>"#;
        let parsed = parse_ttml(xml).expect("ttml");
        let words = parsed.lines[0].words.as_ref().expect("words");
        assert!(words[1].start_ms < 50_930, "尾字起点应拉回下一句之前");
        assert!(words[1].end_ms <= 50_930, "尾字结束不应越过下一句起点");
        assert_eq!(words[0].end_ms, words[1].start_ms);
    }

    #[test]
    fn ttml_filters_isolated_section_and_vocal_markers() {
        let xml = r#"<tt><body><div>
            <p begin="00:04.501" end="00:04.960"><span>小</span><span>序</span></p>
            <p begin="01:47.280" end="01:53.380"><span>琐</span><span>绳</span></p>
            <p begin="01:47.309" end="01:48.346"><span>童</span><span>声</span></p>
            <p begin="01:53.379" end="01:53.598"><span>合</span></p>
        </div></body></tt>"#;
        let parsed = parse_ttml(xml).expect("ttml");
        assert_eq!(parsed.lines.len(), 1);
        assert_eq!(parsed.lines[0].text, "琐绳");
    }
}
