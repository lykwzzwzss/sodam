//! 歌词面板渲染：平滑滚动跟随、逐字/逐词扫色、立体透视与调试延迟微调条。

use gpui::prelude::*;
use gpui::{
    div, px, svg, AnimationExt, AnyElement, App, Bounds, Context, Element, ElementId,
    GlobalElementId, InspectorElementId, IntoElement, LayoutId, Pixels, Window,
};

use crate::app::{line_progress, word_span_linear, word_span_progress, Root};
use crate::ui::{icons, motion, theme};

use super::lyrics_layout::{ensure_lyrics_layout, LyricTextLine};
use super::{
    lyrics_panel_width, LyricTypography, LYRIC_BLOCK_GAP, LYRIC_ROW_PAD, TRANSLATION_SHIFT,
};

/// 歌词移动较慢，设备像素取整会让列表在减速时一格一格跳。
struct FractionalLyrics(AnyElement);

impl IntoElement for FractionalLyrics {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for FractionalLyrics {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.0.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        window.with_pixel_snapping(false, |window| {
            self.0.prepaint(window, cx);
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.paint(window, cx);
    }
}

pub(super) fn lyrics_panel(root: &mut Root, window: &Window, cx: &mut Context<Root>) -> AnyElement {
    let lyrics_seq = root.lyrics.seq;
    let Some(lyrics) = root.lyrics.data.clone() else {
        return div()
            .w(px(lyrics_panel_width(window)))
            .h_full()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(theme::space::MD))
            .child(
                svg()
                    .path(icons::path("list-music"))
                    .size(px(48.0))
                    .text_color(theme::text_faint()),
            )
            .child(
                div()
                    .text_size(theme::Text::Body.size())
                    .text_color(theme::text_muted())
                    .child(root.tr("这首歌没有内嵌歌词")),
            )
            .child(
                div()
                    .text_size(theme::Text::Small.size())
                    .text_color(theme::text_faint())
                    .child(root.tr("支持内嵌 LRC 歌词或同名 .lrc 文件")),
            )
            // 切到一首没有歌词的歌时，空态与歌词块使用同一节奏淡入。
            .with_animation(
                gpui::ElementId::Name(format!("lyrics-empty-{lyrics_seq}").into()),
                motion::standard(motion::duration::LYRIC_LOAD),
                |this, delta| this.opacity(0.15 + 0.85 * delta),
            )
            .into_any_element();
    };

    let panel_w = lyrics_panel_width(window);
    let show_translation = root.settings.lyrics_translation;
    let toggle_seq = root.lyrics.translation_seq;
    let toggle_target = f32::from(show_translation as u8);
    // 动画窗口结束后把起点对齐终点：页面重开/重绘不会重播。
    if toggle_seq > 0
        && root
            .lyrics
            .translation_at
            .is_some_and(|at| at.elapsed() >= motion::duration::LYRIC_TRANSLATION_TOGGLE)
    {
        root.lyrics.translation_from = toggle_target;
    }
    let toggle_from = if toggle_seq == 0 {
        toggle_target
    } else {
        root.lyrics.translation_from
    };
    let typo = LyricTypography::from_settings(&root.settings);
    let lyrics_blur = root.settings.lyrics_blur;
    let lyrics_staggered = root.settings.lyrics_staggered_scroll;
    let lyrics_3d = root.settings.lyrics_3d_effect;
    let continuous_sweep = root.settings.lyrics_continuous_sweep;
    ensure_lyrics_layout(root, &lyrics, lyrics_seq, panel_w, typo, window);
    let layout = root.lyrics.layout.as_ref().expect("刚刚建好");
    let has_translation = layout.has_translation;

    let synced = lyrics.synced;
    let active = root.lyrics.active;
    let prev_active = root.lyrics.prev_active;
    let prev_growth = root.lyrics.prev_growth;
    let anim_seq = root.lyrics.anim_seq;
    let translation_t = root
        .lyrics
        .switch_at
        .map(|at| motion::progress(at, motion::duration::LYRIC_TRANSLATION))
        .unwrap_or(1.0);
    let out_t = root
        .lyrics
        .switch_at
        .map(|at| motion::progress(at, motion::duration::LYRIC_OUT))
        .unwrap_or(1.0);
    let in_growth = root.lyrics.switch_at.map_or(1.0, |at| {
        motion::ease_in_out_cubic(motion::progress(at, motion::duration::LYRIC))
    });
    let out_growth = prev_growth * (1.0 - motion::ease_in_out_cubic(out_t));
    // 旧行只在换行后的退场窗口里保留「已唱完」样式；超时后切回普通样式，
    // 否则上一行会一直保持白色加粗，和上下文的层级对不上。
    let switch_recent = root
        .lyrics
        .switch_at
        .is_some_and(|at| at.elapsed() < motion::duration::LYRIC_OUT);
    let raw_position_ms = (root.display_position_seconds().max(0.0) * 1000.0).round() as u64;
    #[cfg(debug_assertions)]
    let position_ms = crate::app::apply_lyrics_offset(raw_position_ms, root.lyrics.debug_offset_ms);
    #[cfg(not(debug_assertions))]
    let position_ms = raw_position_ms.saturating_sub(crate::app::WORD_AUDIO_LATENCY_MS);
    let pending_color = theme::lyrics_pending();
    let inactive_color = theme::lyrics_inactive();
    let sung_color = theme::lyrics_sung();
    let entity = cx.entity();
    let hover_state = root.motion.lyrics_hover;
    let scroll_handle = root.lyrics.scroll.clone();
    let now = std::time::Instant::now();
    let reading = root.lyrics.hold_until.is_some_and(|until| now < until);
    let scroll_top = crate::ui::smooth_scroll::read(&scroll_handle);
    let stagger = lyrics_staggered
        .then_some(root.lyrics.scroll_stagger)
        .flatten()
        .map(|(at, delta)| (now.saturating_duration_since(at).as_secs_f32(), delta));

    // 上下留白让首行/末行也能滚到正中。用滚动句柄的实际视口高度；
    // 第一帧还没布局时用窗口高度减去顶栏和播放栏估算。
    let viewport_h = f32::from(scroll_handle.bounds().size.height);
    let viewport_h = if viewport_h > 0.0 {
        viewport_h
    } else {
        (f32::from(window.viewport_size().height) - theme::TOOLBAR_H - theme::PLAYER_H).max(0.0)
    };
    // 锚点是英文文本块中心：内容顶部留半个视口，目标偏移就是 `offsets + 英文块中心`。
    let pad = viewport_h * 0.5;

    // 视口裁剪（虚拟化）：只构建可见区域 ± 上下缓冲 240px 内的歌词行，
    // 用顶部/底部占位 div 维持精确的总滚动高度，240Hz 下大幅降低每帧 CPU 重建与布局开销。
    const OVERSCAN: f32 = 240.0;
    let total_h = layout
        .rows
        .last()
        .map(|row| row.offset + row.height)
        .unwrap_or(0.0);
    let mut visible_start = None::<usize>;
    let mut visible_end = 0usize;
    let mut rows = Vec::new();
    for (index, row) in layout.rows.iter().enumerate() {
        let row_top = pad + row.offset - scroll_top;
        let is_active = synced && active == Some(index);
        let was_active = synced && prev_active == Some(index) && switch_recent;
        let in_cull = row_top + row.height >= -OVERSCAN && row_top <= viewport_h + OVERSCAN;
        if !in_cull {
            continue;
        }
        visible_start.get_or_insert(index);
        visible_end = index + 1;
        let active_weight = if is_active {
            in_growth
        } else if was_active {
            out_growth
        } else {
            0.0
        };
        let distance = active.map(|active| active.abs_diff(index));
        let depth = distance.unwrap_or(0).min(5) as f32;
        let previous_depth = prev_active.map_or(depth, |prev| prev.abs_diff(index).min(5) as f32);
        let depth = previous_depth + (depth - previous_depth) * motion::ease_in_out_cubic(out_t);
        let visible = row_top + row.height > 0.0 && row_top < viewport_h;
        // 提前处理视口边缘的行，避免刚进入淡出区域就切换文字光栅。
        let near_view = row_top + row.height > -row.height && row_top < viewport_h + row.height;
        let shift = match (stagger, active, distance) {
            (Some((elapsed, delta)), Some(active), Some(distance)) if distance > 0 => {
                let max_shift = row.height * 0.65;
                stagger_offset(elapsed, delta, index > active, distance)
                    .clamp(-max_shift, max_shift)
            }
            _ => 0.0,
        };
        let center = row_top + row.height * 0.5 + shift - pad;
        let (scale, inset, curve) = if lyrics_3d {
            lyric_perspective(center, pad)
        } else {
            (1.0, 0.0, 0.0)
        };

        // 刚唱完的行保留整行点亮，
        // 跟着退场动画缩小，并渐变到普通歌词颜色。
        let english = if is_active {
            let wipe = line_progress(&lyrics, index, position_ms);
            let render = if continuous_sweep {
                english_wipe
            } else {
                english_word_highlight
            };
            render(
                &row.english,
                wipe,
                position_ms,
                pending_color,
                sung_color,
                typo.english_line_h(),
            )
        } else if was_active {
            english_plain(
                &row.english,
                motion::mix_rgba(sung_color, inactive_color, out_t),
                typo.english_line_h(),
            )
        } else {
            english_plain(&row.english, inactive_color, typo.english_line_h())
        };

        // 视口附近统一用 `active_size` + `layer_scale`，避免在退场结束（290ms）那帧切回
        // `base_size` 时因字高/基线差异出现末尾 1–2px 上下跳动。
        let base_scale = typo.base_size() / typo.active_size();
        let same_raster = is_active || was_active || near_view;
        let main = div()
            .w_full()
            .h(px(row.english_h))
            .flex()
            .flex_col()
            .justify_center()
            .text_size(px(if same_raster {
                typo.active_size()
            } else {
                typo.base_size()
            }))
            .font_weight(typo.weight())
            .child(english)
            .when(same_raster, |this| {
                this.layer_scale_origin(gpui::point(0.0, 0.5))
                    .layer_scale(base_scale + (1.0 - base_scale) * active_weight)
            });

        // 译文固定占英文块下方：始终保留占位，开关只改透明度和 4px 位移，
        // 英文位置与整块滚动都不动。
        let translation = if has_translation {
            let color = translation_color(is_active, was_active, distance, translation_t);
            let mut block = div()
                .w_full()
                .h(px(row.translation_h))
                .flex()
                .flex_col()
                .justify_center()
                .text_size(px(typo.translation_size()))
                .font_weight(gpui::FontWeight::NORMAL);
            for text in &row.translation {
                block = block.child(
                    div()
                        .w_full()
                        .h(px(typo.translation_line_h()))
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .text_color(color)
                        .child(text.clone()),
                );
            }
            let node = if toggle_seq == 0 {
                block.opacity(toggle_target).into_any_element()
            } else {
                block
                    .with_animation(
                        gpui::ElementId::Name(
                            format!("lyric-translation-{toggle_seq}-{index}").into(),
                        ),
                        motion::soft(motion::duration::LYRIC_TRANSLATION_TOGGLE),
                        move |this, delta| {
                            let top_from = (1.0 - toggle_from) * TRANSLATION_SHIFT;
                            let top_to = if toggle_target > 0.5 {
                                0.0
                            } else {
                                TRANSLATION_SHIFT
                            };
                            this.opacity(toggle_from + (toggle_target - toggle_from) * delta)
                                .top(px(top_from + (top_to - top_from) * delta))
                        },
                    )
                    .into_any_element()
            };
            Some(node)
        } else {
            None
        };

        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(LYRIC_BLOCK_GAP))
            .child(main);
        if let Some(translation) = translation {
            content = content.child(translation);
        }

        let fade = match distance {
            None | Some(0) => 1.0,
            _ if reading || hover_state.current == Some(index) => 0.96,
            Some(1) => 0.94,
            Some(2) => 0.78,
            _ => 0.62,
        };
        if lyrics_blur
            && visible
            && !reading
            && !is_active
            && hover_state.current != Some(index)
            && depth > 0.45
        {
            let blur_px = ((depth - 0.35).max(0.0) * 1.05 + 0.35).min(4.2);
            // 过滤掉肉眼几乎不可见的极小模糊（<0.6px），省下整帧共享离屏 RT 的降采样/升采样 pass。
            if blur_px >= 0.6 {
                content = content.blur(px(blur_px));
            }
        }
        let (effective_scale, effective_inset, effective_curve) = if lyrics_3d && near_view {
            (scale, inset, curve)
        } else {
            (1.0, 0.0, 0.0)
        };
        // 把 3D 缩进与交错位移合并到同一层 `layer_translate`，并跳过无感知的极小变换，
        // 减少 Windows D3D11 串行离屏 `push_filter` 切换次数。
        let needs_scale = lyrics_3d && near_view && (scale - 1.0).abs() > 0.002;
        let tx = effective_inset * effective_scale;
        let ty = shift + effective_curve;
        let needs_translate = tx.abs() > 0.05 || ty.abs() > 0.05;
        if needs_scale {
            content = content
                .layer_scale_origin(gpui::point(0.0, 0.5))
                .layer_scale(scale);
        }
        if needs_translate {
            content = content.layer_translate(gpui::point(px(tx), px(ty)));
        }
        let content = if is_active {
            content
                .with_animation(
                    gpui::ElementId::Name(format!("lyric-fade-in-{anim_seq}-{index}").into()),
                    motion::standard(motion::duration::LYRIC),
                    |this, delta| this.opacity(0.82 + 0.18 * delta),
                )
                .into_any_element()
        } else if was_active {
            // 退场结束时的亮度必须等于它作为普通行的目标亮度，否则 290ms 后
            // 会从 0.78 突跳到 1.0（相邻行）——看起来像亮了一下。
            content
                .with_animation(
                    gpui::ElementId::Name(format!("lyric-fade-out-{anim_seq}-{index}").into()),
                    motion::standard(motion::duration::LYRIC_OUT),
                    move |this, delta| this.opacity(1.0 - (1.0 - fade) * delta),
                )
                .into_any_element()
        } else {
            content.opacity(fade).into_any_element()
        };

        let content_h = (row.height - LYRIC_ROW_PAD * 2.0).max(1.0);
        let hover_frame = lyric_hover_frame(
            panel_w,
            content_h,
            row.english_h,
            active_weight,
            effective_scale,
            effective_inset,
            ty,
        );
        let at_ms = lyrics.lines.get(index).and_then(|line| line.at_ms);
        let hover_entity = entity.clone();
        let click_entity = entity.clone();
        let hover_pill = at_ms.and_then(|_| {
            let layer = motion::row_hover_layer(
                "lyric-row",
                hover_state.fade_for(index),
                (theme::radius::ROW * effective_scale).max(6.0),
                theme::lyrics_hover_bg(is_active),
            )?;
            Some(
                div()
                    .absolute()
                    .left(px(hover_frame.left))
                    .top(px(hover_frame.top))
                    .w(px(hover_frame.width))
                    .h(px(hover_frame.height))
                    .child(layer),
            )
        });

        rows.push(
            div()
                .id(("lyric-line", index))
                .relative()
                .w_full()
                .h(px(row.height))
                .flex()
                .flex_col()
                .justify_center()
                .when(at_ms.is_some(), |this| {
                    this.cursor_pointer()
                        .on_hover(move |hovered: &bool, _window, cx: &mut App| {
                            let next = if *hovered { Some(index) } else { None };
                            hover_entity.update(cx, |root, cx| {
                                let changed = match next {
                                    Some(_) => root.motion.lyrics_hover.set(next),
                                    None => {
                                        root.motion.lyrics_hover.current == Some(index)
                                            && root.motion.lyrics_hover.set(None)
                                    }
                                };
                                if changed {
                                    cx.notify();
                                }
                            });
                        })
                        .on_click(move |_event: &gpui::ClickEvent, _window, cx: &mut App| {
                            let Some(at_ms) = at_ms else { return };
                            click_entity.update(cx, |root, cx| {
                                // 用户主动点击歌词跳转时立刻解除滚轮跟随暂停，马上触发居中动画。
                                root.lyrics.hold_until = None;
                                root.seek_to_ms(at_ms);
                                root.lyrics.scroll_line = None;
                                root.sync_lyrics_position(cx);
                                cx.notify();
                            });
                        })
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .h(px(content_h))
                        .when_some(hover_pill, |this, pill| this.child(pill))
                        .child(
                            div()
                                .w_full()
                                .h_full()
                                .px(px(theme::space::SM))
                                .child(content),
                        ),
                )
                .into_any_element(),
        );
    }

    let (top_spacer, bottom_spacer) = match visible_start {
        Some(start) => {
            let top = layout.rows[start].offset;
            let end_row = &layout.rows[visible_end - 1];
            let bottom = (total_h - (end_row.offset + end_row.height)).max(0.0);
            (top, bottom)
        }
        None => (total_h, 0.0),
    };

    let mut panel = div()
        .w(px(panel_w))
        .min_w(px(280.0))
        .flex_shrink(1.0)
        .h_full()
        .flex()
        .flex_col();
    panel = panel.child(
        crate::app_scroll::scroll_area("lyrics-scroll", cx, scroll_handle)
            .flex()
            .flex_col()
            .flex_1()
            .min_h(px(0.0))
            .w_full()
            .fade_edges(px(48.0), px(64.0))
            .child(FractionalLyrics(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .pt(px(pad + top_spacer))
                    .pb(px(pad + bottom_spacer))
                    .children(rows)
                    .into_any_element(),
            )),
    );
    #[cfg(debug_assertions)]
    {
        let debug_offset_ms = root.lyrics.debug_offset_ms;
        panel = panel.child(lyrics_debug_offset_bar(debug_offset_ms, cx));
    }
    panel
        // 换歌（歌词重新加载）时整块淡入，避免上一首的歌词瞬间换成下一首。
        .with_animation(
            gpui::ElementId::Name(format!("lyrics-panel-{lyrics_seq}").into()),
            motion::standard(motion::duration::LYRIC_LOAD),
            |this, delta| this.opacity(0.15 + 0.85 * delta),
        )
        .into_any_element()
}

/// 调试构建专用栏：实时拖动或微调歌词延迟（-300ms .. +800ms），不写入配置文件。
#[cfg(debug_assertions)]
fn lyrics_debug_offset_bar(offset_ms: i64, cx: &mut Context<Root>) -> AnyElement {
    const MIN_MS: i64 = -300;
    const MAX_MS: i64 = 800;
    const TRACK_W: f32 = 180.0;
    let ratio = ((offset_ms - MIN_MS) as f32 / (MAX_MS - MIN_MS) as f32).clamp(0.0, 1.0);
    let fill_w = (TRACK_W * ratio).clamp(0.0, TRACK_W);
    let thumb_left = (fill_w - 6.0).clamp(0.0, TRACK_W - 12.0);
    let entity = cx.entity();

    let step_btn = |id: &'static str, label: &'static str, delta: i64| {
        let e = entity.clone();
        div()
            .id(id)
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(theme::radius::ROW))
            .text_size(theme::Text::Small.size())
            .text_color(theme::text_muted())
            .cursor_pointer()
            .hover(|s| s.bg(theme::surface_hover()).text_color(theme::text()))
            .on_click(move |_: &gpui::ClickEvent, _window, cx: &mut App| {
                e.update(cx, |root, cx| {
                    root.lyrics.debug_offset_ms =
                        (root.lyrics.debug_offset_ms + delta).clamp(MIN_MS, MAX_MS);
                    cx.notify();
                });
            })
            .child(label)
    };

    let track_entity = entity.clone();
    let track_drag_entity = entity.clone();
    let canvas_entity = entity.clone();
    let track = div()
        .id("lyrics-debug-offset-track")
        .relative()
        .w(px(TRACK_W))
        .h(px(20.0))
        .flex()
        .items_center()
        .cursor_pointer()
        .on_mouse_down(
            gpui::MouseButton::Left,
            move |event: &gpui::MouseDownEvent, _window, cx: &mut App| {
                let x = f32::from(event.position.x);
                track_entity.update(cx, |root, cx| {
                    if let Some(left) = root.lyrics.debug_track_left {
                        let r = ((x - left) / TRACK_W).clamp(0.0, 1.0);
                        let raw = MIN_MS as f32 + r * (MAX_MS - MIN_MS) as f32;
                        root.lyrics.debug_offset_ms = ((raw / 5.0).round() as i64) * 5;
                        cx.notify();
                    }
                });
            },
        )
        .on_mouse_move(move |event: &gpui::MouseMoveEvent, _window, cx: &mut App| {
            if !event.dragging() {
                return;
            }
            let x = f32::from(event.position.x);
            track_drag_entity.update(cx, |root, cx| {
                if let Some(left) = root.lyrics.debug_track_left {
                    let r = ((x - left) / TRACK_W).clamp(0.0, 1.0);
                    let raw = MIN_MS as f32 + r * (MAX_MS - MIN_MS) as f32;
                    root.lyrics.debug_offset_ms = ((raw / 5.0).round() as i64) * 5;
                    cx.notify();
                }
            });
        })
        .child(
            gpui::canvas(
                move |bounds, _window, cx| {
                    let left = f32::from(bounds.origin.x);
                    canvas_entity.update(cx, |root, _cx| {
                        root.lyrics.debug_track_left = Some(left);
                    });
                },
                |_bounds, _, _window, _cx| {},
            )
            .absolute()
            .inset_0(),
        )
        .child(
            div()
                .w(px(TRACK_W))
                .h(px(4.0))
                .rounded(px(theme::radius::PILL))
                .bg(theme::surface_hover()),
        )
        .child(
            div()
                .absolute()
                .left(px(0.0))
                .w(px(fill_w))
                .h(px(4.0))
                .rounded(px(theme::radius::PILL))
                .bg(theme::accent()),
        )
        .child(
            div()
                .absolute()
                .left(px(thumb_left))
                .w(px(12.0))
                .h(px(12.0))
                .rounded(px(theme::radius::PILL))
                .bg(theme::text()),
        );

    let reset_entity = cx.entity();
    div()
        .w_full()
        .pb(px(theme::space::SM))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
        .gap(px(6.0))
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.0))
                .px(px(10.0))
                .py(px(4.0))
                .rounded(px(theme::radius::PILL))
                .bg(theme::surface_elevated())
                .border_1()
                .border_color(theme::border())
                .child(step_btn("dbg-off-m50", "-50", -50))
                .child(step_btn("dbg-off-m10", "-10", -10))
                .child(track)
                .child(step_btn("dbg-off-p10", "+10", 10))
                .child(step_btn("dbg-off-p50", "+50", 50))
                .child(
                    div()
                        .id("dbg-off-reset")
                        .min_w(px(58.0))
                        .px(px(6.0))
                        .py(px(2.0))
                        .rounded(px(theme::radius::ROW))
                        .text_size(theme::Text::Small.size())
                        .text_color(theme::text())
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::surface_hover()))
                        .on_click(move |_: &gpui::ClickEvent, _window, cx: &mut App| {
                            reset_entity.update(cx, |root, cx| {
                                root.lyrics.debug_offset_ms = 0;
                                cx.notify();
                            });
                        })
                        .child(format!("{offset_ms:+}ms")),
                ),
        )
        .into_any_element()
}

/// 译文颜色：当前行柔和变亮，离开的行同步变暗，远处的行更暗。
fn translation_color(
    is_active: bool,
    was_active: bool,
    distance: Option<usize>,
    t: f32,
) -> gpui::Rgba {
    let dim = theme::lyrics_translation();
    let bright = theme::lyrics_translation_active();
    if is_active {
        motion::mix_rgba(dim, bright, t)
    } else if was_active {
        motion::mix_rgba(bright, dim, t)
    } else if distance.is_some_and(|distance| distance <= 1) {
        dim
    } else {
        theme::lyrics_translation_faint()
    }
}

/// 普通歌词行：预先拆好的多行文本，每行整段排版（保留字距与标点），不换行、不截断。
fn english_plain(lines: &[LyricTextLine], color: gpui::Rgba, line_h: f32) -> AnyElement {
    let mut block = div().w_full().flex().flex_col();
    for line in lines {
        block = block.child(
            div()
                .w_full()
                .h(px(line_h))
                .flex()
                .items_center()
                .overflow_hidden()
                .child(div().flex_none().text_color(color).child(line.text.clone())),
        );
    }
    block.into_any_element()
}

/// 逐字/逐词高亮：有 `.ttml` 真实时间轴时直通每个字的 `(start_ms, end_ms)`
/// （带输出延迟补偿与 smoothstep 过渡）；普通行级 LRC 回退到按权重推算。
fn english_word_highlight(
    lines: &[LyricTextLine],
    wipe: f32,
    position_ms: u64,
    pending_color: gpui::Rgba,
    sung_color: gpui::Rgba,
    line_h: f32,
) -> AnyElement {
    let total: f32 = lines
        .iter()
        .flat_map(|line| line.tokens.iter())
        .map(|token| token.weight)
        .sum::<f32>()
        .max(1.0);
    let mut cumulative = 0.0;
    let mut block = div().w_full().flex().flex_col();
    for line in lines {
        let mut row = div()
            .w_full()
            .h(px(line_h))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden();
        for (ti, token) in line.tokens.iter().enumerate() {
            let eased = if let Some(times) = line.token_times.as_deref() {
                let (st, en) = times[ti];
                word_span_progress(st, en, position_ms)
            } else {
                let p = token_wipe_progress(wipe, cumulative, token.weight, total);
                cumulative += token.weight;
                p
            };
            row = row.child(
                div()
                    .flex_none()
                    .text_color(motion::mix_rgba(pending_color, sung_color, eased))
                    .child(token.text.clone()),
            );
        }
        block = block.child(row);
    }
    block.into_any_element()
}

fn token_wipe_progress(wipe: f32, cumulative: f32, weight: f32, total: f32) -> f32 {
    let total = total.max(1.0);
    let start = cumulative / total;
    let end_fraction = (cumulative + weight) / total;
    let span = (end_fraction - start).max(1e-6);
    let raw = ((wipe - start) / span).clamp(0.0, 1.0);
    // smoothstep：字的亮度在进入/离开时都有一段柔和的过渡。
    raw * raw * (3.0 - 2.0 * raw)
}

/// 连续扫色：有 `.ttml` 真实时间轴时按每个词的实测前缀像素宽度推进（消除宽窄字母错位）；
/// 普通行级 LRC 回退到整行匀速扫色。保留字距和连字，0 个离屏 filter。
fn english_wipe(
    lines: &[LyricTextLine],
    wipe: f32,
    position_ms: u64,
    pending_color: gpui::Rgba,
    sung_color: gpui::Rgba,
    line_h: f32,
) -> AnyElement {
    let mut remaining = lines.iter().map(|line| line.width).sum::<f32>() * wipe;
    let mut block = div().w_full().flex().flex_col();
    for line in lines {
        let sung_width = if let (Some(times), Some(ends)) =
            (line.token_times.as_deref(), line.token_ends.as_deref())
        {
            let mut prev_end = 0.0f32;
            let mut w = 0.0f32;
            for ((st, en), &end_x) in times.iter().zip(ends.iter()) {
                let frac = word_span_linear(*st, *en, position_ms);
                if frac <= 0.0 {
                    w = prev_end;
                    break;
                }
                if frac < 1.0 {
                    w = prev_end + (end_x - prev_end) * frac;
                    break;
                }
                w = end_x;
                prev_end = end_x;
            }
            w.clamp(0.0, line.width)
        } else {
            let w = remaining.clamp(0.0, line.width);
            remaining -= line.width;
            w
        };
        let complete = sung_width >= line.width;
        let text = |color| {
            div()
                .flex_none()
                .whitespace_nowrap()
                .text_color(color)
                .child(line.text.clone())
        };
        let mut row = div()
            .relative()
            .w_full()
            .h(px(line_h))
            .flex()
            .flex_row()
            .items_center()
            .overflow_hidden()
            .child(text(if complete { sung_color } else { pending_color }));
        if !complete && sung_width > 0.0 {
            let feather = sung_width.min(line.width - sung_width).min(14.0);
            row = row.child(
                div()
                    .absolute()
                    .top(px(0.0))
                    .left(px(0.0))
                    .w(px(sung_width))
                    .h_full()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .fade_sides(px(0.0), px(feather))
                    .child(text(sung_color)),
            );
        }
        block = block.child(row);
    }
    block.into_any_element()
}

/// 使用与歌词软弹簧（k=95, ω≈9.75）同频的临界阻尼级联偏移，保持柔和弹性同时在末尾干净落稳。
fn stagger_offset(elapsed: f32, scroll_delta: f32, is_below: bool, distance: usize) -> f32 {
    const OMEGA: f32 = 9.75;
    const STEP_BELOW: f32 = 0.044;
    const STEP_ABOVE: f32 = 0.022;
    const MAX_DELAY: f32 = 0.22;
    if scroll_delta == 0.0 || distance == 0 || elapsed <= 0.0 {
        return 0.0;
    }
    let delay_step = if is_below { STEP_BELOW } else { STEP_ABOVE };
    let delay = (delay_step * distance.min(6) as f32).min(MAX_DELAY);
    // 远距离（>6 行）平滑衰减而不是在 6→7 处突降为 0，避免高屏/小字号下相邻行断层重叠。
    let far_fade = if distance <= 6 {
        1.0
    } else {
        (1.0 - (distance - 6) as f32 * 0.25).max(0.0)
    };
    let lag_scale = if is_below { 1.0 } else { 0.38 } * far_fade;
    let spring_progress = |t: f32| -> f32 {
        if t <= 0.0 {
            0.0
        } else {
            1.0 - (1.0 + OMEGA * t) * (-OMEGA * t).exp()
        }
    };
    let tail_fade = 1.0 - ((elapsed - 0.68) / 0.16).clamp(0.0, 1.0);
    let diff = (spring_progress(elapsed) - spring_progress(elapsed - delay)) * tail_fade;
    scroll_delta * diff * lag_scale
}

/// 非当前行相对当前行的悬停底框宽度比例（不开立体时与 0.77 字号比例匹配）。
const INACTIVE_HOVER_WIDTH_RATIO: f32 = 0.80;

#[derive(Clone, Copy, Debug, PartialEq)]
struct LyricHoverFrame {
    left: f32,
    top: f32,
    width: f32,
    height: f32,
}

/// 计算单行歌词「虚选中」背景框的几何尺寸，随当前行字号比例、立体缩进、景深缩放
/// 以及纵向偏移（3D 曲率位移 + 交错滚动位移）同步，保证悬停高亮严格贴合变换后的歌词块而不错位。
fn lyric_hover_frame(
    panel_w: f32,
    content_h: f32,
    english_h: f32,
    active_weight: f32,
    scale: f32,
    inset: f32,
    offset_y: f32,
) -> LyricHoverFrame {
    const PILL_PAD_Y: f32 = 7.0;
    let active_weight = active_weight.clamp(0.0, 1.0);
    let scale = scale.max(0.1);
    let width_ratio =
        INACTIVE_HOVER_WIDTH_RATIO + (1.0 - INACTIVE_HOVER_WIDTH_RATIO) * active_weight;
    let left = (inset * scale).max(0.0);
    let max_width = (panel_w - left).max(0.0);
    let width = (panel_w * width_ratio * scale)
        .min(max_width)
        .max(120.0_f32.min(max_width));

    let origin_y = content_h * 0.5;
    let top_trim = english_h * 0.08 * (1.0 - active_weight);
    let raw_top = -PILL_PAD_Y + top_trim;
    let raw_bottom = content_h + PILL_PAD_Y;
    let top = origin_y + (raw_top - origin_y) * scale + offset_y;
    let bottom = origin_y + (raw_bottom - origin_y) * scale + offset_y;
    let height = (bottom - top).max(20.0);

    LyricHoverFrame {
        left,
        top,
        width,
        height,
    }
}

/// 按行在视口中的实际位置投影，滚动过程中深度随位置连续变化。
fn lyric_perspective(center: f32, half_height: f32) -> (f32, f32, f32) {
    let distance = (center.abs() / half_height.max(1.0)).min(1.0);
    let scale = 1.0 / (1.0 + 0.42 * distance.powf(1.3));
    let depth = 1.0 - scale;
    (
        scale,
        depth * 124.0,
        -center.clamp(-half_height, half_height) * depth * 0.30,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::lyric_tokens;

    #[test]
    fn word_highlights_match_original_smoothstep_per_token() {
        let tokens = lyric_tokens("远方 hello");
        let total: f32 = tokens.iter().map(|t| t.weight).sum();

        assert_eq!(token_wipe_progress(0.0, 0.0, tokens[0].weight, total), 0.0);
        let mid = (tokens[0].weight * 0.5) / total;
        assert!(
            (token_wipe_progress(mid, 0.0, tokens[0].weight, total) - 0.5).abs() < 1e-4,
            "单字中点应为 0.5 平滑过渡值"
        );
        assert_eq!(token_wipe_progress(1.0, 0.0, tokens[0].weight, total), 1.0);
    }

    #[test]
    fn stagger_follows_actual_scroll_and_far_lines_release_later() {
        assert_eq!(stagger_offset(0.0, 80.0, true, 3), 0.0);
        assert_eq!(stagger_offset(0.1, 0.0, true, 3), 0.0);
        assert!(stagger_offset(0.14, 80.0, true, 3) > stagger_offset(0.14, 80.0, true, 1));
        assert_eq!(stagger_offset(0.85, 80.0, true, 6), 0.0);
    }

    #[test]
    fn perspective_keeps_center_full_size_and_recovers_symmetrically() {
        assert_eq!(lyric_perspective(0.0, 400.0), (1.0, 0.0, 0.0));
        let above = lyric_perspective(-400.0, 400.0);
        let below = lyric_perspective(400.0, 400.0);
        assert!(above.0 < 0.75 && above.1 > 30.0);
        assert_eq!(above, (below.0, below.1, -below.2));
    }

    #[test]
    fn lyric_hover_frame_distinguishes_active_and_tracks_3d_perspective() {
        // 不开立体：当前行更宽，其余行保持完全一致的宽度与高度。
        let active_2d = lyric_hover_frame(560.0, 64.0, 38.0, 1.0, 1.0, 0.0, 0.0);
        let near_2d = lyric_hover_frame(560.0, 64.0, 38.0, 0.0, 1.0, 0.0, 0.0);
        let far_2d = lyric_hover_frame(560.0, 64.0, 38.0, 0.0, 1.0, 0.0, 0.0);
        assert!(active_2d.width > near_2d.width);
        assert_eq!(near_2d, far_2d);
        assert_eq!(active_2d.left, 0.0);
        assert_eq!(near_2d.left, 0.0);

        // 开启立体：越远缩放越小、左缩进越大，虚选中越窄且左缘与纵向曲率偏移紧跟文本。
        let near_3d = lyric_hover_frame(560.0, 64.0, 38.0, 0.0, 0.94, 7.5, -4.0);
        let far_3d = lyric_hover_frame(560.0, 64.0, 38.0, 0.0, 0.72, 34.7, -26.0);
        let far_3d_unshifted = lyric_hover_frame(560.0, 64.0, 38.0, 0.0, 0.72, 34.7, 0.0);
        assert!(near_2d.width > near_3d.width);
        assert!(near_3d.width > far_3d.width);
        assert!((far_3d.left - 34.7 * 0.72).abs() < 1e-4);
        assert!(far_3d.height < near_3d.height);
        assert!((far_3d.top - (far_3d_unshifted.top - 26.0)).abs() < 1e-4);
    }
}
