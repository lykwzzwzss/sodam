//! 底部播放条（右侧队列抽屉已拆分到 `queue_drawer.rs`）。
//!
//! 对齐汽水音乐：高 112、实底 base-7；左侧 68 封面（点击展开大封面与歌词）、
//! 中间是 100×56 的播放胶囊，进度条是贯穿整窗顶部的 2px 细线，右侧是模式/音量/队列。

use gpui::prelude::*;
use gpui::{
    canvas, div, px, svg, AnimationExt, AnyElement, ClickEvent, Context, IntoElement, MouseButton,
    MouseDownEvent, MouseMoveEvent,
};

use crate::app::Root;
use crate::ui::motion::{self, HoverFade};
use crate::ui::{icons, theme};

/// 内联音量条宽度与滑块直径。
const VOLUME_TRACK_W: f32 = 96.0;
const VOLUME_THUMB: f32 = 10.0;

/// 小型图标按钮：播放条/抽屉的通用探头。hover 按 `duration::HOVER`（160ms）淡入，点击回调由调用方挂。
pub(super) fn icon_button(
    id: &'static str,
    icon: &'static str,
    size: f32,
    color: gpui::Rgba,
    fade: HoverFade,
) -> gpui::Stateful<gpui::Div> {
    icon_button_content(
        id,
        fade,
        svg()
            .path(icons::path(icon))
            .size(px(size))
            .text_color(color),
    )
}

/// 图标按钮外壳：内容由调用方给（静态图标或交叉淡化的图标栈）。
fn icon_button_content(
    id: &'static str,
    fade: HoverFade,
    content: impl IntoElement + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .size(px(40.0))
        .cursor_pointer()
        .rounded(px(theme::radius::ROW))
        .child(motion::hover_layer(
            id,
            fade,
            theme::radius::ROW,
            theme::surface_hover(),
        ))
        .active(|style| style.layer_scale(0.96))
        .child(content)
}

fn transport_button(
    id: &'static str,
    icon: &'static str,
    fade: HoverFade,
    cx: &mut Context<Root>,
    action: fn(&mut Root, &mut Context<Root>),
) -> impl IntoElement {
    div()
        .id(id)
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(64.0))
        .h(px(theme::size::PLAY_BTN_H))
        .rounded(px(theme::radius::PILL))
        .cursor_pointer()
        .child(motion::hover_layer(
            id,
            fade,
            theme::radius::PILL,
            theme::surface_hover(),
        ))
        .active(|style| style.layer_scale(0.96))
        .on_hover(Root::hover_listener(cx, id))
        .on_click(cx.listener(move |root, _event: &ClickEvent, _window, cx| {
            action(root, cx);
            cx.notify();
        }))
        .child(
            svg()
                .path(icons::path(icon))
                .size(px(theme::ICON))
                .text_color(theme::text_muted()),
        )
}

/// 等价的静态占位图：本地文件没有封面时显示音符。
pub(super) fn track_art(size: f32, radius: f32) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .size(px(size))
        .rounded(px(radius))
        .bg(theme::surface_elevated())
        .border_1()
        .border_color(theme::border())
        .child(
            svg()
                .path(icons::path("music"))
                .size(px(theme::ICON_SM))
                .text_color(theme::text_faint()),
        )
}

/// 播放/暂停图标：状态切换时交叉淡化，而不是直接换图。
fn play_icon(root: &Root, playing: bool) -> AnyElement {
    let icon = |name: &'static str| -> AnyElement {
        svg()
            .path(icons::path(name))
            .size(px(theme::ICON_LG))
            .text_color(theme::control_emphasis_text())
            .into_any_element()
    };
    let current = if playing { "pause" } else { "play" };
    if root.motion.play_icon_seq == 0 {
        return icon(current);
    }
    let previous = if playing { "play" } else { "pause" };
    motion::crossfade_icon(
        "play-icon",
        root.motion.play_icon_seq,
        Some(icon(previous)),
        icon(current),
        motion::duration::ICON,
    )
}

/// 正在播放的封面；点击展开「正在播放」页。
fn cover_thumb(root: &mut Root, cx: &mut Context<Root>) -> impl IntoElement {
    let size = theme::size::PLAYER_THUMB;
    let cover = root
        .player_bar_cover()
        .or_else(|| root.art.playlist.as_ref().map(|art| art.cover_path.clone()));
    // 切歌时双层交叉淡化：旧封面在下、新封面按 `duration::COVER_SMALL`（340ms）淡入。
    root.motion.bar_cover_fade.update(cover);
    let placeholder = div()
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
                .size(px(theme::ICON))
                .text_color(theme::text_faint()),
        )
        .into_any_element();
    let layers = motion::cover_layers(
        "bar-cover",
        &root.motion.bar_cover_fade,
        motion::duration::COVER_SMALL,
        theme::radius::ART_SM,
        placeholder,
    );
    let hover_fade = root.motion.hovers.get("player-cover-hover");
    let overlay = div()
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgba(0x00000099))
        .child(
            svg()
                // 播放页里同一个位置是「收起」，箭头方向反过来。
                .path(icons::path(if root.player_view_open {
                    "collapse"
                } else {
                    "expand"
                }))
                .size(px(theme::ICON))
                .text_color(gpui::white()),
        );
    let overlay = if hover_fade.seq == 0 {
        overlay
            .opacity(if hover_fade.hovered { 1.0 } else { 0.0 })
            .into_any_element()
    } else {
        let (from, to) = if hover_fade.hovered {
            (0.0, 1.0)
        } else {
            (1.0, 0.0)
        };
        overlay
            .with_animation(
                gpui::ElementId::Name(format!("player-cover-hover-{}", hover_fade.seq).into()),
                motion::standard(motion::duration::HOVER),
                move |this, delta| this.opacity(from + (to - from) * delta),
            )
            .into_any_element()
    };
    let mut element = div()
        .id("player-cover")
        .relative()
        .flex_none()
        .size(px(size))
        .rounded(px(theme::radius::ART_SM))
        .overflow_hidden()
        .cursor_pointer()
        .on_hover(Root::hover_listener(cx, "player-cover-hover"))
        .on_click(cx.listener(|root, _event: &ClickEvent, _window, cx| {
            if root.player_view_open {
                root.close_player_view(cx);
            } else {
                root.open_player_view(cx);
            }
        }));
    for layer in layers {
        element = element.child(layer);
    }
    element.child(overlay)
}

/// 内联音量滑条：细轨道 + 主题色已播段 + 圆形滑块，点或拖都能调。
fn volume_slider(root: &Root, cx: &mut Context<Root>) -> impl IntoElement {
    let volume = root.settings.volume;
    let filled = (VOLUME_TRACK_W - VOLUME_THUMB) * volume;
    let bounds_slot = root.playback.volume_track_bounds.clone();
    let apply = move |x: f32, root: &mut Root, cx: &mut Context<Root>| {
        let left = bounds_slot
            .lock()
            .ok()
            .and_then(|value| value.map(|rect| f32::from(rect.left())))
            .unwrap_or(0.0);
        let ratio =
            ((x - left - VOLUME_THUMB * 0.5) / (VOLUME_TRACK_W - VOLUME_THUMB)).clamp(0.0, 1.0);
        root.set_volume(ratio);
        cx.notify();
    };
    let apply_down = apply.clone();
    let apply_move = apply.clone();
    let slot_for_canvas = root.playback.volume_track_bounds.clone();

    div()
        .relative()
        .flex()
        .items_center()
        .h(px(16.0))
        .w(px(VOLUME_TRACK_W))
        .flex_none()
        .child(
            div()
                .absolute()
                .top(px(6.0))
                .left(px(0.0))
                .w(px(VOLUME_TRACK_W))
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(theme::surface_hover()),
        )
        .child(
            div()
                .absolute()
                .top(px(6.0))
                .left(px(0.0))
                .w(px(filled + VOLUME_THUMB / 2.0))
                .h(px(4.0))
                .rounded(px(2.0))
                .bg(theme::progress_fill()),
        )
        .child(
            div()
                .absolute()
                .top(px((16.0 - VOLUME_THUMB) / 2.0))
                .left(px(filled))
                .size(px(VOLUME_THUMB))
                .rounded_full()
                .bg(theme::text()),
        )
        .child(
            canvas(
                move |bounds: gpui::Bounds<gpui::Pixels>, _window, _cx| {
                    if let Ok(mut guard) = slot_for_canvas.lock() {
                        *guard = Some(bounds);
                    }
                },
                |_bounds, _state, _window, _cx| {},
            )
            .absolute()
            .size_full(),
        )
        .child(
            div()
                .id("volume-track")
                .absolute()
                .size_full()
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |root, event: &MouseDownEvent, _window, cx| {
                        apply_down(f32::from(event.position.x), root, cx);
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |root, event: &MouseMoveEvent, _window, cx| {
                        if event.pressed_button == Some(MouseButton::Left) {
                            apply_move(f32::from(event.position.x), root, cx);
                        }
                    }),
                ),
        )
}

/// 顶部 2px 进度线：贯穿整个窗口，hover 时露出白色圆点。
///
/// 拖动过程中只更新预览（不 seek），**松手才真正跳转**。
fn top_progress(
    root: &Root,
    progress: f32,
    loading: bool,
    hover_fade: HoverFade,
    cx: &mut Context<Root>,
) -> impl IntoElement {
    let shown = root
        .playback
        .progress_preview
        .unwrap_or(progress)
        .clamp(0.0, 1.0);
    let bounds_slot = root.playback.progress_track_bounds.clone();
    let fraction_at = move |x: f32| -> Option<f32> {
        let (left, width) = bounds_slot.lock().ok().and_then(|value| {
            value.map(|rect| (f32::from(rect.left()), f32::from(rect.size.width)))
        })?;
        if width <= 1.0 {
            return None;
        }
        Some(((x - left) / width).clamp(0.0, 1.0))
    };
    let fraction_for_down = fraction_at.clone();
    let fraction_for_move = fraction_at.clone();
    let slot_for_canvas = root.playback.progress_track_bounds.clone();

    let dot = div()
        .absolute()
        .top(px(-4.0))
        .left(gpui::relative(shown))
        .ml(px(-10.0 * shown))
        .size(px(10.0))
        .rounded_full()
        .bg(theme::text());
    // 悬停圆点按 `duration::HOVER`（160ms）淡入/淡出；拖动时位置仍然完全跟手。
    let dot = if hover_fade.seq == 0 {
        dot.opacity(if hover_fade.hovered { 1.0 } else { 0.0 })
            .into_any_element()
    } else {
        let (from, to) = if hover_fade.hovered {
            (0.0, 1.0)
        } else {
            (1.0, 0.0)
        };
        dot.with_animation(
            gpui::ElementId::Name(format!("progress-dot-{}", hover_fade.seq).into()),
            motion::standard(motion::duration::HOVER),
            move |this, delta| this.opacity(from + (to - from) * delta),
        )
        .into_any_element()
    };

    div()
        .id("player-progress")
        .absolute()
        .top(px(0.0))
        .left(px(0.0))
        .right(px(0.0))
        .h(px(12.0))
        .cursor_pointer()
        .on_hover(Root::hover_listener(cx, "player-progress"))
        .when(loading, |this| this.opacity(0.4))
        .child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .right(px(0.0))
                .h(px(2.0))
                .bg(theme::border()),
        )
        .child(
            div()
                .absolute()
                .top(px(0.0))
                .left(px(0.0))
                .h(px(2.0))
                .rounded(px(2.0))
                .bg(theme::progress_fill())
                .w(gpui::relative(shown)),
        )
        .child(dot)
        .child(canvas(
            move |bounds: gpui::Bounds<gpui::Pixels>, _window, _cx| {
                if let Ok(mut guard) = slot_for_canvas.lock() {
                    *guard = Some(bounds);
                }
            },
            |_bounds, _state, _window, _cx| {},
        ))
        .child(
            div()
                .id("progress-track")
                .absolute()
                .size_full()
                .when(!loading, |this| this.cursor_pointer())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |root, event: &MouseDownEvent, _window, cx| {
                        if root.playback.pending_track.is_some() {
                            return;
                        }
                        if let Some(fraction) = fraction_for_down(f32::from(event.position.x)) {
                            root.playback.progress_preview = Some(fraction);
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_move(
                    cx.listener(move |root, event: &MouseMoveEvent, _window, cx| {
                        if root.playback.pending_track.is_some()
                            || event.pressed_button != Some(MouseButton::Left)
                        {
                            return;
                        }
                        if let Some(fraction) = fraction_for_move(f32::from(event.position.x)) {
                            root.playback.progress_preview = Some(fraction);
                            cx.notify();
                        }
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(move |root, _event: &gpui::MouseUpEvent, _window, cx| {
                        if let Some(fraction) = root.playback.progress_preview.take() {
                            if root.playback.pending_track.is_none() {
                                root.seek_fraction(fraction);
                            }
                            cx.notify();
                        }
                    }),
                )
                // 在进度条外松开鼠标时 on_mouse_up 不会触发：补一条，
                // 否则预览值永久保留、进度条冻结且这次 seek 丢失。
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(move |root, _event: &gpui::MouseUpEvent, _window, cx| {
                        if let Some(fraction) = root.playback.progress_preview.take() {
                            if root.playback.pending_track.is_none() {
                                root.seek_fraction(fraction);
                            }
                            cx.notify();
                        }
                    }),
                ),
        )
}

/// 渲染播放条。
pub fn render(root: &mut Root, cx: &mut Context<Root>) -> impl IntoElement {
    let language = root.language;
    let snapshot = root.engine.snapshot();
    let loading = root.playback.pending_track.is_some();
    // 加载中显示「正在准备的这首」，而不是还在响的上一首。
    let track = root
        .playback
        .pending_track
        .clone()
        .or_else(|| root.queue.current().cloned());
    let title = track
        .as_ref()
        .map(|track| track.title.clone())
        .unwrap_or_else(|| language.text("未在播放").to_string());
    let artist = track
        .as_ref()
        .map(|track| track.artist.clone())
        .unwrap_or_else(|| language.text("选择一首歌开始播放吧").to_string());
    let album = track
        .as_ref()
        .map(|track| track.album.clone())
        .unwrap_or_default();
    // 切歌时标题/歌手按 `duration::CONTENT`（220ms）交叉淡化，方向由上一首/下一首决定。
    root.note_track_text(&title, &artist, &album);
    let text_swap = root
        .motion
        .track_text_swap
        .as_ref()
        .filter(|swap| swap.active())
        .map(|swap| {
            (
                swap.from_title.clone(),
                swap.from_artist.clone(),
                swap.seq,
                swap.direction,
            )
        });
    let error = if !snapshot.error.is_empty() {
        language.engine_error(&snapshot.error)
    } else if let Some(text) = root.playback.error.as_deref() {
        language.engine_error(text)
    } else {
        String::new()
    };
    // 以插值后的位置画进度：快照只约 10Hz，直接用它会让进度条一跳一跳。
    let display_position = root.display_position_seconds();
    let progress = if snapshot.duration_seconds > 0.0 {
        (display_position / snapshot.duration_seconds).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };
    // 播放/暂停、静音、播放模式图标：状态切换时按 `duration::ICON`（200ms）交叉淡化。
    let playing = snapshot.playing;
    if root.motion.play_icon_shown != playing {
        root.motion.play_icon_shown = playing;
        root.motion.play_icon_seq = root.motion.play_icon_seq.wrapping_add(1);
    }
    let muted = root.settings.volume <= 0.01;
    if root.motion.mute_icon_shown != muted {
        root.motion.mute_icon_shown = muted;
        root.motion.mute_icon_seq = root.motion.mute_icon_seq.wrapping_add(1);
    }
    let mode_icon = root.queue.mode.icon();
    let mut mode_previous = None;
    if root.motion.mode_icon_shown != mode_icon {
        mode_previous = Some(root.motion.mode_icon_shown);
        root.motion.mode_icon_shown = mode_icon;
        root.motion.mode_icon_seq = root.motion.mode_icon_seq.wrapping_add(1);
    }
    let mode_seq = root.motion.mode_icon_seq;
    let volume = root.settings.volume;
    let can_open_player = track.is_some();
    let progress_fade = root.motion.hovers.get("player-progress");
    let prev_fade = root.motion.hovers.get("prev");
    let next_fade = root.motion.hovers.get("next");
    let play_fade = root.motion.hovers.get("play-toggle");
    let lyrics_fade = root.motion.hovers.get("player-lyrics");
    let mode_fade = root.motion.hovers.get("play-mode");
    let volume_fade = root.motion.hovers.get("volume");
    let queue_fade = root.motion.hovers.get("queue");

    div()
        .relative()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .h(px(theme::PLAYER_H))
        .w_full()
        .flex_none()
        .px(px(theme::space::XL))
        // 半透明磨砂底：整页色板变化会透到这一层。
        .bg(theme::player_chrome())
        .child(top_progress(root, progress, loading, progress_fade, cx))
        // 左：封面 + 标题/歌手
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(theme::space::LG))
                .w(px(360.0))
                .min_w(px(220.0))
                .flex_shrink(1.0)
                .child(if can_open_player {
                    cover_thumb(root, cx).into_any_element()
                } else {
                    track_art(theme::size::PLAYER_THUMB, 4.0).into_any_element()
                })
                .child(
                    div()
                        .id("player-track-info")
                        .flex()
                        .flex_col()
                        .min_w(px(0.0))
                        .flex_1()
                        .when(can_open_player, |this| {
                            this.cursor_pointer().on_click(cx.listener(
                                |root, _event: &ClickEvent, _window, cx| {
                                    root.open_player_view(cx);
                                },
                            ))
                        })
                        .child({
                            let style = |text: String| -> AnyElement {
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(theme::Text::Large.size())
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(text)
                                    .into_any_element()
                            };
                            let new = style(title.clone());
                            match &text_swap {
                                Some((from, _, seq, direction)) => motion::crossfade_text(
                                    "bar-title",
                                    *seq,
                                    Some(style(from.clone())),
                                    new,
                                    motion::duration::CONTENT,
                                    4.0 * direction,
                                ),
                                None => new,
                            }
                        })
                        .child({
                            let style = |text: String| -> AnyElement {
                                div()
                                    .w_full()
                                    .min_w(px(0.0))
                                    .truncate()
                                    .text_size(theme::Text::Small.size())
                                    .text_color(theme::text_muted())
                                    .child(text)
                                    .into_any_element()
                            };
                            let new = style(artist.clone());
                            match &text_swap {
                                Some((_, from, seq, direction)) => motion::crossfade_text(
                                    "bar-artist",
                                    *seq,
                                    Some(style(from.clone())),
                                    new,
                                    motion::duration::CONTENT,
                                    4.0 * direction,
                                ),
                                None => new,
                            }
                        })
                        .when(!error.is_empty(), |this| {
                            this.child(
                                div()
                                    .truncate()
                                    .text_size(theme::Text::Tiny.size())
                                    .text_color(theme::danger())
                                    .child(error),
                            )
                        }),
                ),
        )
        // 中：时间 + 传输控制
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_center()
                .gap(px(theme::space::XL))
                .flex_1()
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::Text::Small.size())
                        .text_color(theme::text_faint())
                        .child(format!(
                            "{} / {}",
                            sodam_core::audio::format_seconds(display_position),
                            snapshot.duration_label()
                        )),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::space::SM))
                        .child(transport_button(
                            "prev",
                            "skip-back",
                            prev_fade,
                            cx,
                            |root, cx| {
                                root.prev_track(cx);
                            },
                        ))
                        .child(
                            div()
                                .id("play-toggle")
                                .relative()
                                .flex()
                                .items_center()
                                .justify_center()
                                .w(px(theme::size::PLAY_BTN_W))
                                .h(px(theme::size::PLAY_BTN_H))
                                .rounded(px(theme::radius::PILL))
                                .border_1()
                                .border_color(theme::play_button_border())
                                .bg(theme::play_button())
                                .cursor_pointer()
                                .child(motion::hover_layer(
                                    "play-toggle",
                                    play_fade,
                                    theme::radius::PILL,
                                    theme::play_button_hover(),
                                ))
                                .active(|style| style.layer_scale(0.97))
                                .on_hover(Root::hover_listener(cx, "play-toggle"))
                                .on_click(cx.listener(|root, _event: &ClickEvent, _window, cx| {
                                    root.toggle_play(cx);
                                    cx.notify();
                                }))
                                .child(if loading {
                                    crate::ui::spinner::spinner(
                                        theme::ICON_LG,
                                        theme::control_emphasis_text(),
                                    )
                                    .into_any_element()
                                } else {
                                    div()
                                        .relative()
                                        .size(px(theme::ICON_LG))
                                        .child(play_icon(root, playing))
                                        .into_any_element()
                                }),
                        )
                        .child(transport_button(
                            "next",
                            "skip-forward",
                            next_fade,
                            cx,
                            |root, cx| {
                                root.next_track(cx);
                            },
                        )),
                ),
        )
        // 右：歌词入口 + 播放模式 + 音量 + 队列
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_end()
                .gap(px(theme::space::SM))
                .w(px(330.0))
                .min_w(px(250.0))
                .flex_shrink(1.0)
                .child(
                    div()
                        .id("player-lyrics")
                        .relative()
                        .flex()
                        .items_center()
                        .justify_center()
                        .h(px(40.0))
                        .min_w(px(40.0))
                        .px(px(theme::space::SM))
                        .rounded(px(theme::radius::ROW))
                        .cursor_pointer()
                        .child(motion::hover_layer(
                            "player-lyrics",
                            lyrics_fade,
                            theme::radius::ROW,
                            theme::surface_hover(),
                        ))
                        .active(|style| style.layer_scale(0.96))
                        .on_hover(Root::hover_listener(cx, "player-lyrics"))
                        .on_click(cx.listener(|root, _event: &ClickEvent, _window, cx| {
                            if root.player_view_open {
                                root.close_player_view(cx);
                            } else {
                                root.open_player_view(cx);
                            }
                        }))
                        .text_size(px(16.0))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        // 播放页打开时用强调色，让「已展开」这件事在播放栏也有反馈。
                        .text_color(if root.player_view_open {
                            theme::accent()
                        } else {
                            theme::text_muted()
                        })
                        .child(root.tr("词")),
                )
                .child(
                    icon_button_content(
                        "play-mode",
                        mode_fade,
                        div().relative().size(px(theme::ICON)).child({
                            if mode_seq == 0 {
                                svg()
                                    .path(icons::path(mode_icon))
                                    .size(px(theme::ICON))
                                    .text_color(theme::text_muted())
                                    .into_any_element()
                            } else {
                                let old = mode_previous.map(|previous| {
                                    svg()
                                        .path(icons::path(previous))
                                        .size(px(theme::ICON))
                                        .text_color(theme::text_muted())
                                        .into_any_element()
                                });
                                motion::crossfade_icon(
                                    "mode-icon",
                                    mode_seq,
                                    old,
                                    svg()
                                        .path(icons::path(mode_icon))
                                        .size(px(theme::ICON))
                                        .text_color(theme::text_muted())
                                        .into_any_element(),
                                    motion::duration::ICON,
                                )
                            }
                        }),
                    )
                    .on_hover(Root::hover_listener(cx, "play-mode"))
                    .on_click(cx.listener(
                        |root, _event: &ClickEvent, _window, cx| {
                            root.cycle_play_mode(cx);
                        },
                    )),
                )
                .child(
                    icon_button_content(
                        "volume",
                        volume_fade,
                        div().relative().size(px(theme::ICON)).child({
                            let icon_name = if volume <= 0.01 {
                                "volume-x"
                            } else {
                                "volume-2"
                            };
                            if root.motion.mute_icon_seq == 0 {
                                svg()
                                    .path(icons::path(icon_name))
                                    .size(px(theme::ICON))
                                    .text_color(theme::text_muted())
                                    .into_any_element()
                            } else {
                                let old = svg()
                                    .path(icons::path(if volume <= 0.01 {
                                        "volume-2"
                                    } else {
                                        "volume-x"
                                    }))
                                    .size(px(theme::ICON))
                                    .text_color(theme::text_muted())
                                    .into_any_element();
                                motion::crossfade_icon(
                                    "mute-icon",
                                    root.motion.mute_icon_seq,
                                    Some(old),
                                    svg()
                                        .path(icons::path(icon_name))
                                        .size(px(theme::ICON))
                                        .text_color(theme::text_muted())
                                        .into_any_element(),
                                    motion::duration::ICON,
                                )
                            }
                        }),
                    )
                    .on_hover(Root::hover_listener(cx, "volume"))
                    .on_click(cx.listener(
                        |root, _event: &ClickEvent, _window, cx| {
                            root.toggle_mute();
                            cx.notify();
                        },
                    )),
                )
                .child(volume_slider(root, cx))
                .child(
                    icon_button(
                        "queue",
                        "list-end",
                        theme::ICON,
                        theme::text_muted(),
                        queue_fade,
                    )
                    .on_hover(Root::hover_listener(cx, "queue"))
                    .on_click(cx.listener(
                        |root, _event: &ClickEvent, _window, cx| {
                            root.toggle_queue(cx);
                        },
                    )),
                ),
        )
}

pub use super::queue_drawer::QUEUE_WIDTH;
pub(crate) use super::queue_drawer::{now_playing_slot, queue_drawer, slot_of_track};
