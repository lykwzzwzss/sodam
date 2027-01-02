//! 「正在播放」页：左侧大封面 + 曲目信息，右侧同步歌词。
//!
//! 版式对齐汽水音乐播放页：内容整体居中，封面 360、间距 56、歌词面板 560。
//! 封面来自内嵌图片，歌词来自内嵌标签或同名 .lrc；两者都在后台线程准备。
//!
//! 歌词不是静态列表：当前行放大加粗、上下行随距离缩小；行内按字符/单词
//! 从左到右染色。英文按「当前行字号」预计算平衡断句，行高随内容和译文行数
//! 变化；滚动锚点固定在当前英文文本块的中心，译文显隐不会带动英文位置。

mod lyrics_layout;
mod lyrics_view;

pub(crate) use lyrics_layout::LyricsLayout;
use lyrics_view::lyrics_panel;

use gpui::prelude::*;
use gpui::{div, px, svg, AnimationExt, AnyElement, Context, Window};

use crate::app::Root;
use crate::ui::{icons, motion, theme};

/// 没有排版缓存时的回退行高（首帧/旧数据），实际行高由 [`LyricsLayout`] 给出。
pub(crate) const LYRIC_ROW_H: f32 = 64.0;
/// 播放页左侧封面与歌词之间的间距。
const PLAYER_GAP: f32 = 56.0;
/// 歌词面板的最大宽度。
const LYRIC_PANEL_W: f32 = 560.0;
/// 主歌词字号：普通行 / 当前行。
///
/// 换行断点永远按当前行字号（较大的那个）测量，放大时不会重新断行。
/// 歌词字体与行高规格：由设置的「字体大小」和「字体粗细」派生。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LyricTypography {
    size: u16,
    weight: u16,
}

impl LyricTypography {
    pub(super) fn from_settings(settings: &sodam_core::config::Settings) -> Self {
        Self {
            size: settings.lyrics_font_size,
            weight: settings.lyrics_font_weight,
        }
    }

    pub(super) fn base_size(self) -> f32 {
        self.active_size() * 0.77
    }

    pub(super) fn active_size(self) -> f32 {
        f32::from(self.size)
    }

    pub(super) fn english_line_h(self) -> f32 {
        (self.active_size() * 1.3).ceil()
    }

    pub(super) fn translation_size(self) -> f32 {
        (self.active_size() * 0.54).round().max(10.0)
    }

    pub(super) fn translation_line_h(self) -> f32 {
        (self.translation_size() * 1.35).ceil()
    }

    pub(super) fn weight(self) -> gpui::FontWeight {
        gpui::FontWeight(f32::from(self.weight))
    }
}

pub(super) const LYRIC_BLOCK_GAP: f32 = 5.0;
pub(super) const LYRIC_ROW_PAD: f32 = 12.0;
/// 译文显隐时向下/向上的位移。
pub(super) const TRANSLATION_SHIFT: f32 = 4.0;
pub(crate) fn player_view(root: &mut Root, window: &Window, cx: &mut Context<Root>) -> AnyElement {
    let track = root
        .playback
        .pending_track
        .clone()
        .or_else(|| root.queue.current().cloned());
    let Some(track) = track else {
        return div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::Text::Body.size())
            .text_color(theme::text_muted())
            .child(root.tr("还没有开始播放"))
            .with_animation(
                "player-empty",
                motion::standard(motion::duration::STATE),
                |this, delta| this.opacity(delta),
            )
            .into_any_element();
    };

    // 播放页与播放栏共用同一份文字交换状态：两边同时开始交叉淡化。
    root.note_track_text(&track.title, &track.artist, &track.album);
    let text_swap = root
        .motion
        .track_text_swap
        .as_ref()
        .filter(|swap| swap.active())
        .map(|swap| {
            (
                swap.from_title.clone(),
                swap.from_artist.clone(),
                swap.from_album.clone(),
                swap.seq,
                swap.direction,
            )
        });
    // 大封面双层交叉淡化：旧封面保持显示，新封面按 `duration::COVER`（420ms）淡入 + 0.985→1 放大。
    let cover = root.now_playing_cover();
    root.motion.page_cover_fade.update(cover);
    let cover_placeholder = div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::surface_elevated())
        .child(
            svg()
                .path(icons::path("music"))
                .size(px(72.0))
                .text_color(theme::text_faint()),
        )
        .into_any_element();
    let mut cover_element = div()
        .relative()
        .size(px(theme::HERO_COVER))
        .rounded(px(theme::radius::ART))
        .overflow_hidden()
        .shadow_lg();
    for layer in motion::cover_layers(
        "page-hero",
        &root.motion.page_cover_fade,
        motion::duration::COVER,
        theme::radius::ART,
        cover_placeholder,
    ) {
        cover_element = cover_element.child(layer);
    }
    let cover_block = div()
        .flex()
        .flex_col()
        .items_start()
        .gap(px(theme::space::XL))
        .flex_none()
        .child(cover_element)
        .child({
            let title_style = |text: String| -> AnyElement {
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(26.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(text)
                    .into_any_element()
            };
            let artist_style = |text: String| -> AnyElement {
                div()
                    .w_full()
                    .truncate()
                    .text_size(theme::Text::Body.size())
                    .text_color(theme::text_muted())
                    .child(text)
                    .into_any_element()
            };
            let album_style = |text: String| -> AnyElement {
                div()
                    .w_full()
                    .truncate()
                    .text_size(theme::Text::Small.size())
                    .text_color(theme::text_faint())
                    .child(text)
                    .into_any_element()
            };
            let new_title = title_style(track.title.clone());
            let new_artist = artist_style(track.artist.clone());
            let new_album = album_style(track.album.clone());
            let mut info = div()
                .w_full()
                .max_w(px(theme::HERO_COVER))
                .flex()
                .flex_col()
                .items_start()
                .gap(px(theme::space::SM));
            info = info.child(match &text_swap {
                Some((from, _, _, seq, direction)) => motion::crossfade_text(
                    "page-title",
                    *seq,
                    Some(title_style(from.clone())),
                    new_title,
                    motion::duration::CONTENT,
                    4.0 * direction,
                ),
                None => new_title,
            });
            info = info.child(match &text_swap {
                Some((_, from, _, seq, direction)) => motion::crossfade_text(
                    "page-artist",
                    *seq,
                    Some(artist_style(from.clone())),
                    new_artist,
                    motion::duration::CONTENT,
                    4.0 * direction,
                ),
                None => new_artist,
            });
            if !track.album.trim().is_empty() {
                info = info.child(match &text_swap {
                    Some((_, _, from, seq, direction)) if !from.trim().is_empty() => {
                        motion::crossfade_text(
                            "page-album",
                            *seq,
                            Some(album_style(from.clone())),
                            new_album,
                            motion::duration::CONTENT,
                            4.0 * direction,
                        )
                    }
                    _ => new_album,
                });
            }
            info
        });

    let lyrics = lyrics_panel(root, window, cx);

    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(PLAYER_GAP))
        .size_full()
        .px(px(theme::space::XXL))
        .child(cover_block)
        .child(lyrics)
        .into_any_element()
}

/// 歌词面板宽度：与 `player_view` 的布局算式一致，换行测量使用同一宽度。
pub(super) fn lyrics_panel_width(window: &Window) -> f32 {
    let viewport = f32::from(window.viewport_size().width);
    (viewport - theme::SIDEBAR_W - theme::space::XXL * 2.0 - theme::HERO_COVER - PLAYER_GAP)
        .clamp(280.0, LYRIC_PANEL_W)
}
