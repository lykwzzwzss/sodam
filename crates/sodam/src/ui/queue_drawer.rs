//! 右侧队列抽屉：覆盖在内容之上的 420px 虚拟滚动侧板。

use gpui::prelude::*;
use gpui::{
    div, img, px, svg, uniform_list, AnimationExt, AnyElement, ClickEvent, Context, IntoElement,
    MouseButton, MouseDownEvent, ObjectFit,
};

use crate::app::{playing_strength, Root};
use crate::ui::motion;
use crate::ui::player_bar::{icon_button, track_art};
use crate::ui::{icons, theme};

// ---------------------------------------------------------------------------
// 右侧队列抽屉（覆盖在内容之上，宽 420）
// ---------------------------------------------------------------------------

/// 抽屉里的一行：分区标题或曲目。用**同一个高度**排布，
/// 这样可以用 `uniform_list` 虚拟化（只渲染可见的十来行）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueSlot {
    History(usize),
    NowPlaying,
    Upcoming(usize),
    Track { index: usize, playing: bool },
}

/// 队列抽屉行高（虚拟列表要求等高）。
const QUEUE_ROW_H: f32 = 64.0;

/// 队列侧板宽度；`app` 里的滑入/滑出动画和滚轮区域判断共用。
pub const QUEUE_WIDTH: f32 = 420.0;

fn queue_slots(root: &Root) -> Vec<QueueSlot> {
    let tracks = root.queue.tracks();
    let current = root.queue.index();
    let upcoming = root.queue.upcoming();
    // 「接下来」里已经列出的曲目不再进「已播放」段：往后翻过再退回时，
    // 同一首会既算历史又算接下来，抽屉里出现两行。
    let upcoming_set: std::collections::HashSet<usize> = upcoming.iter().copied().collect();
    let mut slots = Vec::new();

    if !root.playback.played_history.is_empty() {
        // 同一首可能被反复播放（列表循环两圈），「已播放」里要按曲目去重，
        // 否则它会出现两行。
        let mut seen = std::collections::HashSet::new();
        let history: Vec<usize> = root
            .playback
            .played_history
            .iter()
            .filter_map(|id| tracks.iter().position(|track| &track.id == id))
            .filter(|index| *index != current && !upcoming_set.contains(index))
            .filter(|index| seen.insert(*index))
            .collect();
        if !history.is_empty() {
            slots.push(QueueSlot::History(history.len()));
            for index in history {
                slots.push(QueueSlot::Track {
                    index,
                    playing: false,
                });
            }
        }
    }
    if current < tracks.len() {
        slots.push(QueueSlot::NowPlaying);
        slots.push(QueueSlot::Track {
            index: current,
            playing: true,
        });
    }
    if !upcoming.is_empty() {
        slots.push(QueueSlot::Upcoming(upcoming.len()));
        for index in upcoming {
            if index < tracks.len() {
                slots.push(QueueSlot::Track {
                    index,
                    playing: false,
                });
            }
        }
    }
    slots
}

/// 「正在播放」所在的行号（打开抽屉时锚定到它）。
pub(crate) fn now_playing_slot(root: &Root) -> usize {
    queue_slots(root)
        .iter()
        .position(|slot| matches!(slot, QueueSlot::NowPlaying))
        .unwrap_or(0)
}

/// 某首曲目在抽屉虚拟列表里的槽位（删除时定位幽灵行）。
pub(crate) fn slot_of_track(root: &Root, track_index: usize) -> Option<usize> {
    queue_slots(root)
        .iter()
        .position(|slot| matches!(slot, QueueSlot::Track { index, .. } if *index == track_index))
}

fn queue_section_row(title: &str) -> gpui::AnyElement {
    div()
        .w_full()
        .flex()
        .items_center()
        .h(px(QUEUE_ROW_H))
        .px(px(theme::space::XL))
        .text_size(theme::Text::Tiny.size())
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme::text_faint())
        .child(title.to_string())
        .into_any_element()
}

/// 主界面的右侧队列抽屉。
pub(crate) fn queue_drawer(root: &mut Root, cx: &mut Context<Root>) -> impl IntoElement {
    use std::sync::Arc;

    let language = root.language;
    let slots = Arc::new(queue_slots(root));
    let tracks = root.playback.queue_cache.1.clone();
    let entity = cx.entity();
    let count = slots.len();
    let total = root.queue.len();
    let now_cover = root.art.current.as_ref().map(|art| art.cover_path.clone());
    let covers = root.art.thumbs.clone();
    let ghost_covers = covers.clone();
    let hover_state = root.motion.queue_hover;
    let np_current = root.motion.now_playing_fade.current.clone();
    let np_previous = root.motion.now_playing_fade.previous.clone();
    let np_t = root.motion.now_playing_fade.progress();
    // 删除后的退出/归位动画过期后不再渲染幽灵层。
    let recent_removal = root
        .motion
        .queue_removal
        .as_ref()
        .filter(|removal| removal.at.elapsed() < motion::duration::QUEUE_REMOVAL_GUARD);
    let reflow = recent_removal.map(|removal| (removal.epoch, removal.slot));

    let list = uniform_list("queue-drawer-list", count, move |range, _window, _cx| {
        range
            .map(|slot_index| {
                let slot = slots[slot_index];
                let element: AnyElement = match slot {
                    QueueSlot::History(count) => {
                        queue_section_row(&language.textf("已播放 · {} 首", &[count.to_string()]))
                    }
                    QueueSlot::NowPlaying => queue_section_row(language.text("正在播放")),
                    QueueSlot::Upcoming(count) => {
                        queue_section_row(&language.textf("接下来 · {} 首", &[count.to_string()]))
                    }
                    QueueSlot::Track { index, playing } => {
                        let Some(track) = tracks.get(index) else {
                            return div().h(px(QUEUE_ROW_H)).into_any_element();
                        };
                        let title = track.title.clone();
                        let artist = track.artist.clone();
                        let duration = track.duration_label();
                        let entity = entity.clone();
                        let hover_entity = entity.clone();
                        // 「正在播放」高亮：旧行/新行按 `duration::PLAYING`（200ms）交叉淡化，底色和标题一起变。
                        let strength = playing_strength(
                            np_current.as_deref(),
                            np_previous.as_deref(),
                            np_t,
                            &track.id,
                        );
                        let title_color =
                            motion::mix_rgba(theme::text(), theme::accent(), strength);
                        // 队列里的每一行都用同一份 96px 缩略图；正在播放的行在全尺寸
                        // 封面先返回时用它兜底，避免刚开抽屉时只有这一行有图。
                        let cover = track
                            .id
                            .strip_prefix(sodam_core::local::LOCAL_ID_PREFIX)
                            .and_then(|path| covers.get(path).cloned().flatten())
                            .or_else(|| playing.then(|| now_cover.clone()).flatten());
                        let row = div()
                            .id(("queue-slot", slot_index))
                            .relative()
                            .w_full()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(theme::space::MD))
                            .h(px(QUEUE_ROW_H))
                            .px(px(theme::space::XL))
                            .cursor_pointer()
                            .bg(motion::with_alpha(theme::accent(), 0.18 * strength))
                            .when_some(
                                motion::row_hover_layer(
                                    "queue-row",
                                    hover_state.fade_for(slot_index),
                                    0.0,
                                    theme::surface_hover(),
                                ),
                                |this, layer| this.child(layer),
                            )
                            .on_hover(move |hovered: &bool, _window, cx: &mut gpui::App| {
                                let next = if *hovered { Some(slot_index) } else { None };
                                hover_entity.update(cx, |root, cx| {
                                    let changed = match next {
                                        Some(_) => root.motion.queue_hover.set(next),
                                        None => {
                                            root.motion.queue_hover.current == Some(slot_index)
                                                && root.motion.queue_hover.set(None)
                                        }
                                    };
                                    if changed {
                                        cx.notify();
                                    }
                                });
                            })
                            .on_click({
                                let entity = entity.clone();
                                move |_event: &ClickEvent, _window, cx: &mut gpui::App| {
                                    entity.update(cx, |root, cx| {
                                        root.close_queue_menu(cx);
                                        root.jump_in_queue(index, cx);
                                        cx.notify();
                                    });
                                }
                            })
                            .on_mouse_down(MouseButton::Right, {
                                let entity = entity.clone();
                                let track_id = track.id.clone();
                                move |event: &MouseDownEvent, _window, cx: &mut gpui::App| {
                                    let position = event.position;
                                    entity.update(cx, |root, cx| {
                                        let engine_id = root.engine.snapshot().track_id;
                                        if playing || track_id == engine_id {
                                            return;
                                        }
                                        root.open_queue_menu(index, position, cx);
                                    });
                                }
                            })
                            .child(match cover {
                                // 抽屉每次打开都会重新挂载行；这里用静态图，
                                // 不能复用列表里「首次出现淡入」的 thumb_img，
                                // 否则有歌时每次开抽屉封面都会闪一下。
                                Some(path) => div()
                                    .flex_none()
                                    .size(px(theme::size::ROW_ART))
                                    .rounded(px(4.0))
                                    .overflow_hidden()
                                    .child(img(path).size_full().object_fit(ObjectFit::Cover))
                                    .into_any_element(),
                                None => track_art(theme::size::ROW_ART, 4.0).into_any_element(),
                            })
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.0))
                                            .truncate()
                                            .text_size(theme::Text::Body.size())
                                            .font_weight(gpui::FontWeight::MEDIUM)
                                            .text_color(title_color)
                                            .child(title),
                                    )
                                    .child(
                                        div()
                                            .truncate()
                                            .text_size(theme::Text::Small.size())
                                            .text_color(theme::text_muted())
                                            .child(artist),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(px(44.0))
                                    .text_right()
                                    .text_size(theme::Text::Small.size())
                                    .text_color(theme::text_faint())
                                    .child(duration),
                            );
                        row.into_any_element()
                    }
                };
                // 删除后被删行下面的所有槽位（包括分区标题）都从旧位置滑回新位置。
                match reflow {
                    Some((epoch, removed)) if slot_index > removed => div()
                        .w_full()
                        .h(px(QUEUE_ROW_H))
                        .child(element)
                        .with_animation(
                            gpui::ElementId::Name(
                                format!("queue-reflow-{epoch}-{slot_index}").into(),
                            ),
                            motion::standard(motion::duration::QUEUE_REFLOW),
                            |this, delta| this.top(px(QUEUE_ROW_H * (1.0 - delta))),
                        )
                        .into_any_element(),
                    _ => element,
                }
            })
            .collect::<Vec<_>>()
    })
    .flex_1()
    .min_h(px(0.0))
    .scrollbar_width(px(0.0))
    .track_scroll(&root.playback.queue_scroll)
    .on_scroll_wheel(crate::app_scroll::uniform_wheel_listener(
        cx,
        "queue-drawer",
        root.playback.queue_scroll.clone(),
    ));

    let menu_tracks = root.playback.queue_cache.1.clone();
    let menu = root.playback.queue_menu.as_ref().and_then(|menu_state| {
        let track = menu_tracks.get(menu_state.index)?.clone();
        Some((menu_state.index, menu_state.position, track))
    });
    let menu_closing = root.motion.queue_menu_closing;
    let menu_seq = root.motion.queue_menu_seq;
    let drawer_close_fade = root.motion.hovers.get("drawer-close");
    let remove_fade = root.motion.hovers.get("queue-remove-item");
    // 被删行的幽灵层：停在原槽位淡出并向左滑 6px，下面的行同时上移。
    let ghost = recent_removal.map(|removal| {
        let track = &removal.track;
        let cover = track
            .id
            .strip_prefix(sodam_core::local::LOCAL_ID_PREFIX)
            .and_then(|path| ghost_covers.get(path).cloned().flatten());
        // 滚动偏移 offset().y 向下为负，换成「已滚过多少」要相加。
        let top = removal.slot as f32 * QUEUE_ROW_H + removal.scroll_top;
        div()
            .absolute()
            .top(px(top))
            .left(px(0.0))
            .w_full()
            .h(px(QUEUE_ROW_H))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(theme::space::MD))
            .px(px(theme::space::XL))
            .bg(theme::glass_panel())
            .with_animation(
                gpui::ElementId::Name(format!("queue-remove-{}", removal.epoch).into()),
                motion::standard(motion::duration::QUEUE_ROW_OUT),
                |this, delta| this.opacity(1.0 - delta).left(px(-6.0 * delta)),
            )
            .child(match cover {
                Some(path) => div()
                    .flex_none()
                    .size(px(theme::size::ROW_ART))
                    .rounded(px(4.0))
                    .overflow_hidden()
                    .child(img(path).size_full().object_fit(ObjectFit::Cover))
                    .into_any_element(),
                None => track_art(theme::size::ROW_ART, 4.0).into_any_element(),
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(0.0))
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::Text::Body.size())
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(track.title.clone()),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::Text::Small.size())
                            .text_color(theme::text_muted())
                            .child(track.artist.clone()),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(44.0))
                    .text_right()
                    .text_size(theme::Text::Small.size())
                    .text_color(theme::text_faint())
                    .child(track.duration_label()),
            )
    });
    let list_area = div()
        .relative()
        .overflow_hidden()
        .flex()
        .flex_col()
        .flex_1()
        .min_h(px(0.0))
        .w_full()
        .child(list)
        .when_some(ghost, |this, ghost| this.child(ghost));

    div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .w(px(QUEUE_WIDTH))
        .flex_none()
        .bg(theme::glass_panel())
        // 真正的 backdrop blur：把下面的页面糊成磨砂玻璃（DirectX 路径支持）。
        .backdrop_blur(px(24.0))
        .border_l_1()
        .border_color(theme::glass_highlight())
        .shadow_lg()
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(theme::space::SM))
                .h(px(theme::TOOLBAR_H))
                .flex_none()
                .px(px(theme::space::LG))
                .border_b_1()
                .border_color(theme::border())
                // 收起按钮放左边：抽屉盖住了窗口控制按钮，若也放右边，
                // 点击收起的同一位置会落到下面的「最大化」上（实测会误最大化）。
                // 图标是钝角 `›`，表示面板向右收起。
                .child(
                    icon_button(
                        "drawer-close",
                        "chevron-right-wide",
                        theme::ICON_SM,
                        theme::text_muted(),
                        drawer_close_fade,
                    )
                    .on_hover(Root::hover_listener(cx, "drawer-close"))
                    .on_click(cx.listener(
                        |root, _event: &ClickEvent, _window, cx| {
                            root.close_queue(cx);
                        },
                    )),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(theme::Text::Body.size())
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(language.textf("播放队列 · {} 首", &[total.to_string()])),
                ),
        )
        .child(list_area)
        .when_some(menu, |this, (index, position, track)| {
            let menu_el = div()
                .id("queue-menu")
                .on_mouse_down(MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .flex()
                .flex_col()
                .w(px(200.0))
                .p(px(theme::space::XS))
                .rounded(px(theme::radius::ROW))
                .bg(theme::glass_panel())
                .backdrop_blur(px(32.0))
                .border_1()
                .border_color(theme::border_strong())
                .shadow_lg()
                .child(
                    div()
                        .px(px(theme::space::MD))
                        .py(px(theme::space::XS))
                        .truncate()
                        .text_size(theme::Text::Tiny.size())
                        .text_color(theme::text_faint())
                        .child(track.title.clone()),
                )
                .child(
                    div()
                        .id("queue-remove")
                        .relative()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(theme::space::SM))
                        .h(px(40.0))
                        .px(px(theme::space::MD))
                        .rounded(px(theme::radius::ROW))
                        .cursor_pointer()
                        .child(motion::hover_layer(
                            "queue-remove-item",
                            remove_fade,
                            theme::radius::ROW,
                            theme::surface_hover(),
                        ))
                        .on_hover(Root::hover_listener(cx, "queue-remove-item"))
                        .text_size(theme::Text::Body.size())
                        .text_color(theme::text())
                        .on_click(cx.listener(move |root, _event: &ClickEvent, _window, cx| {
                            root.remove_from_queue(index, cx);
                        }))
                        .child(
                            svg()
                                .path(icons::path("x"))
                                .size(px(theme::ICON_SM))
                                .text_color(theme::text_muted()),
                        )
                        .child(root.tr("从队列移除")),
                );
            // 菜单按 `MENU_IN`（220ms）放大淡入；关闭时按 `MENU_OUT`（150ms）回缩淡出。
            let menu_el = if menu_closing {
                menu_el
                    .with_animation(
                        gpui::ElementId::Name(format!("queue-menu-out-{menu_seq}").into()),
                        motion::standard(motion::duration::MENU_OUT),
                        |this, delta| this.opacity(1.0 - delta).layer_scale(1.0 - 0.02 * delta),
                    )
                    .into_any_element()
            } else {
                menu_el
                    .with_animation(
                        gpui::ElementId::Name(format!("queue-menu-in-{menu_seq}").into()),
                        motion::standard(motion::duration::MENU_IN),
                        |this, delta| this.opacity(delta).layer_scale(0.96 + 0.04 * delta),
                    )
                    .into_any_element()
            };
            this.child(
                gpui::deferred(
                    gpui::anchored()
                        .snap_to_window()
                        .position(gpui::point(position.x, position.y))
                        .child(menu_el),
                )
                .with_priority(2),
            )
        })
}
