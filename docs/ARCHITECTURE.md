# 架构

## 总览

```text
┌────────────────────────── crates/sodam（GPUI 层） ───────────────────────────┐
│ Root（app.rs，15 个顶层字段）                                                 │
│  ├── 顶层核心对象：language / settings / queue / engine / preferences_writer  │
│  │                 workspace_focus / player_view_open / settings_open         │
│  ├── 分组子状态（app_state.rs）                                               │
│  │    ├── shell      窗口外壳、标题栏锚点、搜索框、侧栏/设置页滚动             │
│  │    ├── feedback   底部状态行与全局轻提示队列                                │
│  │    ├── local      曲库快照、扫描状态/代数/指纹、搜索缓存、选择与滚动        │
│  │    ├── playback   会话/进度恢复、播放序号、队列抽屉/右键菜单、设备列表      │
│  │    ├── art        封面视图、主题色板过渡、缩略图/头图缓存                   │
│  │    ├── lyrics     歌词数据、排版缓存、高亮同步、译文动画、滚动锚点          │
│  │    └── motion     悬停、交叉淡化、侧栏指示器、队列重排、流光与平滑滚动      │
│  ├── 逻辑拆分（impl Root）                                                    │
│  │    ├── app_actions.rs   播放、队列、音量、主题/语言、诊断日志动作           │
│  │    ├── app_local.rs     选文件夹、扫描、自动热更新监听、歌单切换与播放      │
│  │    ├── app_artwork.rs   内嵌封面异步加载、缩略图预热、切歌色板过渡          │
│  │    ├── app_lyrics.rs    内嵌/侧车歌词加载、逐字进度与当前行同步             │
│  │    ├── app_scroll.rs    列表与歌词滚轮平滑滚动                              │
│  │    ├── app_text.rs      搜索框输入法与文本编辑绑定                          │
│  │    └── app_theme.rs     浅色/深色与主题色应用                               │
│  ├── 页面视图（views/）                                                       │
│  │    ├── local.rs         本地音乐页：歌单头图、曲目表与右键菜单              │
│  │    ├── player/          「正在播放」沉浸页                                  │
│  │    │    ├── mod.rs           大封面、曲目信息与双栏布局                     │
│  │    │    ├── lyrics_layout.rs 动态规划平衡断句、动态行高与排版缓存           │
│  │    │    └── lyrics_view.rs   滚动跟随、逐字扫色、立体透视与调试延迟条       │
│  │    └── settings.rs      设置页：外观、歌词、音频（响度/PEQ/设备）、快捷键   │
│  ├── 通用 UI（ui/）                                                           │
│  │    ├── player_bar.rs    底部播放条、全宽进度线、音量、播放模式              │
│  │    ├── queue_drawer.rs  右侧 420px 虚拟滚动队列抽屉                         │
│  │    ├── sidebar.rs       侧边栏：本地音乐、文件夹歌单与设置入口              │
│  │    ├── topbar.rs        顶栏搜索、文件夹/扫描、译文与主题开关               │
│  │    ├── titlebar.rs      自绘标题栏拖拽锚点与窗口控制                        │
│  │    ├── backdrop.rs      9 阶主题色与多色流光背景                            │
│  │    ├── text_field.rs    搜索框文本编辑、选区、撤销/重做与 IME               │
│  │    ├── smooth_scroll.rs 弹簧/阻尼平滑滚动物理模型                           │
│  │    ├── motion.rs        统一时长、缓动、悬停与交叉淡化                      │
│  │    ├── theme.rs         封面取色主题、深/浅色板、尺寸与共享颜色             │
│  │    ├── status_line.rs   底部状态行出口                                      │
│  │    ├── message.rs       全局轻提示出口                                      │
│  │    ├── icons.rs         SVG/品牌资源加载                                    │
│  │    ├── spinner.rs       延迟出现的加载指示                                  │
│  │    └── i18n.rs          中英文词典与静态守卫                                │
│  ├── taskbar_player/       Windows 任务栏快捷播控（UIA 探测/几何/宿主/视图）   │
│  ├── media/                MPRIS（Linux）/ SMTC（Windows）/ Now Playing        │
│  ├── single_instance.rs    单实例互斥与唤醒                                    │
│  ├── shortcuts.rs          全局/应用内快捷键解析                               │
│  ├── menus.rs              系统菜单装配                                        │
│  └── tray.rs               托盘与托盘菜单                                      │
└───────────────────────────────────────────────────────────────────────────────┘
                                 │
                                 ▼
┌──────────────────── crates/sodam-core（领域层，无 GPUI，不联网） ─────────────┐
│ config       Settings 读写、原子落盘（含音频设备 / EQ / 歌词外观等配置）       │
│ local        「文件夹即歌单」扫描与轻量目录指纹（library_fingerprint）         │
│ pinyin       歌单按拼音首字母排序                                              │
│ artwork      内嵌封面解码、OKLab 聚类取色、9 阶主题色板                        │
│ lyrics       内嵌 LRC/USLT + 同名 .lrc / .ttml 逐字解析、非歌词标记过滤        │
│ models       TrackItem（id = "local:" + 绝对路径）                             │
│ queue        当前曲目、随机轮次、插播下一首、列表循环 / 单曲循环 / 随机        │
│ audio/       播放引擎（rodio + Symphonia，专属线程）                           │
│   ├── mod.rs     PlaybackSnapshot / PlaybackEngine / 命令与进度快照            │
│   ├── dsp.rs     FadeSource（淡入淡出）/ LoudnessSource / EqSource（零锁回调） │
│   ├── device.rs  设备枚举、指定/默认打开、错误分类、卡死看门狗、默认设备探测   │
│   └── thread.rs  命令循环、播放器重建与无缝输出设备热切换                      │
│ eq           参数均衡器（RBJ Biquad、内置预设、AutoEQ/EAPO .txt 导入、无锁更新）│
│ loudness     EBU R128 响度分析、True Peak 测量与缓存（ebur128）                │
│ session      播放会话与断点续播进度后台单写者                                  │
│ preferences  音量/静音等偏好后台单写者（防抖 + 退出刷尾）                      │
│ log_outlet   本机诊断日志（按大小轮转 + 内存降级）                             │
└───────────────────────────────────────────────────────────────────────────────┘
```

应用**不联网**：没有 HTTP 客户端、没有账号、没有 Cookie。之前走
libresoda / libmssdk 的在线能力（搜索、推荐、收藏、缓存下载、播放上报、签名）
已于 2026-11 移除，历史实现见 git 历史。

## 状态模型

`Root` 是 GPUI 侧唯一根实体，顶层仅保留核心对象与 7 个分组子状态
（`shell` / `feedback` / `local` / `playback` / `art` / `lyrics` / `motion`，
定义于 `crates/sodam/src/app_state.rs`）。子模块不保存第二份全局状态，只读
`&Root` 或通过 `cx.listener` / entity update 派发动作。

当前曲目的取值顺序是：

```text
playback.pending_track（正在装载的新歌）
  → queue.current()（已生效的当前歌）
```

这样可以避免切歌时出现“界面显示 A、耳朵听到 B”的竞态。

反馈分两条通道，各管一件事：

- **状态行**（`Root::feedback.status_line` → `ui::status_line`）：普通操作反馈
  （扫描、播放、模式切换…）的固定出口，渲染在播放栏上方。写入方只管「写什么」；
  去重、超时与切页清空都在这一处。
- **全局 message**（`ui::message`）：需要用户注意的事件（快捷键冲突、
  文件失效、设置保存失败）。同一来源用稳定 key 替换，最多同时 4 条。
  这类事件同时写状态行：轻提示 3 秒就走，状态行留到 5 秒。

## 线程与异步

1. 本地库扫描、文件存在性检查、轻量目录指纹监听（3 秒轮询 + 防抖热更新）放到
   `cx.background_spawn`；
2. 完成后用 `cx.spawn` + entity update 回到 GPUI 实体上下文，然后 `cx.notify()`；
3. 带顺序语义的装载与扫描使用 `play_seq` / `local.scan_generation` / `art.seq` /
   `lyrics.seq` 丢弃过期结果；
4. 音频线程独立于 GPUI，通过 channel 接收命令，通过 snapshot 与原子变量共享状态。

## 播放与 DSP 链路

```text
LocalTrack（扫描产出：路径 + 标签）
  → TrackItem（id = "local:" + path）
  → PlaybackEngine::load_at(track, path, pos, paused) → 装载序号
  → rodio Decoder（Symphonia）
  → LoudnessSource（EBU R128 增益平滑）
  → EqSource（RBJ Biquad 参数均衡器，修订号零锁切换）
  → FadeSource（暂停/恢复 150ms、切歌/Seek 80ms smoothstep 淡入淡出）
  → rodio Player（专属线程，audio/thread.rs）
  → snapshot: track_id / title / playing / position / duration / error
```

播放结束时音频线程标记 `finished`；GPUI 心跳按序号（`finished_seq`/`seek_seq`）
去重后自动续播：普通与随机模式推进队列，单曲循环原地重播。
装载失败（文件被移走、解码失败）只给一句可行动的原因（状态行 + 轻提示），
不自动跳歌；下一步由用户决定。

装载成功/失败都回执 `load_seq`，心跳据此退出 loading，不再只比较 track id。
输出设备错误或非暂停状态下 15 秒无进度会释放失效输出并报告错误；用户再次点播放时
重新打开文件与设备，不会因为启动/休眠后的一次设备失败而永远不可播放。

输出设备支持两种热切换路径（`audio/device.rs` + `audio/thread.rs`）：
- 用户在设置页指定输出设备时，直接重建输出并从原位置续播；
- 选择系统默认时，播放线程每 2 秒探测一次默认设备 ID（音响 → USB 耳机），
  变化后换新输出并从原位置续播。Linux 的 cpal ALSA 后端恒为单一 `default` 设备，
  由 PipeWire/WirePlumber 自动迁移现有流。

## 封面、主题色与歌词

```text
音频文件
  ├─ lofty: 内嵌图片 → image 解码
  │    → OKLab k-means 取主色/活力色 → 9 阶主题色（base-1..9）
  │    → 整页色场 / 侧栏 / 播放栏一起随色板过渡
  └─ 同名 .ttml（逐字）或内嵌 LYRICS/USLT / 同名 .lrc
       → 时间轴 / 翻译 / offset / 非歌词标记过滤
       → views/player/lyrics_layout.rs 平衡断句缓存
       → views/player/lyrics_view.rs 逐字扫色与平滑滚动
```

- 封面与歌词都在 `cx.background_spawn` 里准备，回 UI 线程前用请求序号丢弃过期结果；
- 切歌时 9 阶色板从旧封面插值到新封面（520ms），整页颜色连续变化；
- 支持深色/浅色模式与多色流光背景平滑过渡；
- 播放页由「点击播放栏封面/标题/词按钮」展开，Esc 或返回按钮关闭；歌词行点击可跳转。

## 偏好与会话持久化

- `PreferencesWriter` 是后台单写者：音量/静音防抖保存，只合并这些字段，
  避免覆盖刚修改的主题/语言。
- `SessionWriter` 是后台单写者：保存当前队列会话与断点续播进度，切歌/暂停立刻落盘，
  播放中每 5 秒一次；所有配置写入使用同进程锁和同目录原子替换，退出刷尾。

## 导航

左侧只有「本地音乐」一个导航入口（以及文件夹歌单与底部设置入口）。
「正在播放」不是导航项，而是 `Root::player_view_open` 覆盖在内容区上的
沉浸页；点播放栏封面/标题或 `词` 按钮进入，返回按钮/`Esc` 退出。

## 队列与历史

`Queue` 保存曲目列表和当前索引；播放后的曲目进入 `playback.played_history`。
队列展示分为已播放、正在播放、接下来三段，由 `ui/queue_drawer.rs` 虚拟滚动渲染。
曲目列表与搜索结果支持右键菜单「下一首播放」（`Queue::insert_next`）与「在文件夹中显示」。

播放模式有三种，点击按「列表循环 → 单曲循环 → 随机播放」轮换，存在
`Settings.play_mode`：

- **列表循环**：播到末尾回到第一首。
- **单曲循环**：停在同一首，由播放器决定是否重播。
- **随机播放**：不洗牌队列本身（抽屉里仍是真实曲目顺序），而是预生成一整轮
  待播下标 `shuffle_round`，`advance` 依次取用；一轮播完立即重建并清空
  `history`。`history` 记录走过的下标，「上一首」沿它回退到真正播过的那首，
  `redo` 让「上一首 → 下一首」原路返回。

`shuffle_round` 与 `history` 存的都是下标，所以队列变更必须同步：
`remove` 左移、`insert_next` 插入并重排、`jump` 把目标从轮次剔除（否则会重播）。
「接下来」由 `Queue::upcoming()` 给出，与真实播放顺序一致。

## 主题与 i18n

- 支持深色/浅色模式切换，配色以当前封面 9 阶色板为底；没有封面时回到中性板。
- 界面文案使用 `ui/i18n.rs`；中文原文是稳定 key，英文由词典映射，
  词典有静态守卫测试兜底。

## 系统媒体控制与任务栏播控

- Windows：SMTC（souvlaki），挂在主窗口 HWND 上；任务栏右侧可嵌入迷你播控
  （`taskbar_player/`，UIA 空间探测 + 独立窗口宿主 + 视图 + 显隐淡入淡出）。
- macOS：Now Playing 中心（souvlaki）。
- Linux：MPRIS（`media/mpris.rs`）。
- 播放状态每 1 秒同步一次；内容没变时 publish 内部跳过。

## 打包与运行时

- Linux ARM64 使用 `packaging/arch/PKGBUILD` 生成 pacman 包。
- 安装内容：`/usr/bin/sodam`、desktop entry、hicolor icon。
- GUI 通过 `scripts/run.sh` 启动时带 `MemoryMax=2G` 护栏。
- 托盘和窗口关闭逻辑使用显式退出模式：关闭主窗口保留进程，退出走托盘菜单。
