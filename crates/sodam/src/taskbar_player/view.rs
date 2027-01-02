//! 任务栏快捷播控的播放条（无边框融入任务栏，双行大气排版）。
//!
//! 只读 `Root` 的状态、把点击转发成 Root 的动作；窗口显隐由宿主层负责。
//! 不建播放引擎、不重新解析封面——封面直接用主界面已经缓存的缩略图。
//!
//! 布局对标汽水音乐并加入 SodaM 独家优化：
//! - 无系统边框，几乎吃满任务栏高度（36px 圆角封面 + 36px 双行信息区）
//! - 上行副色小字常驻歌名；下行主色加粗在播放时显示真·逐字点亮歌词
//!   （优先复用 `.ttml` 逐字时间轴，长句平滑滚动、切行上滑淡入），暂停/无歌词回退歌手
//! - 封面+文字区底部附带 2px 专辑主题色极细实时进度条
//! - 右侧实心播控大图标 + 中间圆角胶囊主播放键（与主窗口底栏统一）

use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::prelude::*;
use gpui::AnimationExt;
use gpui::{
    div, px, svg, AnyElement, App, ClickEvent, Context, ElementId, Entity, IntoElement, Render,
    Subscription, Window,
};

#[cfg(debug_assertions)]
use crate::app::apply_lyrics_offset;
#[cfg(not(debug_assertions))]
use crate::app::WORD_AUDIO_LATENCY_MS;
use crate::app::{line_progress, lyric_tokens, word_span_progress, Root};
use crate::ui::{icons, motion, theme};
use sodam_core::log_outlet::{log_event, LogLevel, LogTopic};
use sodam_core::lyrics::LyricWord;

/// 播放条显隐的淡入淡出时长：复用 `motion::duration::TASKBAR_FADE`。
const FADE: Duration = motion::duration::TASKBAR_FADE;
/// 封面与圆角（逻辑像素）：在 46px 高的任务栏窗口内上下留 4px，视觉饱满且圆角清晰。
const COVER: f32 = 38.0;
const COVER_RADIUS: f32 = 8.0;
/// 播控按钮尺寸：左右上一首/下一首 36×36，中间播放/暂停 50×38 胶囊主按钮。
const SIDE_BTN: f32 = 36.0;
const SIDE_ICON: f32 = 18.0;
const PLAY_BTN_W: f32 = 50.0;
const PLAY_BTN_H: f32 = 38.0;
const PLAY_ICON: f32 = 20.0;
const BUTTON_GAP: f32 = 6.0;
/// 整体与区域内边距 / 间距。
const PAD_X: f32 = 6.0;
const OPEN_PAD_X: f32 = 5.0;
const GAP: f32 = 10.0;
/// 双行信息区：总高 38px，与封面严格上下齐平。
const TITLE_SIZE: f32 = 12.5;
const TITLE_LINE_H: f32 = 16.0;
const LYRIC_SIZE: f32 = 15.5;
const LYRIC_LINE_H: f32 = 22.0;
/// 信息区固定宽度：约容纳 11~12 个汉字，长句在内部平滑横向滚动。
const TEXT_W: f32 = 180.0;
/// 播放条总宽 = 左右留白 + 封面/文字点击区 + 间距 + 控制组。
pub(crate) const BAR_WIDTH: f32 = PAD_X * 2.0
    + (OPEN_PAD_X * 2.0 + COVER + GAP + TEXT_W)
    + GAP
    + (SIDE_BTN * 2.0 + PLAY_BTN_W + BUTTON_GAP * 2.0);
/// 长句横向滚动速度与开始前的停顿。
const MARQUEE_SPEED: f32 = 28.0;
const MARQUEE_HOLD: f32 = 0.7;

pub(crate) struct TaskbarPlayerView {
    root: Entity<Root>,
    _root_events: Subscription,
    snapshot: Snapshot,
    /// 上一行内容、样式与当时的滚动位置，用于交叉淡化。
    line_previous: Option<LineSnapshot>,
    line_changed_at: Option<Instant>,
    line_seq: u64,
    cover: motion::CoverFade,
    /// 首帧还没读过 Root：建窗发生在 Root 的更新里，不能直接读。
    dirty: bool,
    /// 宿主通知的显隐状态；变化时做 250ms 淡入淡出。
    visible: bool,
    fade_from: f32,
    fade_seq: u64,
    fade_started: Option<Instant>,
    /// 三个播控按钮的悬停淡入淡出（160ms，和顶栏同一套）。
    hover: [motion::HoverFade; 3],
    /// 封面+文字区的悬停淡入淡出。
    open_hover: motion::HoverFade,
    /// 当前下行实际排版宽度；超过 `TEXT_W` 才滚动。
    text_width: f32,
    measured_line: Option<String>,
    /// 当前横向滚动偏移。
    scroll: f32,
}

#[derive(Clone)]
struct LineSnapshot {
    text: String,
    is_lyric: bool,
    width: f32,
    scroll: f32,
}

/// 渲染需要的字段快照：只有这些变了才触发过渡动画。
#[derive(Clone, Default, PartialEq)]
struct Snapshot {
    track_id: String,
    /// 上行副信息：常驻歌名（无曲目时为 SodaM）。
    title: String,
    /// 下行主信息：播放时为当前歌词（无歌词回退歌手/歌名），暂停时为歌手/状态。
    line: String,
    /// 下行是否为实时歌词（开启逐字点亮与长句滚动）。
    is_lyric: bool,
    /// 逐字时间轴（`.ttml` 歌词存在时启用精准逐字点亮）。
    words: Option<Vec<LyricWord>>,
    /// 已补偿的当前播放位置（毫秒），配合 `words` 做逐字点亮。
    position_ms: u64,
    /// 无逐字时间轴时的行级进度（0.0~1.0）。
    wipe: f32,
    /// 当前曲目播放进度（0.0~1.0），用于底部极细微光进度条。
    progress: f32,
    cover: Option<PathBuf>,
    playing: bool,
}

impl TaskbarPlayerView {
    pub(crate) fn new(cx: &mut Context<Self>, root: Entity<Root>) -> Self {
        let _root_events = cx.observe(&root, |this, root, cx| {
            let next = read_snapshot(root.read(cx));
            let changed = this.dirty || next != this.snapshot;
            this.apply(next);
            if changed {
                cx.notify();
            }
        });
        Self {
            root,
            _root_events,
            snapshot: Snapshot::default(),
            line_previous: None,
            line_changed_at: None,
            line_seq: 0,
            cover: motion::CoverFade::default(),
            dirty: true,
            // 先全透明建窗；宿主把位置定准后再 set_visible(true) 淡入。
            visible: false,
            fade_from: 0.0,
            fade_seq: 1,
            fade_started: Some(Instant::now()),
            hover: [motion::HoverFade::default(); 3],
            open_hover: motion::HoverFade::default(),
            text_width: 0.0,
            measured_line: None,
            scroll: 0.0,
        }
    }

    /// 宿主通知显隐：返回是否有变化。中断时的起点取当前进度，不跳回端点。
    pub(crate) fn set_visible(&mut self, visible: bool) -> bool {
        if self.visible == visible {
            return false;
        }
        log_event(
            LogLevel::Debug,
            LogTopic::App,
            "taskbar_view_visible",
            &[("visible", if visible { "true" } else { "false" })],
        );
        self.fade_from = self.current_opacity();
        self.visible = visible;
        self.fade_seq = self.fade_seq.wrapping_add(1);
        self.fade_started = Some(Instant::now());
        true
    }

    fn current_opacity(&self) -> f32 {
        let target = if self.visible { 1.0 } else { 0.0 };
        let Some(started) = self.fade_started else {
            return target;
        };
        let t = (started.elapsed().as_secs_f32() / FADE.as_secs_f32()).clamp(0.0, 1.0);
        self.fade_from + (target - self.fade_from) * t
    }

    /// 应用一份新快照：只有关键字段真的变了才触发过渡。
    fn apply(&mut self, next: Snapshot) {
        if !self.dirty {
            if self.snapshot.line != next.line {
                log_event(
                    LogLevel::Debug,
                    LogTopic::App,
                    "taskbar_line",
                    &[
                        ("from", self.snapshot.line.as_str()),
                        ("to", next.line.as_str()),
                    ],
                );
            }
            if self.snapshot.playing != next.playing {
                log_event(
                    LogLevel::Debug,
                    LogTopic::App,
                    "taskbar_playing",
                    &[("playing", if next.playing { "true" } else { "false" })],
                );
            }
            if self.snapshot.cover != next.cover {
                log_event(
                    LogLevel::Debug,
                    LogTopic::App,
                    "taskbar_cover",
                    &[(
                        "has_cover",
                        if next.cover.is_some() {
                            "true"
                        } else {
                            "false"
                        },
                    )],
                );
            }
        }
        if self.dirty {
            self.line_changed_at = Some(Instant::now());
        } else if self.snapshot.line != next.line {
            self.line_previous = Some(LineSnapshot {
                text: self.snapshot.line.clone(),
                is_lyric: self.snapshot.is_lyric,
                width: self.text_width,
                scroll: self.scroll,
            });
            self.line_changed_at = Some(Instant::now());
            self.line_seq = self.line_seq.wrapping_add(1);
            self.scroll = 0.0;
        }
        if self.snapshot.cover != next.cover {
            self.cover.update(next.cover.clone());
        }
        self.snapshot = next;
        self.dirty = false;
    }
}

impl Render for TaskbarPlayerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dirty {
            // 首帧在 Root 的更新里渲染，直接读会撞 double lease；推迟一拍补数据。
            self.dirty = false;
            let this = cx.entity().downgrade();
            window.defer(cx, move |_window, cx| {
                let _ = this.update(cx, |this, cx| {
                    let next = read_snapshot(this.root.read(cx));
                    this.apply(next);
                    cx.notify();
                });
            });
        }

        // 播放中且可见时每帧读一次位置：逐字点亮、长句滚动与底部进度条都同步推进。
        if self.visible && self.snapshot.playing {
            let next = read_snapshot(self.root.read(cx));
            self.apply(next);
            if self.snapshot.is_lyric {
                if self.measured_line.as_deref() != Some(self.snapshot.line.as_str()) {
                    self.text_width = measure_text(
                        window,
                        &self.snapshot.line,
                        LYRIC_SIZE,
                        gpui::FontWeight::SEMIBOLD,
                    );
                    self.measured_line = Some(self.snapshot.line.clone());
                }
                let overflow = (self.text_width - TEXT_W).max(0.0);
                let elapsed = self
                    .line_changed_at
                    .map(|at| at.elapsed())
                    .unwrap_or_default();
                self.scroll = marquee_offset(overflow, elapsed);
            } else {
                self.text_width = 0.0;
                self.measured_line = None;
                self.scroll = 0.0;
            }
            window.request_animation_frame();
        } else if !self.snapshot.playing {
            self.text_width = 0.0;
            self.measured_line = None;
            self.scroll = 0.0;
        }

        let playing = self.snapshot.playing;
        let has_track = !self.snapshot.track_id.is_empty();
        let light_bar = matches!(
            window.appearance(),
            gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight
        );
        // 首次定位前窗口是全透明的：这期间不要接收点击，
        // 否则用户点任务栏空白处可能误触一个看不见的播控。
        let interactive = has_track && self.visible;
        let cover = self.cover_layers(light_bar);
        let line = self.line_layer(window, light_bar);

        let title_fg = if light_bar {
            theme::rgba(18, 18, 22, 0.58)
        } else {
            theme::rgba(255, 255, 255, 0.62)
        };
        let open_hover_bg = if light_bar {
            theme::rgba(0, 0, 0, 0.06)
        } else {
            theme::rgba(255, 255, 255, 0.08)
        };

        let controls = div()
            .flex()
            .flex_none()
            .flex_row()
            .items_center()
            .gap(px(BUTTON_GAP))
            .child(self.side_button(
                0,
                "taskbar-prev",
                "skip-back-fill",
                !interactive,
                light_bar,
                cx,
                |root, cx| root.prev_track(cx),
            ))
            .child(self.play_button(
                1,
                "taskbar-toggle",
                if playing { "pause-fill" } else { "play-fill" },
                !interactive,
                light_bar,
                cx,
                |root, cx| root.toggle_play(cx),
            ))
            .child(self.side_button(
                2,
                "taskbar-next",
                "skip-forward-fill",
                !interactive,
                light_bar,
                cx,
                |root, cx| root.next_track(cx),
            ));

        // 双行文字区：上行歌名（副色），下行逐字歌词 / 歌手（主色加粗），总高 36px 与封面齐平。
        let text_col = div()
            .flex()
            .flex_col()
            .justify_center()
            .flex_none()
            .w(px(TEXT_W))
            .h(px(COVER))
            .child(
                div()
                    .w(px(TEXT_W))
                    .h(px(TITLE_LINE_H))
                    .truncate()
                    .text_size(px(TITLE_SIZE))
                    .line_height(px(TITLE_LINE_H))
                    .font_weight(gpui::FontWeight::NORMAL)
                    .text_color(title_fg)
                    .child(self.snapshot.title.clone()),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(TEXT_W))
                    .h(px(LYRIC_LINE_H))
                    .child(line),
            );

        // 独家优化：极细专辑主题色播放进度条，贴在封面+文字点击区最底部，克制又实用。
        let progress_track_w = COVER + GAP + TEXT_W;
        let progress_fill_w = (progress_track_w * self.snapshot.progress.clamp(0.0, 1.0)).max(0.0);
        let track_bg = if light_bar {
            theme::rgba(0, 0, 0, 0.08)
        } else {
            theme::rgba(255, 255, 255, 0.10)
        };
        let mut accent_fill = theme::accent();
        accent_fill.a = if light_bar { 0.85 } else { 0.82 };

        let mut open_area = div()
            .id("taskbar-open")
            .relative()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GAP))
            .flex_none()
            .h_full()
            .px(px(OPEN_PAD_X))
            .rounded(px(8.0))
            .cursor_pointer()
            .child(motion::hover_layer(
                "taskbar-open",
                self.open_hover,
                8.0,
                open_hover_bg,
            ))
            .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                if this.open_hover.hovered != *hovered {
                    this.open_hover.hovered = *hovered;
                    this.open_hover.seq = this.open_hover.seq.wrapping_add(1);
                    cx.notify();
                }
            }))
            .on_click(cx.listener(|this, _event: &ClickEvent, _window, cx| {
                if this.visible {
                    this.activate_main(cx);
                }
            }))
            .child(
                div()
                    .relative()
                    .flex_none()
                    .size(px(COVER))
                    .rounded(px(COVER_RADIUS))
                    .overflow_hidden()
                    .children(cover),
            )
            .child(text_col);

        if has_track && self.snapshot.progress > 0.0 {
            open_area = open_area.child(
                div()
                    .absolute()
                    .bottom(px(0.0))
                    .left(px(OPEN_PAD_X))
                    .w(px(progress_track_w))
                    .h(px(2.0))
                    .rounded_full()
                    .bg(track_bg)
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(px(progress_fill_w))
                            .rounded_full()
                            .bg(accent_fill),
                    ),
            );
        }

        let bar = div()
            .size_full()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(GAP))
            .px(px(PAD_X))
            .child(open_area)
            .child(controls);

        // 显隐淡入淡出：窗口本身由宿主显示/隐藏，这里只动内容透明度。
        let target = if self.visible { 1.0 } else { 0.0 };
        match self.fade_started {
            Some(started) if started.elapsed() < FADE => {
                let from = self.fade_from;
                bar.with_animation(
                    ElementId::Name(format!("taskbar-fade-{}", self.fade_seq).into()),
                    motion::standard(FADE),
                    move |this, delta| this.opacity(from + (target - from) * delta),
                )
                .into_any_element()
            }
            _ => bar.opacity(target).into_any_element(),
        }
    }
}

impl TaskbarPlayerView {
    fn cover_layers(&self, light_bar: bool) -> Vec<AnyElement> {
        let placeholder_bg = if light_bar {
            theme::rgba(0, 0, 0, 0.06)
        } else {
            theme::rgba(255, 255, 255, 0.10)
        };
        let placeholder_fg = if light_bar {
            theme::rgba(18, 18, 22, 0.42)
        } else {
            theme::rgba(255, 255, 255, 0.44)
        };
        let placeholder = div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(placeholder_bg)
            .child(
                svg()
                    .path(icons::path("music"))
                    .size(px(16.0))
                    .text_color(placeholder_fg),
            )
            .into_any_element();
        motion::cover_layers(
            "taskbar-cover",
            &self.cover,
            motion::duration::COVER_SMALL,
            COVER_RADIUS,
            placeholder,
        )
    }

    fn line_layer(&self, window: &Window, light_bar: bool) -> AnyElement {
        let fresh = line_element(
            window,
            &self.snapshot.line,
            self.snapshot.is_lyric,
            self.snapshot.words.as_deref(),
            self.snapshot.position_ms,
            self.snapshot.wipe,
            self.text_width,
            self.scroll,
            light_bar,
        );
        let animating = self
            .line_changed_at
            .is_some_and(|at| at.elapsed() < motion::duration::TASKBAR_LYRIC);
        match (animating, self.line_previous.as_ref()) {
            (true, Some(previous)) => {
                let old = line_element(
                    window,
                    &previous.text,
                    previous.is_lyric,
                    None,
                    u64::MAX,
                    // 旧歌词退场时保持整行点亮，和播放页一致。
                    1.0,
                    previous.width,
                    previous.scroll,
                    light_bar,
                );
                motion::crossfade_text(
                    "taskbar-line",
                    self.line_seq,
                    Some(old),
                    fresh,
                    motion::duration::TASKBAR_LYRIC,
                    8.0,
                )
            }
            _ => fresh.into_any_element(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn side_button(
        &self,
        slot: usize,
        id: &'static str,
        icon: &'static str,
        disabled: bool,
        light_bar: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    ) -> AnyElement {
        let color = match (disabled, light_bar) {
            (true, true) => theme::rgba(18, 18, 22, 0.30),
            (true, false) => theme::rgba(255, 255, 255, 0.34),
            (false, true) => theme::rgba(18, 18, 22, 0.80),
            (false, false) => theme::rgba(255, 255, 255, 0.82),
        };
        let hover_bg = if light_bar {
            theme::rgba(0, 0, 0, 0.08)
        } else {
            theme::rgba(255, 255, 255, 0.12)
        };
        let mut button = div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(SIDE_BTN))
            .rounded(px(8.0));
        if !disabled {
            button = button
                .cursor_pointer()
                .child(motion::hover_layer(id, self.hover[slot], 8.0, hover_bg))
                .active(|style| style.layer_scale(0.94))
                .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                    let fade = &mut this.hover[slot];
                    if fade.hovered != *hovered {
                        fade.hovered = *hovered;
                        fade.seq = fade.seq.wrapping_add(1);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                    this.root.update(cx, |root, cx| action(root, cx));
                }));
        }
        button
            .child(
                svg()
                    .path(icons::path(icon))
                    .size(px(SIDE_ICON))
                    .text_color(color),
            )
            .into_any_element()
    }

    /// 中间播放/暂停主按钮：圆角胶囊磨砂底托，对标汽水音乐并与主界面底栏统一。
    #[allow(clippy::too_many_arguments)]
    fn play_button(
        &self,
        slot: usize,
        id: &'static str,
        icon: &'static str,
        disabled: bool,
        light_bar: bool,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Root, &mut Context<Root>) + 'static,
    ) -> AnyElement {
        let color = match (disabled, light_bar) {
            (true, true) => theme::rgba(18, 18, 22, 0.34),
            (true, false) => theme::rgba(255, 255, 255, 0.38),
            (false, true) => theme::rgba(18, 18, 22, 0.90),
            (false, false) => theme::rgba(255, 255, 255, 0.94),
        };
        let base_bg = match (disabled, light_bar) {
            (true, true) => theme::rgba(0, 0, 0, 0.04),
            (true, false) => theme::rgba(255, 255, 255, 0.06),
            (false, true) => theme::rgba(0, 0, 0, 0.09),
            (false, false) => theme::rgba(255, 255, 255, 0.14),
        };
        let hover_bg = if light_bar {
            theme::rgba(0, 0, 0, 0.07)
        } else {
            theme::rgba(255, 255, 255, 0.10)
        };
        let pill_radius = PLAY_BTN_H * 0.5;
        let mut button = div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .w(px(PLAY_BTN_W))
            .h(px(PLAY_BTN_H))
            .rounded(px(pill_radius))
            .bg(base_bg);
        if !disabled {
            button = button
                .cursor_pointer()
                .child(motion::hover_layer(
                    id,
                    self.hover[slot],
                    pill_radius,
                    hover_bg,
                ))
                .active(|style| style.layer_scale(0.95))
                .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                    let fade = &mut this.hover[slot];
                    if fade.hovered != *hovered {
                        fade.hovered = *hovered;
                        fade.seq = fade.seq.wrapping_add(1);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _event: &ClickEvent, _window, cx| {
                    this.root.update(cx, |root, cx| action(root, cx));
                }));
        }
        button
            .child(
                svg()
                    .path(icons::path(icon))
                    .size(px(PLAY_ICON))
                    .text_color(color),
            )
            .into_any_element()
    }

    /// 点播放条 = 打开/激活主窗口；主窗口关掉后也能重新建出来。
    fn activate_main(&self, cx: &mut App) {
        crate::show_window(cx, &self.root);
    }
}

/// 下行主内容：播放歌词时逐字点亮（优先走 `.ttml` 逐字时间轴），其余态常规截断显示。
#[allow(clippy::too_many_arguments)]
fn line_element(
    window: &Window,
    text: &str,
    is_lyric: bool,
    words: Option<&[LyricWord]>,
    position_ms: u64,
    wipe: f32,
    width: f32,
    scroll: f32,
    light_bar: bool,
) -> AnyElement {
    let fg_primary = if light_bar {
        theme::rgba(18, 18, 22, 0.94)
    } else {
        theme::rgba(255, 255, 255, 0.96)
    };
    let fg_muted = if light_bar {
        theme::rgba(18, 18, 22, 0.44)
    } else {
        theme::rgba(255, 255, 255, 0.48)
    };
    if !is_lyric {
        return div()
            .w(px(TEXT_W))
            .h(px(LYRIC_LINE_H))
            .flex()
            .items_center()
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(LYRIC_SIZE))
                    .line_height(px(LYRIC_LINE_H))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(fg_primary)
                    .child(text.to_string()),
            )
            .into_any_element();
    }

    let width = if width > 0.0 {
        width
    } else {
        measure_text(window, text, LYRIC_SIZE, gpui::FontWeight::SEMIBOLD)
    };
    let mut row = div()
        .absolute()
        .top(px(0.0))
        .left(px(-scroll))
        .h_full()
        .flex()
        .flex_row()
        .items_center()
        .w(px(width))
        .text_size(px(LYRIC_SIZE))
        .line_height(px(LYRIC_LINE_H))
        .font_weight(gpui::FontWeight::SEMIBOLD);

    if let Some(words) = words.filter(|w| !w.is_empty()) {
        // 独家优化：直接按 `.ttml` 逐字时间戳快起缓收点亮，与播放页同步精度完全一致。
        for word in words {
            let eased = word_span_progress(word.start_ms, word.end_ms, position_ms);
            row = row.child(
                div()
                    .flex_none()
                    .text_color(motion::mix_rgba(fg_muted, fg_primary, eased))
                    .child(word.text.clone()),
            );
        }
    } else {
        let tokens = lyric_tokens(text);
        let total: f32 = tokens
            .iter()
            .map(|token| token.weight)
            .sum::<f32>()
            .max(1.0);
        let mut cumulative = 0.0;
        for token in tokens {
            let start = cumulative / total;
            cumulative += token.weight;
            let end = cumulative / total;
            let raw = ((wipe - start) / (end - start).max(1e-6)).clamp(0.0, 1.0);
            let eased = raw * raw * (3.0 - 2.0 * raw);
            row = row.child(
                div()
                    .flex_none()
                    .text_color(motion::mix_rgba(fg_muted, fg_primary, eased))
                    .child(token.text),
            );
        }
    }

    div()
        .relative()
        .w(px(TEXT_W))
        .h(px(LYRIC_LINE_H))
        .overflow_hidden()
        .child(row)
        .into_any_element()
}

fn measure_text(window: &Window, text: &str, size: f32, weight: gpui::FontWeight) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let style = window.text_style();
    let mut run = style.to_run(text.len());
    run.font.weight = weight;
    f32::from(
        window
            .text_system()
            .layout_line(text, px(size), &[run], None)
            .width,
    )
}

/// 长句横向滚动：停一下，然后单向滑到末尾并保持，不再回滚。
fn marquee_offset(overflow: f32, elapsed: Duration) -> f32 {
    if overflow <= 0.0 {
        return 0.0;
    }
    ((elapsed.as_secs_f32() - MARQUEE_HOLD).max(0.0) * MARQUEE_SPEED).min(overflow)
}

fn read_snapshot(root: &Root) -> Snapshot {
    let engine = root.engine.snapshot();
    let track = root.queue.current();
    let artist = track
        .map(|track| track.artist.trim().to_string())
        .unwrap_or_default();
    let title = if engine.title.trim().is_empty() {
        track
            .map(|track| track.title.trim().to_string())
            .unwrap_or_default()
    } else {
        engine.title.trim().to_string()
    };

    let pos_secs = root.display_position_seconds().max(0.0);
    let duration_secs = engine.duration_seconds.max(0.0);
    let progress = if !engine.track_id.is_empty() && duration_secs > 0.0 {
        (pos_secs / duration_secs).clamp(0.0, 1.0) as f32
    } else {
        0.0
    };

    let raw_ms = (pos_secs * 1000.0).round() as u64;
    #[cfg(debug_assertions)]
    let position_ms = apply_lyrics_offset(raw_ms, root.lyrics.debug_offset_ms);
    #[cfg(not(debug_assertions))]
    let position_ms = raw_ms.saturating_sub(WORD_AUDIO_LATENCY_MS);

    let (top_title, line, is_lyric, words, wipe) = if engine.track_id.is_empty() {
        (
            root.tr("SodaM").to_string(),
            root.tr("未在播放").to_string(),
            false,
            None,
            1.0,
        )
    } else if !engine.playing {
        let fallback = if !artist.is_empty() {
            artist
        } else {
            root.tr("已暂停").to_string()
        };
        (title, fallback, false, None, 1.0)
    } else {
        let active = root.lyrics.data.as_ref().and_then(|lyrics| {
            let index = lyrics.active_index(position_ms)?;
            let lyric_line = lyrics.lines.get(index)?;
            let text = lyric_line.text.trim();
            if text.is_empty() {
                return None;
            }
            Some((
                text.to_string(),
                lyric_line.words.clone(),
                line_progress(lyrics, index, position_ms),
            ))
        });
        if let Some((text, words, wipe)) = active {
            (title, text, true, words, wipe)
        } else {
            // 间奏行或无歌词时，下行优雅回退歌手名（歌手为空则显示歌名）。
            let fallback = if !artist.is_empty() {
                artist
            } else {
                title.clone()
            };
            (title, fallback, false, None, 1.0)
        }
    };

    Snapshot {
        track_id: engine.track_id.clone(),
        title: top_title,
        line,
        is_lyric,
        words,
        position_ms,
        wipe,
        progress,
        cover: root.player_bar_cover(),
        playing: engine.playing,
    }
}

#[cfg(test)]
mod tests {
    use super::{marquee_offset, MARQUEE_HOLD, MARQUEE_SPEED};
    use std::time::Duration;

    #[test]
    fn marquee_holds_then_scrolls_once_and_stays() {
        let overflow = 36.0;
        assert_eq!(marquee_offset(0.0, Duration::from_secs(2)), 0.0);
        assert_eq!(marquee_offset(overflow, Duration::from_secs(0)), 0.0);

        let travel = overflow / MARQUEE_SPEED;
        assert_eq!(
            marquee_offset(overflow, Duration::from_secs_f32(MARQUEE_HOLD)),
            0.0
        );
        let at_end = Duration::from_secs_f32(MARQUEE_HOLD + travel);
        assert!((marquee_offset(overflow, at_end) - overflow).abs() < 0.01);
        // 到末尾后不再回滚。
        let later = Duration::from_secs_f32(MARQUEE_HOLD + travel + 5.0);
        assert!((marquee_offset(overflow, later) - overflow).abs() < 0.01);
    }
}
