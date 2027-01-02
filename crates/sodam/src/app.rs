//! 应用根视图：状态定义、初始化、顶层渲染。纯本地播放器：不联网、不登录。

#[path = "app_actions.rs"]
mod actions;
#[path = "app_artwork.rs"]
mod artwork_actions;
#[path = "app_lyrics.rs"]
mod lyrics_actions;
#[path = "app_state.rs"]
mod state;
#[path = "app_theme.rs"]
mod theme_actions;

pub(crate) use state::*;

#[cfg(debug_assertions)]
pub(crate) use lyrics_actions::apply_lyrics_offset;
#[cfg(not(debug_assertions))]
pub(crate) use lyrics_actions::WORD_AUDIO_LATENCY_MS;
pub(crate) use lyrics_actions::{
    line_progress, lyric_tokens, word_span_linear, word_span_progress, LyricToken,
};

use gpui::prelude::*;
use gpui::{div, px, AnimationExt, Context, Decorations, FocusHandle, Render, Window};

use sodam_core::{
    log_outlet::{self, log_event, LogLevel, LogTopic},
    models::TrackItem,
    queue::Queue,
    PlaybackEngine, Settings,
};

/// 本地保存/写入类失败的统一说法：这类失败和磁盘有关。
pub(crate) const SAVE_TEXT: &str = "没能保存，检查磁盘空间后重试。";

/// 根视图状态：核心业务对象直接挂顶层，其余按领域分组到子状态中。
pub struct Root {
    pub language: Language,
    pub settings: Settings,
    pub queue: Queue,
    /// 音频播放引擎（rodio，跑在专属线程上）
    pub engine: PlaybackEngine,
    pub(crate) preferences_writer: sodam_core::preferences::PreferencesWriter,
    /// 窗口根元素的焦点。
    ///
    /// 必须有：gpui 的上下文栈取自「聚焦节点到根的路径」，没有聚焦元素时栈是空的，
    /// 带上下文谓词的快捷键绑定（播放三键绑在 `workspace` 上）永远不会匹配。
    /// 所以根元素自己持焦点，点任意可交互元素时焦点自然让出去。
    pub workspace_focus: FocusHandle,
    /// 是否展开「正在播放」页（大封面 + 歌词）。
    pub(crate) player_view_open: bool,
    /// 是否打开设置页。
    pub(crate) settings_open: bool,
    pub(crate) shell: ShellState,
    pub(crate) feedback: FeedbackState,
    pub(crate) local: LocalState,
    pub(crate) playback: PlaybackState,
    pub(crate) art: ArtworkState,
    pub(crate) lyrics: LyricsState,
    pub(crate) motion: MotionState,
}

use crate::ui;
use crate::ui::i18n::Language;
use crate::ui::theme;
use crate::views;

impl Root {
    /// 构造根视图：加载配置、起本地扫描与播放心跳。
    pub fn new(cx: &mut Context<Self>) -> Self {
        let settings = Settings::load();
        // 配置里的「详细日志」要覆盖启动就生效：日志出口在 `main` 里已建好，
        // 这里补上开关状态（环境变量那一路已在出口初始化时读过，两者取并集）。
        log_outlet::set_global_detailed(settings.detailed_logs);
        theme::set_light_mix(if settings.light_mode { 1.0 } else { 0.0 });
        let initial_flow = if settings.flowing_background && settings.flowing_background_global {
            1.0
        } else {
            0.0
        };
        theme::set_flow_mix(initial_flow);
        let engine = PlaybackEngine::with_volume(settings.volume);
        engine.set_loudness_equalization(settings.loudness_equalization);
        engine.set_eq_config(sodam_core::EqConfig {
            preset: settings.eq_preset,
            custom: settings.custom_eq.clone(),
        });
        if settings.audio_output_device.is_some() {
            engine.set_output_device(settings.audio_output_device.clone());
        }
        let mut settings = settings;
        settings.volume = engine.snapshot().volume;
        // 有上次会话（或旧版本只记了单曲与进度）就等曲库扫完再恢复；此时还不知道文件在不在。
        let session_dir = sodam_core::session::session_dir();
        let saved_session = sodam_core::session::load_session(&session_dir);
        let saved_checkpoint = sodam_core::session::load_checkpoint(&session_dir);
        let playback_generation = saved_session
            .as_ref()
            .map_or(0, |session| session.playback_generation)
            .max(
                saved_checkpoint
                    .as_ref()
                    .map_or(0, |saved| saved.playback_generation),
            );
        let session_pending = saved_session.is_some() || !settings.last_track_id.is_empty();
        // 首次运行就把配置落盘，方便用户直接编辑语言和快捷键。
        if !Settings::config_path().exists() {
            if let Err(error) = settings.save() {
                let detail = error.to_string();
                log_event(
                    LogLevel::Warn,
                    LogTopic::App,
                    "config_save_failed",
                    &[("detail", detail.as_str())],
                );
            }
        }
        // 先写入深色中性 base 色板：首帧还没有封面，页面/面板要靠它取深色底。
        theme::set_ambient_palette(None);
        let language = match Language::from_key(&settings.language) {
            Some(Language::System) | None => Language::system_locale(),
            Some(language) => language,
        };
        // 启动文案是写死的常量，不含任何接口地址；构造期也还没有 `Root`，
        // 直接放进状态行即可，不必绕 `remember_status`。
        let mut status_line = ui::status_line::StatusLine::default();
        status_line.set(
            language
                .text("本地音乐就绪：点击顶栏的文件夹图标选择音乐文件夹")
                .to_string(),
        );
        let mut queue = Queue::new(Vec::<TrackItem>::new());
        // 播放模式跨启动保留（切换按钮在播放栏）。
        queue.mode = settings.play_mode;
        let initial_mode_icon = queue.mode.icon();
        let engine_progress = engine.snapshot();
        // 首帧不播译文显隐动画：从配置的当前状态直接开始。
        let lyrics_translation_from = if settings.lyrics_translation {
            1.0
        } else {
            0.0
        };

        let mut root = Self {
            language,
            settings,
            queue,
            engine,
            preferences_writer: sodam_core::preferences::PreferencesWriter::new(
                Settings::config_path(),
            ),
            workspace_focus: cx.focus_handle(),
            player_view_open: false,
            settings_open: false,
            shell: ShellState::new(cx),
            feedback: FeedbackState::new(status_line),
            local: LocalState::default(),
            playback: PlaybackState::new(
                saved_session,
                saved_checkpoint,
                session_pending,
                playback_generation,
                session_dir,
                engine_progress.finished_seq,
                engine_progress.seek_seq,
            ),
            art: ArtworkState::default(),
            lyrics: LyricsState::new(lyrics_translation_from),
            motion: MotionState::new(initial_mode_icon, initial_flow),
        };
        // 退出时把摘要日志与未落盘的音量刷进配置（同步等待，最多 2 秒）。
        // gpui 的 on_app_quit 要求闭包返回 'static Future：这里同步做完再回一个空 future，
        // 不借用任何 root 状态。
        cx.on_app_quit(|root, _cx| {
            let snapshot = root.engine.snapshot();
            root.persist_checkpoint(&snapshot);
            root.persist_session();
            root.playback.session_writer.flush();
            sodam_core::flush_global();
            root.preferences_writer.flush();
            std::future::ready(())
        })
        .detach();

        // 开发期滚动压测：`SODAM_SCROLL_TEST=1` 时按行推进本地列表滚动，
        // 配合 `SODAM_FRAME_LOG=1`（把 app 话题提到 DEBUG）就能量出「滑动是否掉帧」。
        if std::env::var("SODAM_SCROLL_TEST").is_ok() {
            let handle = root.local.scroll.clone();
            cx.spawn(async move |_this, cx| {
                let mut item = 0usize;
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(32))
                        .await;
                    item = if item > 200 { 0 } else { item + 2 };
                    handle.scroll_to_item(item, gpui::ScrollStrategy::Center);
                    cx.refresh();
                }
            })
            .detach();
        }
        Self::start_heartbeat(cx);
        Self::start_library_watcher(cx);
        root.refresh_output_devices(cx);

        // 开发验证用：`SODAM_AUTOPLAY=1` 启动即自动播放「全部歌单」第一首；
        // `SODAM_POPUP=queue` 启动即打开队列抽屉（便于截图核对）。
        if std::env::var("SODAM_AUTOPLAY").is_ok() {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(3500))
                    .await;
                let _ = this.update(cx, |root, cx| {
                    if let Some(library) = root.local.library.as_ref() {
                        if let Some(playlist) = library.playlists.first() {
                            if !playlist.tracks.is_empty() {
                                let tracks: Vec<TrackItem> =
                                    playlist.tracks.iter().map(|t| t.to_item()).collect();
                                root.play_from(tracks, 0, cx);
                            }
                        }
                    }
                });
            })
            .detach();
        }
        // 竞态复现：先播 A，300ms 后立刻换 B（验证 A 的装载结果会被丢弃）
        if std::env::var("SODAM_RACE_TEST").is_ok() {
            cx.spawn(async move |this, cx| {
                for _ in 0..60 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                    let ready = this.update(cx, |root, _cx| {
                        root.local
                            .library
                            .as_ref()
                            .is_some_and(|library| library.track_count() >= 2)
                    });
                    if ready.unwrap_or(false) {
                        break;
                    }
                }
                let _ = this.update(cx, |root, cx| {
                    let Some(library) = root.local.library.clone() else {
                        return;
                    };
                    let Some(playlist) = library.playlists.first() else {
                        return;
                    };
                    if playlist.tracks.len() < 2 {
                        return;
                    }
                    let picks = [0usize, 1];
                    let first: Vec<TrackItem> =
                        playlist.tracks.iter().map(|t| t.to_item()).collect();
                    root.play_from(first, picks[0], cx);
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(200))
                            .await;
                        let _ = this.update(cx, |root, cx| {
                            if let Some(library) = root.local.library.as_ref() {
                                let playlist = &library.playlists[0];
                                let second: Vec<TrackItem> =
                                    playlist.tracks.iter().map(|t| t.to_item()).collect();
                                root.play_from(second, picks[1], cx);
                            }
                        });
                    })
                    .detach();
                });
            })
            .detach();
        }
        // 开发验证用：按标题关键字自动播放某首歌（用于核对歌词/翻译等单曲界面）。
        if let Ok(needle) = std::env::var("SODAM_PLAY_NAME") {
            let needle = needle.trim().to_lowercase();
            if !needle.is_empty() {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(200))
                            .await;
                        let ready = this.update(cx, |root, _cx| {
                            root.local.library.as_ref().is_some_and(|library| {
                                library.playlists.iter().any(|playlist| {
                                    playlist
                                        .tracks
                                        .iter()
                                        .any(|track| track.title.to_lowercase().contains(&needle))
                                })
                            })
                        });
                        if ready.unwrap_or(false) {
                            break;
                        }
                    }
                    let _ = this.update(cx, |root, cx| {
                        let Some(library) = root.local.library.clone() else {
                            return;
                        };
                        for (playlist_index, playlist) in library.playlists.iter().enumerate() {
                            let Some(track_index) = playlist
                                .tracks
                                .iter()
                                .position(|track| track.title.to_lowercase().contains(&needle))
                            else {
                                continue;
                            };
                            let tracks: Vec<TrackItem> = playlist
                                .tracks
                                .iter()
                                .map(|track| track.to_item())
                                .collect();
                            root.local.selected = playlist_index;
                            root.play_from(tracks, track_index, cx);
                            return;
                        }
                    });
                })
                .detach();
            }
        }
        if let Ok(index) = std::env::var("SODAM_JUMP_TEST") {
            let index: usize = index.trim().parse().unwrap_or(0);
            cx.spawn(async move |this, cx| {
                // 等队列非空再模拟点击
                for _ in 0..60 {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(500))
                        .await;
                    let ready = this.update(cx, |root, _cx| root.queue.len() > index);
                    if ready.unwrap_or(false) {
                        break;
                    }
                }
                let _ = this.update(cx, |root, cx| {
                    root.jump_in_queue(index, cx);
                    cx.notify();
                });
            })
            .detach();
        }
        if let Ok(value) = std::env::var("SODAM_POPUP") {
            if value.trim() == "queue" {
                root.playback.queue_open = true;
            }
        }
        // 开发验证用：启动即展开「正在播放」页，便于截图核对歌词/大封面过渡。
        if std::env::var("SODAM_PLAYER").is_ok() {
            root.player_view_open = true;
        }
        // 开发验证用：曲库就绪后自动选中第 N 个歌单，便于截图核对切歌单过渡。
        if let Ok(value) = std::env::var("SODAM_SELECT") {
            if let Ok(index) = value.trim().parse::<usize>() {
                cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(200))
                            .await;
                        let ready = this.update(cx, |root, _cx| {
                            root.local
                                .library
                                .as_ref()
                                .is_some_and(|library| library.playlists.len() > index)
                        });
                        if ready.unwrap_or(false) {
                            break;
                        }
                    }
                    // 留出截图启动时间，真机验收时能拍到过渡中间帧。
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(1200))
                        .await;
                    let _ = this.update(cx, |root, cx| {
                        root.select_local_playlist(index, cx);
                    });
                })
                .detach();
            }
        }
        // 开发/截图便利：临时覆盖音乐文件夹，不写回配置。
        if let Ok(folder) = std::env::var("SODAM_LOCAL_FOLDER") {
            if !folder.trim().is_empty() {
                root.settings.local_music_folder = folder;
            }
        }
        // 选过文件夹就自动重扫：路径存在 config.json 里，重启即恢复歌单。
        if !root.settings.local_music_folder.trim().is_empty() {
            root.scan_local_library(cx);
        }
        root
    }
}

impl Root {
    pub fn tr(&self, text: &'static str) -> &'static str {
        self.language.text(text)
    }

    pub fn localized(&self, key: &'static str, args: &[String]) -> String {
        self.language.textf(key, args)
    }

    /// 控件悬停监听器：把进入/离开记进 `hovers`，只在状态真正变化时重绘。
    pub(crate) fn hover_listener(
        cx: &gpui::Context<Root>,
        key: impl std::hash::Hash + Clone + 'static,
    ) -> HoverListener {
        let entity = cx.entity();
        Box::new(move |hovered: &bool, _window, cx| {
            entity.update(cx, |root, cx| {
                if root.motion.hovers.set(key.clone(), *hovered) {
                    cx.notify();
                }
            });
        })
    }

    /// 记录曲目文字变化：旧标题/歌手/专辑留一份，渲染时做交叉淡化。
    ///
    /// 只在显示内容真的变化时记录；同一首歌重复装载（单曲循环）不会重播动画。
    pub(crate) fn note_track_text(&mut self, title: &str, artist: &str, album: &str) {
        let next = (title.to_string(), artist.to_string(), album.to_string());
        if self.motion.track_text_shown.as_ref() == Some(&next) {
            return;
        }
        let from = self.motion.track_text_shown.replace(next);
        let Some((from_title, from_artist, from_album)) = from else {
            return;
        };
        self.motion.track_text_seq = self.motion.track_text_seq.wrapping_add(1);
        // 默认从下方进入；上一首时 next/prev 会写入 -1。
        let direction = if self.motion.track_swap_dir.abs() > f32::EPSILON {
            self.motion.track_swap_dir
        } else {
            1.0
        };
        self.motion.track_swap_dir = 0.0;
        self.motion.track_text_swap = Some(TrackTextSwap {
            from_title,
            from_artist,
            from_album,
            seq: self.motion.track_text_seq,
            direction,
            changed_at: std::time::Instant::now(),
        });
    }

    /// 每帧同步「正在播放」曲目：高亮从旧行连续过渡到新行。
    fn sync_now_playing(&mut self, window: &mut Window) {
        let next = self
            .playback
            .pending_track
            .as_ref()
            .or_else(|| self.queue.current())
            .map(|track| track.id.clone());
        self.motion.now_playing_fade.note(next);
        if self.motion.now_playing_fade.animating() {
            // 主题色/歌词另有动画；这里需要额外帧来推进行高亮的颜色插值。
            window.request_animation_frame();
        }
    }

    /// 播放位置的显示值：以最近一次快照为锚点，按经过时间外推到当前帧。
    ///
    /// 音频线程的位置快照约 100ms 更新一次，直接拿它画进度条会「一秒挪一下」；
    /// 这里在两次快照之间做线性外推，进度线与歌词高亮才是连续的。
    pub fn display_position_seconds(&self) -> f64 {
        let snapshot = self.engine.snapshot();
        self.position_for_snapshot(&snapshot)
    }

    pub(crate) fn position_for_snapshot(&self, snapshot: &sodam_core::PlaybackSnapshot) -> f64 {
        if snapshot.playing
            && self.playback.pending_track.is_none()
            && self.playback.progress_anchor_track == snapshot.track_id
        {
            let elapsed = self.playback.progress_anchor_at.elapsed().as_secs_f64();
            let position = self.playback.progress_anchor_seconds + elapsed;
            // 时长未知（标签没写时长）时不能把它钳成 0，否则进度和歌词永远不动。
            if snapshot.duration_seconds > 0.0 {
                position.min(snapshot.duration_seconds)
            } else {
                position
            }
        } else {
            snapshot.position_seconds
        }
    }

    /// 心跳拿到新快照时校准插值锚点：以快照带采集时刻外推后的真实位置为目标平滑收敛，
    /// 既消除过期快照带来的整体滞后，又避免进度条和歌词出现可见回跳。
    pub(crate) fn observe_progress(&mut self, snapshot: &sodam_core::PlaybackSnapshot) {
        let now = std::time::Instant::now();
        let estimated = snapshot.interpolated_position_seconds(now);
        if !snapshot.playing || snapshot.track_id.is_empty() {
            self.playback.progress_anchor_at = now;
            self.playback.progress_anchor_seconds = estimated;
            self.playback.progress_anchor_track = snapshot.track_id.clone();
            return;
        }
        if self.playback.progress_anchor_track != snapshot.track_id {
            self.playback.progress_anchor_track = snapshot.track_id.clone();
            self.playback.progress_anchor_seconds = estimated;
            self.playback.progress_anchor_at = now;
            return;
        }
        let displayed = self.playback.progress_anchor_seconds
            + self.playback.progress_anchor_at.elapsed().as_secs_f64();
        let diff = estimated - displayed;
        if diff.abs() > 0.35 {
            // seek 或快照跳变：直接对齐。
            self.playback.progress_anchor_seconds = estimated;
            self.playback.progress_anchor_at = now;
        } else if diff.abs() > 0.005 {
            // 平滑向带时间戳的真实位置收敛（不再用 max 单向锁死领先）。
            self.playback.progress_anchor_seconds = (displayed + diff * 0.35).max(0.0);
            self.playback.progress_anchor_at = now;
        }
    }

    /// 切歌/seek 后重置插值锚点。
    pub(crate) fn reset_progress_anchor(&mut self) {
        let snapshot = self.engine.snapshot();
        let now = std::time::Instant::now();
        self.playback.progress_anchor_at = now;
        self.playback.progress_anchor_seconds = snapshot.interpolated_position_seconds(now);
        self.playback.progress_anchor_track = snapshot.track_id.clone();
    }

    pub fn set_status(&mut self, key: &'static str, args: &[String]) {
        self.set_status_text(self.localized(key, args));
    }

    /// 浅色/深色模式切换：记录目标并用渲染帧连续过渡主题色。
    pub(crate) fn toggle_light_mode(&mut self, cx: &mut Context<Self>) {
        self.settings.light_mode = !self.settings.light_mode;
        let to = if self.settings.light_mode { 1.0 } else { 0.0 };
        let from = theme::light_mix();
        self.motion.light_mode_anim = Some((from, to, std::time::Instant::now()));
        if let Err(error) = self.settings.save() {
            let message = self.failure_text("保存主题设置失败", &error, SAVE_TEXT);
            self.set_status_text(message);
        }
        cx.notify();
    }

    fn tick_light_mode(&mut self, window: &mut Window) {
        let Some((from, to, started)) = self.motion.light_mode_anim else {
            return;
        };
        let raw = (started.elapsed().as_secs_f32() / 0.42).clamp(0.0, 1.0);
        let eased = ui::motion::ease_in_out_cubic(raw);
        theme::set_light_mix(from + (to - from) * eased);
        if raw >= 1.0 {
            self.motion.light_mode_anim = None;
        } else {
            window.request_animation_frame();
        }
    }

    /// 随设置项（总开关/全局应用）或当前页切入切出，平滑淡入/淡出流光与磨砂感。
    fn tick_flow_mix(&mut self, window: &mut Window) {
        let target = if self.settings.flowing_background
            && (self.settings.flowing_background_global || self.player_view_open)
        {
            1.0
        } else {
            0.0
        };
        if (self.motion.flow_target - target).abs() > f32::EPSILON {
            self.motion.flow_target = target;
            self.motion.flow_mix_anim =
                Some((theme::flow_mix(), target, std::time::Instant::now()));
        }
        let Some((from, to, started)) = self.motion.flow_mix_anim else {
            return;
        };
        let raw = (started.elapsed().as_secs_f32() / 0.42).clamp(0.0, 1.0);
        let eased = ui::motion::ease_in_out_cubic(raw);
        theme::set_flow_mix(from + (to - from) * eased);
        if raw >= 1.0 {
            self.motion.flow_mix_anim = None;
        } else {
            window.request_animation_frame();
        }
    }

    /// 任务栏快捷播控开关：立刻起停宿主，并写入配置。
    pub(crate) fn toggle_taskbar_player(&mut self, cx: &mut Context<Self>) {
        self.settings.taskbar_player = !self.settings.taskbar_player;
        let enabled = self.settings.taskbar_player;
        let root = cx.entity();
        crate::taskbar_player::set_enabled(cx, root, enabled);
        match self.settings.save() {
            Ok(()) => {
                let text = if enabled {
                    self.tr("任务栏播放控制已开启")
                } else {
                    self.tr("任务栏播放控制已关闭")
                };
                self.set_status_text(text);
            }
            Err(error) => {
                let message = self.failure_text(
                    "保存任务栏播放控制失败",
                    &error,
                    "任务栏播放控制设置没有写入",
                );
                self.set_status_text(message);
            }
        }
        cx.notify();
    }

    /// 普通操作反馈：只进入底部状态行，不触发全局 message。
    ///
    /// 只写状态，不负责重绘——调用方照常 `cx.notify()`（现有写入点都在用户动作或
    /// 后台回调里，本身就会跟着重绘）。
    pub fn set_status_text(&mut self, text: impl Into<String>) {
        self.remember_status(text);
    }

    /// 写入状态行。
    fn remember_status(&mut self, text: impl Into<String>) -> String {
        let text = text.into();
        self.feedback.status_line.set(text.clone());
        text
    }

    /// 技术原文的唯一去处：诊断日志（默认开，写在本机日志目录）。
    /// 界面文案一律不用它——用户只看人话。
    ///
    /// 话题是 `app`：设置保存、文件选择这类非播放链路的失败都归这里。
    /// 播放链路的失败另有 `player` 话题的装载轨迹，不靠这条。
    pub(crate) fn log_failure(&self, context: &str, error: impl std::fmt::Display) {
        let detail = error.to_string();
        log_event(
            LogLevel::Error,
            LogTopic::App,
            "failure",
            &[("context", context), ("detail", detail.as_str())],
        );
    }

    /// 记录技术原文，并返回给用户看的那一句。
    ///
    /// 界面文案一律走这里，不再复述 `{err}`：普通用户看 `os error 32`
    /// 得不到任何行动信息，而它也不该被藏进折叠区——原文的去处是日志。
    pub(crate) fn failure_text(
        &self,
        context: &str,
        error: impl std::fmt::Display,
        text: &'static str,
    ) -> String {
        self.log_failure(context, error);
        self.tr(text).to_string()
    }

    /// 同一来源的警告只保留一条。
    pub fn notify_warning_once(&mut self, key: &str, text: impl Into<String>) -> u64 {
        self.notify_message(ui::message::MessageKind::Warning, text.into(), Some(key))
    }

    /// 同一来源的重复错误替换旧提示，避免轮询/重试堆成消息墙。
    pub fn notify_error_once(&mut self, key: &str, text: impl Into<String>) -> u64 {
        self.notify_message(ui::message::MessageKind::Error, text.into(), Some(key))
    }

    fn notify_message(
        &mut self,
        kind: ui::message::MessageKind,
        text: String,
        key: Option<&str>,
    ) -> u64 {
        // 两条通道拿同一句文案：轻提示 3 秒就走，状态行留到 5 秒。
        let message = self.remember_status(text);
        self.push_message_with_key(kind, message, Some(ui::message::DEFAULT_DURATION), key)
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Windows 自绘标题栏（系统标题栏被 WM_NCCALCSIZE 去掉）；macOS 用系统红绿灯。
        // Linux 交给配置项：默认 auto 跟随桌面协商结果。
        let own_titlebar = if cfg!(target_os = "windows") {
            true
        } else if cfg!(target_os = "macos") {
            false
        } else {
            sodam_core::config::TitlebarMode::from_key(&self.settings.titlebar).draws_titlebar(
                matches!(window.window_decorations(), Decorations::Client { .. }),
            )
        };
        // 没有元素聚焦时把焦点收回根元素：gpui 的上下文栈取自聚焦节点的路径，
        // 空栈会让带谓词的快捷键绑定（播放三键）全部失效。
        if window.focused(cx).is_none() {
            window.focus(&self.workspace_focus, cx);
        }
        // 开发期帧耗时探针（`SODAM_FRAME_LOG=1` 把 app 话题提到 DEBUG）：渲染超过 16ms 就打一行。
        let frame_started = std::time::Instant::now();
        // 颜色过渡和歌词高亮都按显示刷新率推进：渲染一帧就前进一步，
        // 不再用 16ms 定时器把动画限制在 60fps。
        self.tick_palette(window);
        self.tick_light_mode(window);
        self.tick_flow_mix(window);
        self.step_scroll_anims(window);
        self.sync_now_playing(window);
        if self.player_view_open {
            self.update_lyrics_position();
            self.tick_lyrics_center(window);
            if let Some((at, _)) = self.lyrics.scroll_stagger {
                if std::time::Instant::now().duration_since(at).as_secs_f32() >= 0.85 {
                    self.lyrics.scroll_stagger = None;
                } else {
                    window.request_animation_frame();
                }
            }
        } else if self.lyrics.scroll_stagger.is_some_and(|(at, _)| {
            std::time::Instant::now().duration_since(at).as_secs_f32() >= 0.85
        }) {
            self.lyrics.scroll_stagger = None;
        }
        let playing = self.engine.snapshot().playing;
        let now = std::time::Instant::now();
        let flow_phase = self.motion.flow_clock.advance(
            now,
            playing && self.settings.flowing_background && theme::flow_mix() > 0.001,
        );
        if playing {
            // 进度条/歌词的插值位置每帧都在变，播放期间持续请求下一帧。
            window.request_animation_frame();
        }
        let element = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            // 根元素持焦点 + 挂基础上下文：带谓词的快捷键绑定要有非空上下文栈才生效。
            .track_focus(&self.workspace_focus)
            .key_context(crate::shortcuts::BASE_CONTEXT)
            .text_color(ui::theme::text())
            .on_key_down(
                cx.listener(|root, event: &gpui::KeyDownEvent, _window, cx| {
                    if event.keystroke.key == "escape" && root.player_view_open {
                        root.close_player_view(cx);
                    }
                }),
            )
            // 全窗背景：多色流光光斑与基础底色，所有透明磨砂面板都叠在它上面。
            .child(ui::backdrop::render(flow_phase))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.0))
                    .child(ui::sidebar::render(self, window, cx, own_titlebar))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.0))
                            .min_h(px(0.0))
                            // macOS：让红绿灯悬浮在内容之上，内容整体下移 28px。
                            .when(cfg!(target_os = "macos"), |this| this.pt(px(28.0)))
                            .child(views::render(self, window, cx, own_titlebar)),
                    ),
            )
            // 队列是覆盖在内容之上的 420 宽侧板（汽水音乐的 side-panel），
            // 不挤压页面；贴右边缘，底部让出播放栏。
            // 关闭时先保留面板播完滑出动画，再卸载（queue_closing）。
            .when(
                self.playback.queue_open || self.playback.queue_closing,
                |this| {
                    let closing = self.playback.queue_closing && !self.playback.queue_open;
                    let sequence = self.motion.queue_anim_seq;
                    // `right` 是距父容器右边缘的距离：正值向左、负值向右。
                    // 打开：-宽度 → 0（从右侧滑入）；关闭：0 → -宽度（向右侧滑出）。
                    let width = ui::player_bar::QUEUE_WIDTH;
                    let (from, to) = if closing {
                        (0.0, -width)
                    } else {
                        (-width, 0.0)
                    };
                    let duration = if closing {
                        ui::motion::duration::DRAWER_CLOSE
                    } else {
                        ui::motion::duration::DRAWER_OPEN
                    };
                    // 只在开合动画窗口内挂 `with_animation`。窗口外直接落最终位置：
                    // 后续任何重绘（扫描完成、色板过渡）都不会让动画状态重来一次，
                    // 面板不会突然回到屏外。
                    let animating = self.motion.queue_anim_at.is_some_and(|at| {
                        at.elapsed() < duration + std::time::Duration::from_millis(80)
                    });
                    let panel = div()
                        .id("queue-panel")
                        .absolute()
                        .top(px(0.0))
                        .bottom(px(theme::PLAYER_H))
                        .right(px(to))
                        .w(px(ui::player_bar::QUEUE_WIDTH))
                        // Windows 的原生标题栏命中也必须停在侧板这一层。
                        .when(cfg!(target_os = "windows"), |panel| panel.occlude())
                        .when(!cfg!(target_os = "windows"), |panel| {
                            panel.block_mouse_except_scroll()
                        })
                        .child(ui::player_bar::queue_drawer(self, cx));
                    let panel = if animating {
                        panel
                            .with_animation(
                                gpui::ElementId::Name(format!("queue-slide-{sequence}").into()),
                                ui::motion::standard(duration),
                                move |this, delta| this.right(px(from + (to - from) * delta)),
                            )
                            .into_any_element()
                    } else {
                        panel.into_any_element()
                    };
                    this.child(panel)
                },
            )
            .child(ui::player_bar::render(self, cx))
            // 普通操作反馈的固定出口：播放栏上方的一行状态。绝对定位，出现与消失
            // 都不推挤页面；层级在弹层之下，所以菜单、遮罩、message 都压得住它。
            .when_some(ui::status_line::render(self, cx), |this, status| {
                this.child(status)
            })
            .when_some(ui::message::render(self, cx), |this, message| {
                this.child(message)
            })
            .when(
                self.playback.queue_menu.is_some() || self.playback.track_menu.is_some(),
                |this| {
                    // 透明遮罩：点任何地方都关掉右键菜单；
                    // 菜单本身层级更高（priority 2 > 1），点菜单不会走到这里。
                    this.child(
                        gpui::deferred(
                            div()
                                .id("menu-scrim")
                                .absolute()
                                .top(px(0.0))
                                .left(px(0.0))
                                .size_full()
                                .occlude()
                                .on_mouse_down(
                                    gpui::MouseButton::Left,
                                    cx.listener(|root, _event, _window, cx| {
                                        root.close_queue_menu(cx);
                                        root.close_track_menu(cx);
                                    }),
                                )
                                .on_mouse_down(
                                    gpui::MouseButton::Right,
                                    cx.listener(|root, _event, _window, cx| {
                                        root.close_queue_menu(cx);
                                        root.close_track_menu(cx);
                                    }),
                                ),
                        )
                        .with_priority(1),
                    )
                },
            )
            .when_some(
                self.playback
                    .track_menu
                    .as_ref()
                    .map(|menu| (menu.track.clone(), menu.path.clone(), menu.position)),
                |this, (track, path, position)| {
                    let menu_seq = self.motion.track_menu_seq;
                    let next_fade = self.motion.hovers.get("track-menu-next");
                    let reveal_fade = self.motion.hovers.get("track-menu-reveal");
                    let track_for_next = track.clone();
                    let path_for_reveal = path.clone();
                    let menu_el = div()
                        .id("track-menu")
                        .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                            cx.stop_propagation();
                        })
                        .flex()
                        .flex_col()
                        .w(px(210.0))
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
                                .id("track-menu-next-btn")
                                .relative()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::space::SM))
                                .h(px(40.0))
                                .px(px(theme::space::MD))
                                .rounded(px(theme::radius::ROW))
                                .cursor_pointer()
                                .child(ui::motion::hover_layer(
                                    "track-menu-next",
                                    next_fade,
                                    theme::radius::ROW,
                                    theme::surface_hover(),
                                ))
                                .on_hover(Root::hover_listener(cx, "track-menu-next"))
                                .text_size(theme::Text::Body.size())
                                .text_color(theme::text())
                                .on_click(cx.listener(move |root, _event, _window, cx| {
                                    root.play_next_track(track_for_next.clone(), cx);
                                }))
                                .child(
                                    gpui::svg()
                                        .path(ui::icons::path("skip-forward"))
                                        .size(px(theme::ICON_SM))
                                        .text_color(theme::text_muted()),
                                )
                                .child(self.tr("下一首播放")),
                        )
                        .child(
                            div()
                                .id("track-menu-reveal-btn")
                                .relative()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(theme::space::SM))
                                .h(px(40.0))
                                .px(px(theme::space::MD))
                                .rounded(px(theme::radius::ROW))
                                .cursor_pointer()
                                .child(ui::motion::hover_layer(
                                    "track-menu-reveal",
                                    reveal_fade,
                                    theme::radius::ROW,
                                    theme::surface_hover(),
                                ))
                                .on_hover(Root::hover_listener(cx, "track-menu-reveal"))
                                .text_size(theme::Text::Body.size())
                                .text_color(theme::text())
                                .on_click(cx.listener(move |root, _event, _window, cx| {
                                    root.reveal_track_in_folder(&path_for_reveal, cx);
                                }))
                                .child(
                                    gpui::svg()
                                        .path(ui::icons::path("folder"))
                                        .size(px(theme::ICON_SM))
                                        .text_color(theme::text_muted()),
                                )
                                .child(self.tr("在文件夹中显示")),
                        )
                        .with_animation(
                            gpui::ElementId::Name(format!("track-menu-in-{menu_seq}").into()),
                            ui::motion::standard(ui::motion::duration::MENU_IN),
                            |this, delta| this.opacity(delta).layer_scale(0.96 + 0.04 * delta),
                        );
                    this.child(
                        gpui::deferred(
                            gpui::anchored()
                                .snap_to_window()
                                .position(gpui::point(position.x, position.y))
                                .child(menu_el),
                        )
                        .with_priority(2),
                    )
                },
            );
        if log_outlet::enabled(LogLevel::Debug, LogTopic::App) {
            let elapsed = frame_started.elapsed().as_millis();
            // 240Hz 的预算是 4.2ms；6ms 已经意味着掉到 166fps 以下。
            if elapsed > 6 {
                let rows = self
                    .local
                    .library
                    .as_ref()
                    .map(|library| library.track_count())
                    .unwrap_or(0);
                let elapsed_ms = elapsed.to_string();
                let rows = rows.to_string();
                log_event(
                    LogLevel::Debug,
                    LogTopic::App,
                    "frame_slow",
                    &[("elapsed_ms", elapsed_ms.as_str()), ("rows", rows.as_str())],
                );
            }
        }
        element
    }
}

#[cfg(test)]
mod tests {
    use super::{RowAnim, SidebarRowAnim};
    use std::time::{Duration, Instant};

    #[test]
    fn row_anim_settles_and_next_retarget_starts_from_endpoint() {
        let now = Instant::now();
        let mut anim = RowAnim::new(0.0);
        anim.retarget(0.07, Duration::from_millis(160), now);
        assert!(!anim.settle(now + Duration::from_millis(80)));
        assert!(anim.settle(now + Duration::from_millis(200)));
        assert!((anim.from - 0.07).abs() < f32::EPSILON);
        assert!(anim.duration.is_zero());

        anim.retarget(
            0.0,
            Duration::from_millis(180),
            now + Duration::from_millis(200),
        );
        assert!((anim.from - 0.07).abs() < f32::EPSILON);
        assert_eq!(anim.to, 0.0);
    }

    #[test]
    fn row_hover_leave_always_clears_background() {
        let now = Instant::now();
        let mut row = SidebarRowAnim::new(false, false);
        assert!(row.set_hovered(true, false, now));
        assert_eq!(row.bg.to, 0.07);
        // 指针离开的另一行先报「进入」也不影响：这一行自己收到离开就清掉。
        assert!(row.set_hovered(false, false, now));
        assert_eq!(row.bg.to, 0.0);
        assert!(!row.set_hovered(false, false, now));

        // 选中行悬停进出只记状态，背景保持 13% 白。
        let mut selected = SidebarRowAnim::new(true, false);
        selected.set_hovered(true, true, now);
        selected.set_hovered(false, true, now);
        assert_eq!(selected.bg.to, 0.13);
    }
}
