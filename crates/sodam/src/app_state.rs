//! 根视图 `Root` 的分组状态与纯动画状态类型。
//!
//! 把原本散落在 `Root` 顶层的 100+ 字段按职责聚合成若干内聚子状态，
//! 方便按领域定位、阅读和演进，不改变任何运行时语义。

use gpui::{Bounds, Context, Pixels, Point, RenderImage, ScrollHandle, UniformListScrollHandle};
use sodam_core::{
    artwork::Palette,
    local::LocalTrack,
    lyrics::Lyrics,
    models::TrackItem,
    session::{PlaybackCheckpoint, PlaybackSession, SessionWriter},
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::app::Root;
use crate::artwork::ArtworkView;
use crate::ui;
use crate::views;

/// 队列右键菜单状态：被点中的行下标与鼠标位置。
pub struct QueueMenu {
    pub index: usize,
    pub position: Point<Pixels>,
}

/// 曲目列表右键菜单状态：被点中的曲目、文件路径与鼠标位置。
pub struct TrackMenu {
    pub track: TrackItem,
    pub path: PathBuf,
    pub position: Point<Pixels>,
}

/// 封面主题色的过渡状态：切歌/切歌单时 9 阶色板连续变化。
pub(crate) struct PaletteAnim {
    pub from: Palette,
    pub to: Palette,
    /// 最终目标；`None` 表示没有封面，过渡结束后回到中性主题。
    pub target: Option<Palette>,
    pub started: Instant,
}

/// 曲目文字的交叉淡化：标题/歌手/专辑一起换，用户看到的是一次完整的内容更替。
pub(crate) struct TrackTextSwap {
    pub from_title: String,
    pub from_artist: String,
    pub from_album: String,
    pub seq: u64,
    /// 新内容进入方向：+1 从下（下一首），-1 从上（上一首）。
    pub direction: f32,
    pub changed_at: Instant,
}

impl TrackTextSwap {
    /// 只在动画窗口内渲染旧文案；窗口外直接显示新内容，切页回来不会重播。
    pub(crate) fn active(&self) -> bool {
        self.changed_at.elapsed() < ui::motion::duration::CONTENT * 2
    }
}

/// 一次歌单切换的统一事务：所有元素共用同一个开始时刻和切换序号。
///
/// 旧实现让标题、头图、列表、色板各自记录时间，快速 A → B → C 时容易出现
/// 一部分重播、一部分继续旧动画。现在只在这里记一份时间基准。
pub(crate) struct PlaylistTransition {
    pub(crate) from_index: usize,
    pub(crate) to_index: usize,
    pub(crate) started_at: Instant,
    pub(crate) sequence: u64,
}

/// 一个独立插值的 0..1 值；重新设目标时从当前值出发。
#[derive(Clone, Copy)]
pub(crate) struct RowAnim {
    pub from: f32,
    pub to: f32,
    pub started: Instant,
    pub duration: Duration,
    pub seq: u64,
}

impl RowAnim {
    pub(crate) fn new(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            started: Instant::now(),
            duration: Duration::ZERO,
            seq: 0,
        }
    }

    /// 当前值（按动画实际使用的 ease-out-quint 估算）。
    pub(crate) fn current(&self, now: Instant) -> f32 {
        if self.duration.is_zero() {
            return self.to;
        }
        let t = (now.saturating_duration_since(self.started).as_secs_f32()
            / self.duration.as_secs_f32())
        .clamp(0.0, 1.0);
        let eased = 1.0 - (1.0 - t).powi(5);
        self.from + (self.to - self.from) * eased
    }

    /// 换目标：从当前值续接，不跳回 0/1。
    pub(crate) fn retarget(&mut self, to: f32, duration: Duration, now: Instant) {
        if (self.to - to).abs() < f32::EPSILON {
            return;
        }
        self.from = self.current(now);
        self.to = to;
        self.started = now;
        self.duration = duration;
        self.seq = self.seq.wrapping_add(1);
    }

    /// 动画结束后把起点收敛到终点。
    ///
    /// 不做这一步的话，行会一直走 `with_animation` 分支，动画元素和它的
    /// element state 会一直挂着；行离开/重新挂载时还可能从旧的 `from` 重播。
    pub(crate) fn settle(&mut self, now: Instant) -> bool {
        if self.duration.is_zero() {
            return false;
        }
        if now.saturating_duration_since(self.started) < self.duration {
            return false;
        }
        self.from = self.to;
        self.duration = Duration::ZERO;
        true
    }
}

/// 侧栏一行自己的两个动画：背景透明度与文字亮度。
#[derive(Clone, Copy)]
pub(crate) struct SidebarRowAnim {
    pub bg: RowAnim,
    pub text: RowAnim,
    /// 这一行当前是否在指针下；每行各记一份，不依赖悬停事件的先后顺序。
    pub hovered: bool,
}

impl SidebarRowAnim {
    pub(crate) fn new(selected: bool, hovered: bool) -> Self {
        let bg = if selected {
            0.13
        } else if hovered {
            0.07
        } else {
            0.0
        };
        Self {
            bg: RowAnim::new(bg),
            text: RowAnim::new(if selected { 1.0 } else { 0.0 }),
            hovered,
        }
    }

    /// 悬停进出：只重设背景目标，选中行始终 13% 白。
    pub(crate) fn set_hovered(&mut self, hovered: bool, selected: bool, now: Instant) -> bool {
        if self.hovered == hovered {
            return false;
        }
        self.hovered = hovered;
        if selected {
            return true;
        }
        let target = if hovered { 0.07 } else { 0.0 };
        let duration = if hovered {
            ui::motion::duration::HOVER
        } else {
            ui::motion::duration::SIDEBAR_HOVER_OUT
        };
        self.bg.retarget(target, duration, now);
        true
    }
}

/// 「正在播放」行的高亮过渡：旧行淡出、新行淡入，序号和主题色一起变化。
#[derive(Default)]
pub(crate) struct NowPlayingFade {
    pub current: Option<String>,
    pub previous: Option<String>,
    pub changed_at: Option<Instant>,
}

impl NowPlayingFade {
    /// 记录当前曲目变化。返回是否发生了变化。
    pub(crate) fn note(&mut self, next: Option<String>) -> bool {
        if self.current == next {
            return false;
        }
        self.previous = self.current.take();
        self.current = next;
        self.changed_at = Some(Instant::now());
        true
    }

    /// 本次高亮过渡的进度（0..1）。渲染时取一次，供列表行闭包使用。
    pub(crate) fn progress(&self) -> f32 {
        match self.changed_at {
            Some(at) => ui::motion::progress(at, ui::motion::duration::PLAYING),
            None => 1.0,
        }
    }

    /// 过渡是否还在进行（渲染时据此请求下一帧）。
    pub(crate) fn animating(&self) -> bool {
        self.changed_at
            .is_some_and(|at| at.elapsed() < ui::motion::duration::PLAYING)
    }
}

/// 「正在播放」行的高亮强度：旧行从 1 连续降到 0，新行从 0 升到 1。
///
/// `id` 可以是完整 track id，也可以只是本地路径：队列行传完整 id，
/// 本地列表行传路径，两种写法都在这里归一。
pub(crate) fn playing_strength(
    current: Option<&str>,
    previous: Option<&str>,
    t: f32,
    id: &str,
) -> f32 {
    let matches = |candidate: &str| {
        candidate == id
            || candidate
                .strip_prefix(sodam_core::local::LOCAL_ID_PREFIX)
                .is_some_and(|path| path == id)
    };
    if current.is_some_and(matches) {
        t
    } else if previous.is_some_and(matches) {
        1.0 - t
    } else {
        0.0
    }
}

/// 队列删除后的一小段时间：被删的行先用一层「幽灵」淡出，
/// 下面的行同时上移归位。
pub(crate) struct QueueRemoval {
    pub epoch: u64,
    /// 被删行在虚拟列表里的槽位。
    pub slot: usize,
    pub track: TrackItem,
    /// 删除时的滚动偏移，决定幽灵行的屏幕位置。
    pub scroll_top: f32,
    pub at: Instant,
}

/// 控件悬停监听器的具体类型（避免在 `impl Trait` 里泄露 `Context` 的生命周期）。
pub(crate) type HoverListener = Box<dyn Fn(&bool, &mut gpui::Window, &mut gpui::App) + 'static>;

/// 窗口外壳与输入/设置页滚动状态。
pub(crate) struct ShellState {
    /// 自绘标题栏拖拽区的按下锚点：按下只记录，移动超过阈值才交给合成器，
    /// 否则合成器会抢走指针，双击最大化收不到第二次按下（见 ui::titlebar）。
    pub(crate) titlebar_anchor: ui::titlebar::DragAnchor,
    /// 顶栏搜索框的编辑状态（本地曲库过滤）。
    pub(crate) search_field: ui::text_field::TextField,
    pub(crate) search_focus: gpui::FocusHandle,
    /// 搜索框在窗口里的位置：输入法候选窗要贴在这里。
    pub(crate) search_bounds: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// 侧栏歌单列表的滚动句柄（滚轮缓动 + 与主列表隔离）。
    pub(crate) sidebar_scroll: ScrollHandle,
    /// 设置页滚动与分节状态。
    pub(crate) settings_scroll: ScrollHandle,
    pub(crate) settings_active_section: usize,
    pub(crate) settings_scroll_lock_until: Option<Instant>,
    pub(crate) settings_slider_drag: Option<&'static str>,
}

impl ShellState {
    pub(crate) fn new(cx: &mut Context<Root>) -> Self {
        Self {
            titlebar_anchor: std::rc::Rc::new(std::cell::Cell::new(None)),
            search_field: ui::text_field::TextField::default(),
            search_focus: cx.focus_handle(),
            search_bounds: std::rc::Rc::new(std::cell::Cell::new(None)),
            sidebar_scroll: ScrollHandle::new(),
            settings_scroll: ScrollHandle::new(),
            settings_active_section: 0,
            settings_scroll_lock_until: None,
            settings_slider_drag: None,
        }
    }
}

/// 底部状态行与全局轻提示队列。
pub(crate) struct FeedbackState {
    /// 底部状态行：普通操作反馈的文案与生命周期（渲染见 `ui::status_line`）。
    pub(crate) status_line: ui::status_line::StatusLine,
    /// 全局 message 队列与计时去重集合。
    pub(crate) messages: Vec<ui::message::Message>,
    pub(crate) next_message_id: u64,
    pub(crate) message_timers: HashSet<u64>,
}

impl FeedbackState {
    pub(crate) fn new(status_line: ui::status_line::StatusLine) -> Self {
        Self {
            status_line,
            messages: Vec::new(),
            next_message_id: 0,
            message_timers: HashSet::new(),
        }
    }
}

/// 本地曲库、扫描状态、搜索缓存与列表选择。
pub(crate) struct LocalState {
    /// 本地音乐库的扫描结果（`None` = 还没扫或没选文件夹）。
    ///
    /// 用 `Arc` 缓存：整库可能上万首，渲染时每个列表行都要读，clone 一次句柄比
    /// 每次重算便宜得多；扫描在线程里跑完整体替换，不原地改。
    pub(crate) library: Option<Arc<sodam_core::local::LocalLibrary>>,
    /// 正在扫描（决定页面显示「正在扫描」而不是空态）。
    pub(crate) loading: bool,
    /// 本地扫描的加载指示延后出现（任务很快完成就不闪一下 spinner）。
    pub(crate) loading_visible: bool,
    pub(crate) scan_generation: u64,
    /// 扫描失败的可见原因（读不到目录等）；`None` = 没有失败。
    pub(crate) error: Option<String>,
    /// 最近一次扫描记录的目录指纹（后台热更新监听用）。
    pub(crate) fingerprint: Option<u64>,
    /// 当前选中的歌单下标（`0` 恒为「全部歌单」）。
    pub(crate) selected: usize,
    /// 搜索结果的缓存（查询词、曲库指针、结果）：播放中每帧重绘时不再全库扫描。
    pub(crate) search_cache: Option<(String, usize, Arc<Vec<LocalTrack>>)>,
    /// 本地曲目列表的滚动句柄。
    pub(crate) scroll: UniformListScrollHandle,
}

impl Default for LocalState {
    fn default() -> Self {
        Self {
            library: None,
            loading: false,
            loading_visible: false,
            scan_generation: 0,
            error: None,
            fingerprint: None,
            selected: 0,
            search_cache: None,
            scroll: UniformListScrollHandle::new(),
        }
    }
}

/// 播放会话、队列快照/抽屉、进度插值与右键菜单状态。
pub(crate) struct PlaybackState {
    /// 真实播放过的曲目 id（最近在后）。用于队列抽屉的「已播放」分区；
    /// 不能用「当前下标之前」来推 —— 那会把跳过的歌也算进去（实测踩过）。
    pub played_history: Vec<String>,
    /// 启动时读到的上次会话与进度：曲库扫完后按它们恢复（只尝试一次）。
    pub(crate) saved_session: Option<PlaybackSession>,
    pub(crate) saved_checkpoint: Option<PlaybackCheckpoint>,
    /// 本次启动是否还要恢复上次会话（扫描完成后清掉）。
    pub(crate) session_pending: bool,
    pub(crate) playback_generation: u64,
    /// 只有这次装载的快照可以保存进度。
    pub(crate) checkpoint_load_seq: Option<u64>,
    /// 下一次 `start_track` 要装载到的秒数并保持暂停；`None` = 正常从头播放。
    pub(crate) resume_at: Option<f64>,
    /// 会话与播放进度的后台单写者。
    pub(crate) session_writer: SessionWriter,
    /// 上次写进进度文件的曲目与播放状态：切歌/暂停立刻落盘，播放中每 5 秒一次。
    pub(crate) checkpoint_track: String,
    pub(crate) checkpoint_playing: bool,
    pub(crate) checkpoint_at: Instant,
    /// 播放请求序号：每次 start_track +1。
    ///
    /// 作用：装载是异步的，如果用户在 A 装载途中换了 B，
    /// A 完成时必须**作废**，否则会把正在播的 B 顶掉（实测踩过）。
    pub(crate) play_seq: u64,
    /// 播放错误（显示在播放栏：错误必须有地方可见）。
    pub error: Option<String>,
    /// 交给音频线程的装载序号；避免同一曲目重载/失败时永久 loading。
    pub(crate) pending_engine_load: Option<u64>,
    /// 正在加载的曲目：非空时播放栏显示 loading，且进度条不可拖。
    pub pending_track: Option<TrackItem>,
    /// 已处理过的完成事件（曲目结束序号 + 跳转序号）。
    pub(crate) last_finished_seq: u64,
    pub(crate) last_seek_seq: u64,
    /// 拖动进度条时的预览位置（0.0~1.0）：拖动中只改它，松手才真跳。
    pub progress_preview: Option<f32>,
    /// 进度插值锚点：心跳拿到新的 position 时重置，播放中每帧按经过时间外推。
    pub(crate) progress_anchor_at: Instant,
    pub(crate) progress_anchor_seconds: f64,
    pub(crate) progress_anchor_track: String,
    /// 队列快照（含版本号）：避免抽屉每帧深拷贝整条队列。
    pub queue_cache: (u64, Arc<Vec<TrackItem>>),
    /// 队列抽屉是否展开。
    pub queue_open: bool,
    /// 队列正在播放关闭动画：面板还没卸载，等滑出结束再移除。
    pub(crate) queue_closing: bool,
    /// 队列抽屉的滚动句柄（打开时锚到「正在播放」）。
    pub queue_scroll: UniformListScrollHandle,
    /// 队列右键菜单。
    pub queue_menu: Option<QueueMenu>,
    /// 曲目右键菜单。
    pub(crate) track_menu: Option<TrackMenu>,
    /// 进度条轨道在窗口里的位置（画布测量，鼠标事件据此换算 seek 位置）。
    pub progress_track_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    /// 音量轨道在窗口里的位置（画布测量，鼠标事件据此换算音量）。
    pub volume_track_bounds: Arc<Mutex<Option<Bounds<Pixels>>>>,
    /// 当前枚举到的系统音频输出设备名称列表。
    pub(crate) output_devices: Vec<String>,
}

impl PlaybackState {
    pub(crate) fn new(
        saved_session: Option<PlaybackSession>,
        saved_checkpoint: Option<PlaybackCheckpoint>,
        session_pending: bool,
        playback_generation: u64,
        session_dir: PathBuf,
        last_finished_seq: u64,
        last_seek_seq: u64,
    ) -> Self {
        let now = Instant::now();
        Self {
            played_history: Vec::new(),
            saved_session,
            saved_checkpoint,
            session_pending,
            playback_generation,
            checkpoint_load_seq: None,
            resume_at: None,
            session_writer: SessionWriter::new(session_dir),
            checkpoint_track: String::new(),
            checkpoint_playing: false,
            checkpoint_at: now,
            play_seq: 0,
            error: None,
            pending_engine_load: None,
            pending_track: None,
            last_finished_seq,
            last_seek_seq,
            progress_preview: None,
            progress_anchor_at: now,
            progress_anchor_seconds: 0.0,
            progress_anchor_track: String::new(),
            queue_cache: (0, Arc::new(Vec::new())),
            queue_open: false,
            queue_closing: false,
            queue_scroll: UniformListScrollHandle::new(),
            queue_menu: None,
            track_menu: None,
            progress_track_bounds: Arc::new(Mutex::new(None)),
            volume_track_bounds: Arc::new(Mutex::new(None)),
            output_devices: Vec::new(),
        }
    }
}

/// 封面解码、主题色板过渡与缩略图/头图缓存。
pub(crate) struct ArtworkState {
    /// 当前曲目的封面（有封面才有值；异步准备，晚到不覆盖新曲目）。
    pub(crate) current: Option<ArtworkView>,
    /// 当前选中的歌单封面：没在播放时用它给整窗背景兜底。
    pub(crate) playlist: Option<ArtworkView>,
    /// 当前生效的封面色板（渐变的起点/中途值）。
    pub(crate) palette_current: Palette,
    /// 正在进行的色板渐变；由渲染帧推进（不再用 16ms 定时器）。
    pub(crate) palette_anim: Option<PaletteAnim>,
    /// 封面异步请求序号：旧请求回来时不能覆盖新曲目。
    pub(crate) seq: u64,
    pub(crate) pending: bool,
    /// 歌单封面异步请求序号（选中的歌单可能很快又被换掉）。
    pub(crate) playlist_seq: u64,
    /// 曲目缩略图缓存：绝对路径 → 96px PNG（`None` = 这首歌没有内嵌封面）。
    ///
    /// 用 `Arc` 包一层：列表渲染每帧都要把快照交给 `uniform_list` 的闭包，
    /// 深拷贝几百个路径会把滚动拖卡。
    pub(crate) thumbs: Arc<HashMap<String, Option<PathBuf>>>,
    /// 缩略图对应的色板：切歌时不等全尺寸封面准备完，先用它开始颜色过渡。
    pub(crate) palettes: HashMap<String, Option<Palette>>,
    /// 预热时顺手落盘的全尺寸封面：切歌时直接读这个文件，
    /// 不再为了一首歌重新走一遍 lofty 标签解析。
    pub(crate) files: HashMap<String, PathBuf>,
    /// 歌单头图缓存：歌单下标 → 320px PNG（每张歌单只取第一首有封面的歌）。
    pub(crate) hero_thumbs: HashMap<usize, PathBuf>,
    /// 320px 头图对应的源文件；用来判断 96→320 是否只是同一张图升级。
    pub(crate) hero_sources: HashMap<usize, String>,
    /// 已在请求中的缩略图，避免同一行每帧重复排队。
    pub(crate) requests: HashSet<String>,
    /// 缩略图预热代数：重新扫描后旧任务的结果直接丢弃。
    pub(crate) prewarm_seq: u64,
    /// 头图当前显示的是哪个歌单、哪张源封面；用于区分「换歌单」和「同图升级」。
    pub(crate) hero_shown: Option<(usize, Option<String>)>,
    /// 侧栏品牌徽标缓存（尺寸，位图）。
    pub(crate) sidebar_logo: Option<(i32, Arc<RenderImage>)>,
}

impl Default for ArtworkState {
    fn default() -> Self {
        Self {
            current: None,
            playlist: None,
            palette_current: Palette::NEUTRAL_DARK,
            palette_anim: None,
            seq: 0,
            pending: false,
            playlist_seq: 0,
            thumbs: Arc::new(HashMap::new()),
            palettes: HashMap::new(),
            files: HashMap::new(),
            hero_thumbs: HashMap::new(),
            hero_sources: HashMap::new(),
            requests: HashSet::new(),
            prewarm_seq: 0,
            hero_shown: None,
            sidebar_logo: None,
        }
    }
}

/// 歌词加载、排版缓存、高亮行同步与滚动跟随状态。
pub(crate) struct LyricsState {
    /// 当前曲目的歌词（内嵌歌词 / 侧车 .lrc）。
    pub(crate) data: Option<Arc<Lyrics>>,
    /// 歌词排版缓存：断句、动态行高与累计偏移；歌词或面板宽度变化时重建。
    pub(crate) layout: Option<views::player::LyricsLayout>,
    /// 歌词对应的曲目 id，避免晚到的结果贴到新曲目上。
    pub(crate) for_track: Option<String>,
    /// 歌词异步请求序号。
    pub(crate) seq: u64,
    /// 当前高亮的歌词行。
    pub(crate) active: Option<usize>,
    /// 上一帧高亮的行：用于让「刚离开当前行」平滑缩小。
    pub(crate) prev_active: Option<usize>,
    pub(crate) prev_growth: f32,
    /// 歌词缩放动画代次：每次换行换一个元素 id，动画才会重播。
    pub(crate) anim_seq: u64,
    /// 最近一次换行的时刻：旧行保留「已唱完」样式做退场动画，超时后切回普通样式。
    pub(crate) switch_at: Option<Instant>,
    /// 歌词列表的滚动句柄（跟随当前行居中）。
    pub(crate) scroll: ScrollHandle,
    /// 上一次居中的行号：行号变化或手动滚开后重新锚定。
    pub(crate) scroll_line: Option<usize>,
    pub(crate) scroll_stagger: Option<(Instant, f32)>,
    pub(crate) last_seek: Option<Instant>,
    /// 用户手动滚歌词后的暂停跟随时间。
    pub(crate) hold_until: Option<Instant>,
    /// 译文开关动画：代次、起始透明度、起始时刻。
    pub(crate) translation_seq: u64,
    pub(crate) translation_from: f32,
    pub(crate) translation_at: Option<Instant>,
    /// 调试构建专用：逐字/行级歌词延迟补偿（毫秒，正值延后高亮，负值提前高亮）。
    #[cfg(debug_assertions)]
    pub(crate) debug_offset_ms: i64,
    #[cfg(debug_assertions)]
    pub(crate) debug_track_left: Option<f32>,
}

impl LyricsState {
    pub(crate) fn new(translation_from: f32) -> Self {
        Self {
            data: None,
            layout: None,
            for_track: None,
            seq: 0,
            active: None,
            prev_active: None,
            prev_growth: 0.0,
            anim_seq: 0,
            switch_at: None,
            scroll: ScrollHandle::new(),
            scroll_line: None,
            scroll_stagger: None,
            last_seek: None,
            hold_until: None,
            translation_seq: 0,
            translation_from,
            translation_at: None,
            #[cfg(debug_assertions)]
            debug_offset_ms: 0,
            #[cfg(debug_assertions)]
            debug_track_left: None,
        }
    }
}

/// 界面动效状态：悬停、交叉淡化、侧栏指示器、队列重排、平滑滚动与流光背景。
pub(crate) struct MotionState {
    /// 侧栏上一次渲染时选中的歌单下标（只用于检测变化）。
    pub(crate) sidebar_selection_shown: usize,
    /// 播放页打开时隐藏侧栏选中；这里记录可见状态，隐藏/恢复都用同一套淡出。
    pub(crate) sidebar_selection_visible: bool,
    /// 每个歌单行独立的背景/文字动画状态。
    pub(crate) sidebar_rows: HashMap<usize, SidebarRowAnim>,
    /// 细条标记的起点与代次；相邻行滑动，远距离交叉淡化。
    pub(crate) sidebar_marker_from: usize,
    pub(crate) sidebar_marker_seq: u64,
    /// 全窗控件的悬停淡入淡出状态（按钮等非列表控件）。
    pub(crate) hovers: ui::motion::HoverStates,
    pub(crate) local_hover: ui::motion::RowHover,
    pub(crate) search_hover: ui::motion::RowHover,
    pub(crate) queue_hover: ui::motion::RowHover,
    pub(crate) lyrics_hover: ui::motion::RowHover,
    /// 搜索框上一次渲染时的查询词：结果集变化后重置悬停行，避免高亮错位。
    pub(crate) search_hover_query: Option<String>,
    /// 曲目文字（标题/歌手/专辑）的交叉淡化状态。
    pub(crate) track_text_shown: Option<(String, String, String)>,
    pub(crate) track_text_swap: Option<TrackTextSwap>,
    pub(crate) track_text_seq: u64,
    /// 下一次文字交换的进入方向：+1 下一首 / -1 上一首 / 0 默认。
    pub(crate) track_swap_dir: f32,
    /// 当前歌单切换事务（标题/头图/列表共用同一时间基准）。
    pub(crate) playlist_transition: Option<PlaylistTransition>,
    pub(crate) playlist_transition_seq: u64,
    /// 封面双层交叉淡化：歌单头图 / 播放栏小封面 / 播放页大封面。
    pub(crate) hero_cover_fade: ui::motion::CoverFade,
    pub(crate) bar_cover_fade: ui::motion::CoverFade,
    pub(crate) page_cover_fade: ui::motion::CoverFade,
    /// 播放/暂停、播放模式、静音图标的交叉淡化。
    pub(crate) play_icon_shown: bool,
    pub(crate) play_icon_seq: u64,
    pub(crate) mode_icon_shown: &'static str,
    pub(crate) mode_icon_seq: u64,
    pub(crate) mute_icon_shown: bool,
    pub(crate) mute_icon_seq: u64,
    /// 搜索框焦点描边的过渡（只在状态真正变化时换代次，首帧不闪）。
    pub(crate) search_focus_shown: bool,
    pub(crate) search_focus_seq: u64,
    /// 曲目右键菜单动画代次。
    pub(crate) track_menu_seq: u64,
    /// 正在播放行的高亮过渡。
    pub(crate) now_playing_fade: NowPlayingFade,
    /// 队列删除后的幽灵行与重排动画。
    pub(crate) queue_removal: Option<QueueRemoval>,
    /// 队列删除重排的代次：每次删除换一个动画 id，行才会重新播归位动画。
    pub(crate) queue_reflow_seq: u64,
    /// 队列右键菜单的弹出/收起动画。
    pub(crate) queue_menu_seq: u64,
    pub(crate) queue_menu_closing: bool,
    /// 队列开合动画代次：每次开/关换一个元素 id，动画才会重播。
    pub(crate) queue_anim_seq: u64,
    /// 队列开合动画的起始时刻。只在动画窗口内挂 `with_animation`；
    /// 窗口外直接落最终位置，避免页面后续重绘时动画状态丢失、面板回到屏外。
    pub(crate) queue_anim_at: Option<Instant>,
    /// 滚轮平滑滚动状态：每个列表一个槽位，逐帧缓动推进。
    pub(crate) scroll_anims: ui::smooth_scroll::ScrollAnims,
    pub(crate) flow_clock: ui::backdrop::FlowClock,
    pub(crate) light_mode_anim: Option<(f32, f32, Instant)>,
    pub(crate) flow_mix_anim: Option<(f32, f32, Instant)>,
    pub(crate) flow_target: f32,
}

impl MotionState {
    pub(crate) fn new(initial_mode_icon: &'static str, initial_flow: f32) -> Self {
        Self {
            sidebar_selection_shown: 0,
            sidebar_selection_visible: true,
            sidebar_rows: HashMap::new(),
            sidebar_marker_from: 0,
            sidebar_marker_seq: 0,
            hovers: ui::motion::HoverStates::default(),
            local_hover: ui::motion::RowHover::default(),
            search_hover: ui::motion::RowHover::default(),
            queue_hover: ui::motion::RowHover::default(),
            lyrics_hover: ui::motion::RowHover::default(),
            search_hover_query: None,
            track_text_shown: None,
            track_text_swap: None,
            track_text_seq: 0,
            track_swap_dir: 0.0,
            playlist_transition: None,
            playlist_transition_seq: 0,
            hero_cover_fade: Default::default(),
            bar_cover_fade: Default::default(),
            page_cover_fade: Default::default(),
            play_icon_shown: false,
            play_icon_seq: 0,
            mode_icon_shown: initial_mode_icon,
            mode_icon_seq: 0,
            mute_icon_shown: false,
            mute_icon_seq: 0,
            search_focus_shown: false,
            search_focus_seq: 0,
            track_menu_seq: 0,
            now_playing_fade: NowPlayingFade::default(),
            queue_removal: None,
            queue_reflow_seq: 0,
            queue_menu_seq: 0,
            queue_menu_closing: false,
            queue_anim_seq: 0,
            queue_anim_at: None,
            scroll_anims: ui::smooth_scroll::ScrollAnims::default(),
            flow_clock: ui::backdrop::FlowClock::default(),
            light_mode_anim: None,
            flow_mix_anim: None,
            flow_target: initial_flow,
        }
    }
}
