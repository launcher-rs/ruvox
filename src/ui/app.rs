//! 主界面状态机与渲染（傻瓜模式 / 高级模式）。
//!
//! 架构文档「双界面 UI」的 `ViewMode` 落地：默认进入傻瓜模式（一屏一个大按钮），
//! 一键切到高级竖 tab 模式；两视图共享同一套录制状态机与 audio 层，
//! 切换视图不重建任何录制状态。

use std::sync::Arc;
use std::time::Duration;

use rgpui::prelude::*;
use rgpui::{
    Background, Button, ButtonVariant, ButtonVariants, Card, Context, DialogButtonProps,
    Disableable, FontWeight, ScrollableElement, Selectable, SharedString, StyledExt, Switch, Tag,
    Window, WindowExt, box_shadow, div, hsla, linear_color_stop, linear_gradient, px, relative,
    rgb, rgba,
};
use rgpui::{RadioGroup, Root, title_bar::TitleBar};
use rgpui_render::{LinearGradientSpec, SvgPath};

use crate::audio::RecordingState;
use crate::{audio, autostart, log, updater};

/// 项目仓库地址（关于页展示与打开共用，与 GitHub remote 一致）。
const REPO_URL: &str = "https://github.com/launcher-rs/ruvox";

/// 声波条逻辑画布尺寸（与 SvgPath 的 view_box 一致）。
const WAVE_WIDTH: f32 = 280.0;
const WAVE_HEIGHT: f32 = 60.0;

/// 界面模式：傻瓜模式（默认，零配置一键录制）与高级模式（竖 tab 完整配置）。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum ViewMode {
    /// 傻瓜模式：所有输出设备回环，Opus，一屏只保留主按钮与最近一条记录。
    #[default]
    Simple,
    /// 高级模式：设备、格式、目录、混音、历史与关于页全可调。
    Advanced,
}

/// 竖 tab 页签。
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ActiveTab {
    /// 录制:状态条 + 录音来源 + 开始/停止。
    #[default]
    Record,
    /// 设置:输出格式 + 保存目录 + 混音开关。
    Settings,
    /// 历史记录:分轨/混音列表 + 打开目录 + 清空。
    History,
    /// 关于:版本、开机启动、检查更新与诊断日志。
    About,
}

impl ActiveTab {
    /// 侧栏展示名。
    fn label(&self) -> &'static str {
        match self {
            ActiveTab::Record => "录制",
            ActiveTab::Settings => "设置",
            ActiveTab::History => "历史记录",
            ActiveTab::About => "关于",
        }
    }
}

/// 更新检查的界面状态（网络请求在后台执行，结果回写主实体）。
#[derive(Clone, Debug)]
enum UpdateState {
    /// 尚未检查。
    Idle,
    /// 正在请求 GitHub Releases。
    Checking,
    /// 已有检查结果。
    Done(updater::UpdateCheck),
}

/// 主界面状态。
pub struct RecorderApp {
    view_mode: ViewMode,             // 当前界面模式（傻瓜 / 高级）
    tab: ActiveTab,                  // 当前竖 tab
    devices: Vec<audio::DeviceInfo>, // 可用设备列表
    save_dir: String,                // 保存目录
    selected: usize,
    source: audio::CaptureSource,        // 高级模式采集来源预设
    format: audio::OutputFormat,         // 输出格式
    mix: bool,                           // 多设备时自动合成混音轨
    autostart: bool,                     // 开机启动开关（实时读注册表）
    update_state: UpdateState,           // 更新检查状态
    active: Option<Arc<RecordingState>>, // 进行中的录制
    player: audio::BuiltInPlayer,        // 内置录音回放(rgpui-audio)
    history: Vec<audio::HistoryEntry>,   // 录制历史(持久化)
    recent_collapsed: bool,              // 傻瓜模式「最近录音」是否折叠
    message: SharedString,
}

impl RecorderApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // 统一设备列表(输出在前、输入在后),与管线 start_recording 的下标顺序一致。
        let devices = audio::list_devices().unwrap_or_else(|e| {
            log::error(&format!("枚举音频设备失败：{e}"));
            Vec::new()
        });
        let save_dir = audio::recordings_dir().unwrap_or_else(|_| ".".into());
        let settings = audio::load_settings();
        let history = audio::load_history();
        let view_mode = if settings.simple_mode {
            ViewMode::Simple
        } else {
            ViewMode::Advanced
        };
        log::info(&format!(
            "界面初始化：{:?} 模式，{} 个设备，{} 条历史，保存目录 {save_dir}",
            view_mode,
            devices.len(),
            history.len()
        ));

        // 循环定时器:录制期间每 100ms 重绘一次(更新耗时/电平)。
        // 注意:不能是单次触发,否则鼠标不移动时界面不再刷新。
        cx.spawn(async move |this, cx| {
            let mut timer = cx.background_executor().timer(Duration::from_millis(100));
            // 托盘提示只在秒数变化时刷新，避免每 100ms 重复写系统托盘。
            let mut last_tip_sec: Option<u64> = None;
            // 播放设备热插拔每秒检查一次，避免频繁枚举 COM 端点。
            let mut last_sync = std::time::Instant::now();
            loop {
                timer.await;
                let _ = this.update(cx, |app, cx| {
                    // 内置播放器每 100ms 检查语音是否自然结束，并驱动播放进度刷新。
                    app.player.tick();
                    if let Some(state) = &app.active {
                        // 简洁模式跟随所有输出设备：耳机/扬声器插拔时自动补开或收尾回环流。
                        if last_sync.elapsed() >= Duration::from_secs(1) {
                            last_sync = std::time::Instant::now();
                            state.sync_output_devices();
                        }
                        let secs = state.elapsed_secs();
                        if last_tip_sec != Some(secs) {
                            last_tip_sec = Some(secs);
                            cx.set_tray_tooltip(&format!(
                                "Ruvox · 拾声 · ● 录制中 {}",
                                format_duration(secs as f64)
                            ));
                        }
                        cx.notify();
                    } else if last_tip_sec.take().is_some() {
                        cx.set_tray_tooltip("Ruvox · 拾声");
                    }
                    // 内置播放期间刷新进度条 / 已播时长；播放自然结束时 tick() 会清空状态。
                    if app.player.is_active() {
                        cx.notify();
                    }
                });
                timer = cx.background_executor().timer(Duration::from_millis(100));
            }
        })
        .detach();

        // 老配置文件没有 source 字段时按 all 迁移,保证升级前「录制所有设备」不丢。
        let source = settings.source.unwrap_or(if settings.all {
            audio::CaptureSource::AllDevices
        } else {
            audio::CaptureSource::SingleDevice
        });
        Self {
            view_mode,
            tab: ActiveTab::Record,
            devices,
            save_dir,
            selected: settings.selected,
            source,
            format: settings.format,
            mix: settings.mix,
            autostart: autostart::is_enabled(),
            update_state: UpdateState::Idle,
            active: None,
            player: audio::BuiltInPlayer::new(),
            history,
            recent_collapsed: true, // 默认折叠，保持傻瓜模式一屏清爽
            message: SharedString::from(""),
        }
    }

    /// 把当前界面选择写入 settings.json(配置目录),下次启动恢复。
    fn persist_settings(&self) {
        let s = audio::Settings {
            format: self.format,
            selected: self.selected,
            all: self.source == audio::CaptureSource::AllDevices,
            source: Some(self.source),
            mix: self.mix,
            simple_mode: self.view_mode == ViewMode::Simple,
        };
        if let Err(e) = audio::save_settings(&s) {
            log::warn(&format!("保存界面设置失败：{e}"));
        }
    }

    /// 切换傻瓜 / 高级模式，仅改状态并重绘，不重建录制会话，同时持久化选择。
    fn on_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = mode;
        self.persist_settings();
        log::info(&format!("切换界面模式：{mode:?}"));
        cx.notify();
    }

    /// 竖 tab 切换。
    fn on_tab(&mut self, tab: ActiveTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub fn on_select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.source = audio::CaptureSource::SingleDevice;
        self.persist_settings();
        cx.notify();
    }

    /// 切换采集来源预设(所有输出 / 所有输入 / 所有设备 / 指定单设备)。
    pub fn on_source(&mut self, index: usize, cx: &mut Context<Self>) {
        self.source = match index {
            0 => audio::CaptureSource::AllOutputs,
            1 => audio::CaptureSource::AllInputs,
            2 => audio::CaptureSource::AllDevices,
            _ => audio::CaptureSource::SingleDevice,
        };
        self.persist_settings();
        cx.notify();
    }

    pub fn on_start(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        // 先停掉内置回放，避免播放声音被「所有输出设备」回环录进新录音。
        self.player.stop();
        // 每次录制一个会话目录,分轨与混音成品都归档在里面,天然关联、方便管理。
        let ts = timestamp();
        let mut session = format!("{}\\recording-{ts}", self.save_dir);
        // 时间戳只到秒,同秒内重复录制时加序号,避免复用目录覆盖旧文件。
        let mut n = 1;
        while std::path::Path::new(&session).exists() {
            n += 1;
            session = format!("{}\\recording-{ts}-{n}", self.save_dir);
        }
        // 简洁模式不做设备/格式选择：拾取所有输出设备回环 + Opus（不含麦克风），
        // 插拔耳机/扬声器时由定时器自动补开或收尾对应回环流，避免切换播放设备漏录。
        let format = match self.view_mode {
            ViewMode::Simple => audio::OutputFormat::Opus,
            ViewMode::Advanced => self.format,
        };
        use audio::CaptureSource as Src;
        let started = match self.view_mode {
            ViewMode::Simple => audio::start_recording_all_outputs(&session, format),
            ViewMode::Advanced => match self.source {
                Src::AllOutputs => audio::start_recording_all_outputs(&session, format),
                Src::AllInputs => audio::start_recording_all_inputs(&session, format),
                Src::AllDevices => audio::start_recording(true, None, &session, format),
                Src::SingleDevice => {
                    audio::start_recording(false, Some(self.selected), &session, format)
                }
            },
        };
        match started {
            Ok(app) => {
                self.active = Some(app);
                cx.set_tray_icon(Some(include_bytes!("../../assets/tray_recording.png")));
                cx.set_tray_tooltip("Ruvox · 拾声 · ● 录制中 00:00");
                cx.set_tray_menu(crate::ui::tray::menu(true));
                let scope = match self.view_mode {
                    ViewMode::Simple => "所有输出设备回环",
                    ViewMode::Advanced => match self.source {
                        Src::AllOutputs => "所有输出设备回环",
                        Src::AllInputs => "所有输入设备",
                        Src::AllDevices => "所有设备（输出+输入）",
                        Src::SingleDevice => "单选设备",
                    },
                };
                log::info(&format!(
                    "开始录制 -> {session}（采集={scope}，格式={format:?}）"
                ));
                self.message = SharedString::from(format!("正在录制 -> {session}"));
            }
            Err(e) => {
                log::error(&format!("启动录制失败：{e}"));
                self.message = SharedString::from(format!("启动失败: {e}"));
            }
        }
        cx.notify();
    }

    /// 托盘菜单「开始 / 停止录音」入口，与界面按钮共用同一状态机。
    pub fn on_toggle_record(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            self.on_stop(cx);
        } else {
            self.on_start(cx);
        }
    }

    pub fn on_stop(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.active.take() else {
            return;
        };
        self.message = SharedString::from("正在停止(含混音)...");
        cx.set_tray_icon(Some(include_bytes!("../../assets/tray_idle.png")));
        cx.set_tray_tooltip("Ruvox · 拾声");
        cx.set_tray_menu(crate::ui::tray::menu(false));
        cx.notify();

        let msg = self.finish_recording(&app);
        self.message = SharedString::from(msg);
        cx.notify();
    }

    /// 停止录制并收尾:停流 + join 编码 worker(分轨即成品),
    /// 多设备时再混一轨方便直接取用,最后写入历史,返回展示消息。
    fn finish_recording(&mut self, app: &RecordingState) -> String {
        log::info(&format!("停止录制，耗时 {} 秒", app.elapsed_secs()));
        let mut results = audio::stop_and_finalize(app);
        // 全程无有效声音：静音分轨已在管线中删除，这里直接告知用户，不写空历史。
        if results.is_empty() {
            log::info("本次录制未检测到有效声音，未保存录音");
            return "未检测到声音，未保存录音".to_string();
        }
        // 多分轨且开了混音开关时额外混一轨(失败也不影响分轨,仅记日志)。
        if self.mix && results.len() >= 2 {
            match audio::mix_session(&results, self.format) {
                Ok(mixed) => results.insert(0, mixed),
                Err(e) => log::warn(&format!("混音跳过（分轨文件不受影响）：{e}")),
            }
        }
        self.append_history(results)
    }

    /// 把本次录制结果转成历史记录并入持久化列表(新纪录在前),
    /// 返回给用户看的摘要消息。
    fn append_history(&mut self, results: Vec<audio::RecordResult>) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let mut added: Vec<audio::HistoryEntry> = Vec::new();
        let mut msg = format!("已停止,保存 {} 个文件", results.len());
        for r in &results {
            let (path, format) = if !r.opus.is_empty() {
                (r.opus.clone(), "opus")
            } else {
                (r.wav.clone(), "wav")
            };
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            added.push(audio::HistoryEntry {
                device: r.name.clone(),
                path: path.clone(),
                format: format.to_string(),
                duration: r.duration,
                size_bytes: size,
                recorded_at: now,
            });
            msg.push_str(&format!(" · {}", file_name(&path)));
        }

        let mut history = audio::history::cap_entries(added);
        history.append(&mut self.history);
        if let Err(e) = audio::save_history(&history) {
            log::warn(&format!("写入录制历史失败：{e}"));
        }
        self.history = history;
        log::info(&format!("录制收尾完成：{} 个文件", results.len()));
        msg
    }

    pub fn on_open_folder(&mut self, cx: &mut Context<Self>) {
        self.open_dir(&self.save_dir.clone(), cx);
    }

    /// 点击录音条目：内置播放；再次点击同一条则暂停/继续。
    ///
    /// 先校验文件是否含有效音频；只有文件本身可播放而内置输出后端失败时，
    /// 才降级到系统默认播放器，避免把损坏的空录音交给外部播放器。
    pub fn on_play(&mut self, path: &str, cx: &mut Context<Self>) {
        if self.player.active_path() == Some(path) {
            let state = self.player.toggle_pause();
            self.message = SharedString::from(match state {
                audio::PlaybackState::Paused => "已暂停播放",
                _ => "继续播放",
            });
            cx.notify();
            return;
        }
        if !audio::history::is_playable_recording(path) {
            log::warn(&format!("跳过无法播放的空/损坏录音：{path}"));
            self.message = SharedString::from("该录音没有有效声音或文件已损坏，无法播放");
            cx.notify();
            return;
        }
        match self.player.play(path) {
            Ok(()) => {
                self.message = SharedString::from(format!("内置播放：{}", file_name(path)));
            }
            Err(e) => {
                log::warn(&format!("{e}（{path}），回退系统播放器"));
                open_file(path);
                self.message =
                    SharedString::from(format!("内置播放不可用，已用系统播放器打开：{e}"));
            }
        }
        cx.notify();
    }

    /// 停止内置播放并清空进度状态。
    pub fn on_stop_playback(&mut self, cx: &mut Context<Self>) {
        self.player.stop();
        self.message = SharedString::from("已停止播放");
        cx.notify();
    }

    /// 打开指定的本地目录（录音目录 / 日志目录共用）。
    ///
    /// 目录可能被用户误删，先确保存在再打开；成功/失败都给用户一句明确提示，
    /// 避免静默无反应。
    fn open_dir(&mut self, dir_arg: &str, cx: &mut Context<Self>) {
        match std::fs::create_dir_all(dir_arg) {
            Ok(()) => {
                // 转绝对路径再交给 explorer，相对路径在托盘常驻等场景下可能解析漂移。
                let dir = std::path::Path::new(dir_arg)
                    .canonicalize()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| dir_arg.to_string());
                match std::process::Command::new("explorer.exe").arg(&dir).spawn() {
                    Ok(_) => {
                        self.message = SharedString::from(format!("已打开目录: {dir}"));
                    }
                    Err(e) => {
                        log::warn(&format!("打开目录 {dir} 失败：{e}"));
                        self.message = SharedString::from(format!("打开目录失败: {e}"));
                    }
                }
            }
            Err(e) => {
                log::warn(&format!("目录 {dir_arg} 不可用：{e}"));
                self.message = SharedString::from(format!("目录不可用: {e}"));
            }
        }
        cx.notify();
    }

    /// 清空全部历史记录：只移除列表与持久化历史，不删除磁盘上的录音文件。
    pub fn on_clear_history(&mut self, cx: &mut Context<Self>) {
        let count = self.history.len();
        if count == 0 {
            return;
        }
        self.history.clear();
        if let Err(e) = audio::save_history(&self.history) {
            log::warn(&format!("清空历史后写入配置失败：{e}"));
        }
        self.message = SharedString::from(format!("已清空 {count} 条历史记录（文件未删除）"));
        cx.notify();
    }

    /// 切换开机启动：以系统实际登记为准回读状态，失败时保持开关不变。
    fn on_toggle_autostart(&mut self, on: bool, cx: &mut Context<Self>) {
        match autostart::set_enabled(on) {
            Ok(()) => {
                self.autostart = autostart::is_enabled();
                let label = if on { "开启" } else { "关闭" };
                log::info(&format!("开机启动已{label}"));
                self.message = SharedString::from(format!("已{label}开机启动"));
            }
            Err(e) => {
                log::error(&format!("设置开机启动失败：{e}"));
                self.message = SharedString::from(format!("设置开机启动失败: {e}"));
            }
        }
        cx.notify();
    }

    /// 后台检查 GitHub Releases 上的新版本，结果回到主实体渲染。
    pub fn on_check_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_state, UpdateState::Checking) {
            return;
        }
        self.update_state = UpdateState::Checking;
        self.message = SharedString::from("正在检查更新…");
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = updater::check_latest();
            let _ = this.update(cx, |app, cx| app.on_update_result(result, cx));
        })
        .detach();
    }

    /// 处理更新检查结果，写入底部消息条与「关于」页状态。
    fn on_update_result(&mut self, result: updater::UpdateCheck, cx: &mut Context<Self>) {
        self.message = SharedString::from(match &result {
            updater::UpdateCheck::Available { version, .. } => {
                format!("发现新版本 v{version}，可在「关于」页前往下载")
            }
            updater::UpdateCheck::UpToDate => "当前已是最新版本".into(),
            updater::UpdateCheck::NoRelease => {
                "仓库暂无正式 Release，开源发布后即可在此检查更新".into()
            }
            updater::UpdateCheck::Failed(e) => format!("检查更新失败: {e}"),
        });
        self.update_state = UpdateState::Done(result);
        cx.notify();
    }

    /// 打开诊断日志所在目录（与设置、历史同在 `%APPDATA%\ruvox`）。
    fn on_open_log_dir(&mut self, cx: &mut Context<Self>) {
        let Some(path) = log::log_path() else {
            self.message = SharedString::from("无法定位诊断日志目录");
            cx.notify();
            return;
        };
        let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or(path);
        self.open_dir(&dir.to_string_lossy(), cx);
    }

    /// 把当前更新检查状态转成界面文案。
    fn update_summary(&self) -> String {
        match &self.update_state {
            UpdateState::Idle => "尚未检查更新（开源发版后可在此获取新版）".into(),
            UpdateState::Checking => "正在检查更新…".into(),
            UpdateState::Done(updater::UpdateCheck::UpToDate) => "当前已是最新版本".into(),
            UpdateState::Done(updater::UpdateCheck::NoRelease) => {
                "仓库暂无正式 Release，发布后即可自动识别".into()
            }
            UpdateState::Done(updater::UpdateCheck::Failed(e)) => format!("检查失败：{e}"),
            UpdateState::Done(updater::UpdateCheck::Available { version, notes, .. }) => {
                if notes.is_empty() {
                    format!("发现新版本 v{version}")
                } else {
                    format!("发现新版本 v{version}：{notes}")
                }
            }
        }
    }

    /// 侧栏 tab 按钮:选中态高亮,历史页签附带条数。
    fn tab_button(
        &mut self,
        tab: ActiveTab,
        id: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let label = match tab {
            ActiveTab::History => format!("{} ({})", tab.label(), self.history.len()),
            _ => tab.label().to_string(),
        };
        Button::new(id)
            .label(label)
            .selected(self.tab == tab)
            .on_click(cx.listener(move |this, _, _, cx| this.on_tab(tab, cx)))
    }

    /// 傻瓜模式：柔和极光背景 + 居中圆形录制按钮，录制中才出现电平与计时。
    ///
    /// 标题栏已显示「Ruvox · 拾声」，内容区不再重复品牌名；设备、格式、目录
    /// 全部走默认配置（输出回环 + Opus + 默认目录），右下角「高级设置 >」
    /// 一键进入竖 tab 视图，两视图共享同一录制状态。
    fn simple_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.active.is_some();
        let (elapsed, peak) = if let Some(app) = &self.active {
            (app.elapsed_secs(), app.take_peak_percent())
        } else {
            (0_u64, 0_u32)
        };
        let elapsed_text = format_duration(elapsed as f64);
        let spectrum = self.active.as_ref().map(|app| app.spectrum_levels());

        // 圆形主按钮：空闲靛蓝渐变，录制中改为柔和暖琥珀渐变（避免刺眼的大红）；
        // 中心用纯几何图形绘制，不依赖图标字体，悬浮时只加深阴影以保留渐变底色。
        let (button_bg, button_shadow, button_hover_shadow, action_label, label_color) =
            if recording {
                (
                    linear_gradient(
                        135.0,
                        linear_color_stop(rgb(0xfbbf24), 0.0),
                        linear_color_stop(rgb(0xd97706), 1.0),
                    ),
                    rgba(0xf59e0b44).into(),
                    rgba(0xf59e0b66).into(),
                    "停止录音",
                    rgb(0xb45309),
                )
            } else {
                (
                    linear_gradient(
                        135.0,
                        linear_color_stop(rgb(0x6366f1), 0.0),
                        linear_color_stop(rgb(0x4338ca), 1.0),
                    ),
                    rgba(0x4f46e555).into(),
                    rgba(0x4f46e577).into(),
                    "开始录制",
                    rgb(0x4338ca),
                )
            };
        let button_icon = if recording {
            div()
                .size(px(34.0))
                .rounded(px(8.0))
                .bg(rgb(0xffffff))
                .into_any_element()
        } else {
            div()
                .size(px(58.0))
                .rounded_full()
                .border(px(4.0))
                .border_color(rgb(0xffffff))
                .flex()
                .items_center()
                .justify_center()
                .child(div().size(px(24.0)).rounded_full().bg(rgb(0xffffff)))
                .into_any_element()
        };
        let main_button = div()
            .id("simple_main")
            .relative()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .size(px(176.0))
            .rounded_full()
            .bg(button_bg)
            .cursor_pointer()
            .shadow(vec![box_shadow(
                px(0.0),
                px(16.0),
                px(40.0),
                px(0.0),
                button_shadow,
            )])
            .hover(|style| {
                style.shadow(vec![box_shadow(
                    px(0.0),
                    px(20.0),
                    px(52.0),
                    px(0.0),
                    button_hover_shadow,
                )])
            })
            .on_click(cx.listener(|this, _, _, cx| {
                if this.active.is_some() {
                    this.on_stop(cx);
                } else {
                    this.on_start(cx);
                }
            }))
            .child(button_icon);

        // 外层 relative 容器承载录制中的柔和光环，保证光环与主按钮同心。
        let center_button = div()
            .relative()
            .size(px(216.0))
            .flex()
            .items_center()
            .justify_center()
            .when(recording, |this| {
                this.child(
                    div()
                        .absolute()
                        .size(px(216.0))
                        .rounded_full()
                        .bg(rgba(0xf59e0b26)),
                )
            })
            .child(main_button);

        let mut center = div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap_4()
            .child(center_button)
            // 操作文字放在圆形按钮下方，让圆形本身只保留纯粹的录音图标。
            .child(
                div()
                    .text_size(px(16.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(label_color)
                    .child(action_label),
            );

        // 声波条：由 rgpui-render 的 SvgPath 绘制矢量圆角柱，空闲时为低幅静态波浪，
        // 录制中由真实频段能量驱动并叠加渐变与发光。
        let wave = SvgPath::new(wave_path(spectrum.as_deref()))
            .view_box(0.0, 0.0, WAVE_WIDTH, WAVE_HEIGHT)
            .fill(LinearGradientSpec::new(
                90.0,
                [
                    linear_color_stop(
                        if recording {
                            rgb(0xfcd34d)
                        } else {
                            rgb(0x818cf8)
                        },
                        0.0,
                    ),
                    linear_color_stop(
                        if recording {
                            rgb(0xf59e0b)
                        } else {
                            rgb(0x38bdf8)
                        },
                        1.0,
                    ),
                ],
            ))
            .glow(
                if recording {
                    hsla(0.11, 0.92, 0.60, 0.42)
                } else {
                    hsla(0.65, 0.85, 0.65, 0.28)
                },
                px(if recording { 10.0 } else { 4.0 }),
            )
            .w(px(WAVE_WIDTH))
            .h(px(WAVE_HEIGHT));
        center = center.child(wave);
        if recording {
            center = center.child(
                div()
                    .text_sm()
                    .text_color(rgb(0x475569))
                    .child(format!("录制中 {elapsed_text} · 峰值 {peak:>3}%")),
            );
        } else {
            center = center.child(
                div()
                    .text_sm()
                    .text_color(rgb(0x64748b))
                    .child("开始录制系统声音"),
            );
        }

        // 底部：可折叠的「最近录音」半透明卡片 + 右下角轻量高级设置入口。
        let mut bottom = div().v_flex().gap_3().p_6();
        if let Some(latest) = self.history.first().cloned() {
            let path = latest.path.clone();
            let collapsed = self.recent_collapsed;
            // 当前曲目是否正在内置播放（含暂停），用于切换按钮文案与显示进度。
            let playing_here = self.player.active_path() == Some(path.as_str());
            let play_state = if playing_here {
                self.player.state()
            } else {
                audio::PlaybackState::Idle
            };
            let mut card = div()
                .v_flex()
                .gap_3()
                .w_full()
                .p_4()
                .rounded(px(16.0))
                .bg(rgba(0xffffffdd))
                .border(px(1.0))
                .border_color(rgba(0xcbd5e1cc))
                .shadow(vec![box_shadow(
                    px(0.0),
                    px(8.0),
                    px(24.0),
                    px(0.0),
                    rgba(0x1e293b12).into(),
                )]);
            // 折叠头整行可点击：默认只显示一行摘要，展开后才露出播放与打开目录按钮。
            card = card.child(
                div()
                    .id("toggle_recent")
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .cursor_pointer()
                    .hover(|style| style.bg(rgba(0x6366f10a)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.recent_collapsed = !this.recent_collapsed;
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(px(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x94a3b8))
                                    .child("最近录音"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .text_sm()
                                    .text_color(rgb(0x334155))
                                    .text_ellipsis()
                                    .child(format!(
                                        "{} · {} · {}",
                                        file_name(&path),
                                        format_duration(latest.duration),
                                        format_size(latest.size_bytes)
                                    )),
                            )
                            .when(playing_here, |this| {
                                this.child(
                                    div()
                                        .flex_shrink_0()
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.0))
                                        .bg(rgba(0x6366f118))
                                        .text_size(px(11.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(0x4f46e5))
                                        .child(match play_state {
                                            audio::PlaybackState::Paused => "已暂停",
                                            _ => "播放中",
                                        }),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px_2()
                            .py_1()
                            .rounded(px(6.0))
                            .text_size(px(12.0))
                            .text_color(rgb(0x64748b))
                            .child(if collapsed {
                                "展开 ⌄"
                            } else {
                                "收起 ⌃"
                            }),
                    ),
            );
            if !collapsed {
                let mut row = div().flex().items_center().gap_2();
                if playing_here {
                    // 内置播放中：提供暂停/继续与停止，并展示固定宽度的播放进度。
                    let pos = self.player.position().unwrap_or(0.0);
                    row = row
                        .child(
                            Button::new("simple_play_toggle")
                                .secondary()
                                .label(if play_state == audio::PlaybackState::Paused {
                                    "继续"
                                } else {
                                    "暂停"
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.on_play(&path, cx);
                                })),
                        )
                        .child(
                            Button::new("simple_play_stop")
                                .secondary()
                                .label("停止")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.on_stop_playback(cx);
                                })),
                        )
                        .child(
                            div()
                                .text_size(px(12.0))
                                .whitespace_nowrap()
                                .text_color(rgb(0x64748b))
                                .child(format!(
                                    "{}{}",
                                    format_duration(pos),
                                    if latest.duration > 0.0 {
                                        format!(" / {}", format_duration(latest.duration))
                                    } else {
                                        String::new()
                                    }
                                )),
                        );
                } else {
                    row = row.child(
                        Button::new("simple_play")
                            .secondary()
                            .label("播放")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.on_play(&path, cx);
                            })),
                    );
                }
                card = card.child(
                    row.child(
                        Button::new("simple_open_dir")
                            .secondary()
                            .label("打开所在文件夹")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.on_open_folder(cx);
                            })),
                    ),
                );
            }
            bottom = bottom.child(card);
        }
        bottom = bottom.child(
            div().flex().justify_end().child(
                div()
                    .id("enter_advanced")
                    .cursor_pointer()
                    .px_2()
                    .py_1()
                    .rounded(px(8.0))
                    .text_sm()
                    .text_color(rgb(0x64748b))
                    .hover(|style| style.bg(rgba(0x6366f114)))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.on_view_mode(ViewMode::Advanced, cx);
                    }))
                    .child("高级设置 >"),
            ),
        );

        // 极光背景由 rgpui 内建组件提供，低速柔和色斑漂移，底层再铺浅色渐变。
        let backdrop: Background = linear_gradient(
            155.0,
            linear_color_stop(rgb(0xf8fafc), 0.0),
            linear_color_stop(rgb(0xeef2ff), 1.0),
        );
        Aurora::new()
            .colors(vec![
                hsla(239.0 / 360.0, 0.85, 0.70, 0.10),
                hsla(199.0 / 360.0, 0.85, 0.65, 0.09),
                hsla(280.0 / 360.0, 0.70, 0.72, 0.07),
                hsla(160.0 / 360.0, 0.65, 0.65, 0.07),
            ])
            .speed(0.45)
            .blur_amount(px(70.0))
            .bg(backdrop)
            .size_full()
            .child(
                div()
                    .relative()
                    .v_flex()
                    .size_full()
                    .child(center)
                    .child(bottom),
            )
    }

    /// 录制页:状态条 + 录音来源 + 开始/停止。
    fn record_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.active.is_some();
        let (elapsed, peak) = if let Some(app) = &self.active {
            (app.elapsed_secs(), app.take_peak_percent())
        } else {
            (0_u64, 0_u32)
        };

        let meter_color = if recording {
            rgb(0x22c55e)
        } else {
            rgb(0x4b5563)
        };
        let meter_value = ((peak as f32 / 100.0).powf(0.3) * 100.0).min(100.0) as u32;

        let start_btn = Button::new("start")
            .primary()
            .label(if recording {
                "录制中…"
            } else {
                "开始录音"
            })
            .loading(recording)
            .on_click(cx.listener(|this, _, _, cx| this.on_start(cx)));
        let stop_btn = Button::new("stop")
            .danger()
            .label("停止录音")
            .disabled(!recording)
            .on_click(cx.listener(|this, _, _, cx| this.on_stop(cx)));

        let status_tag = if recording {
            Tag::success().child("录制中")
        } else {
            Tag::secondary().child("空闲")
        };

        div()
            .v_flex()
            .gap_2()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(status_tag)
                    .child(Tag::secondary().child(format!("已录制 {}", format_duration(elapsed as f64))))
                    .child(Tag::secondary().child(format!("峰值 {peak:>3}%")))
                    .child(
                        div()
                            .h_flex()
                            .flex_grow(1.0)
                            .child(
                                // 电平条:外层轨道 + 内层按峰值宽度填充。
                                div()
                                    .w_full()
                                    .h(px(8.0))
                                    .rounded_full()
                                    .bg(rgb(0x1f2937))
                                    .child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .bg(meter_color)
                                            .w(relative(meter_value as f32 / 100.0)),
                                    ),
                            ),
                    ),
            )
            .child(
                Card::new()
                    .title("录音来源")
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child("先选择来源预设；选「指定单个设备」时可在下方列表中挑具体设备。多轨停止后按混音开关合成一个文件。"),
                            )
                            .child(
                                RadioGroup::vertical("source_radio")
                                    .selected_index(Some(match self.source {
                                        audio::CaptureSource::AllOutputs => 0,
                                        audio::CaptureSource::AllInputs => 1,
                                        audio::CaptureSource::AllDevices => 2,
                                        audio::CaptureSource::SingleDevice => 3,
                                    }))
                                    .on_change(cx.listener_value(|this, i: usize, _, cx| this.on_source(i, cx)))
                                    .children([
                                        "所有输出设备（系统声音，不含麦克风，自动跟随耳机切换）",
                                        "所有输入设备（麦克风等外部声音）",
                                        "录制所有设备（输出 + 输入）",
                                        "指定单个设备（在下方列表选择）",
                                    ]),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(rgb(0x9ca3af))
                                    .child("单设备列表："),
                            )
                            .child(
                                RadioGroup::vertical("dev_radio")
                                    .selected_index(
                                        if self.source == audio::CaptureSource::SingleDevice {
                                            Some(self.selected)
                                        } else {
                                            None
                                        },
                                    )
                                    .disabled(self.source != audio::CaptureSource::SingleDevice)
                                    .on_change(cx.listener_value(|this, i: usize, _, cx| this.on_select(i, cx)))
                                    .children(self.devices.iter().map(|d| d.display_name())),
                            ),
                    ),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(start_btn)
                    .child(stop_btn),
            )
    }

    /// 设置页:输出格式 + 保存目录 + 混音开关。
    fn settings_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let format_hint = match self.format {
            audio::OutputFormat::Wav => "无损 PCM,文件较大",
            audio::OutputFormat::Opus => "有损压缩,体积小,播放器兼容性好",
            audio::OutputFormat::Flac => "无损压缩",
        };
        let fmt_selected = match self.format {
            audio::OutputFormat::Opus => 1,
            _ => 0,
        };

        div()
            .v_flex()
            .gap_2()
            .child(
                Card::new()
                    .title("输出设置")
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                RadioGroup::horizontal("fmt_group")
                                    .selected_index(Some(fmt_selected))
                                    .on_change(cx.listener_value(|this, i: usize, _, cx| {
                                        this.format = if i == 1 {
                                            audio::OutputFormat::Opus
                                        } else {
                                            audio::OutputFormat::Wav
                                        };
                                        this.persist_settings();
                                        cx.notify();
                                    }))
                                    .children(vec!["WAV".to_string(), "Opus".to_string()]),
                            )
                            .child(div().text_sm().text_color(rgb(0x9ca3af)).child(format_hint))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child(format!("保存目录: {}", self.save_dir)),
                            )
                            .child(
                                Button::new("open_folder_settings")
                                    .secondary()
                                    .label("打开目录")
                                    .on_click(cx.listener(|this, _, _, cx| this.on_open_folder(cx))),
                            ),
                    ),
            )
            .child(
                Card::new()
                    .title("录制选项")
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                Switch::new("mix")
                                    .label("多设备时自动合成混音轨")
                                    .checked(self.mix)
                                    .on_change(cx.listener_value(|this, checked: bool, _, cx| {
                                        this.mix = checked;
                                        this.persist_settings();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child("停止后把各设备分轨合成 mix.wav / mix.opus,放在同一会话目录;关闭则只保留分轨。"),
                            ),
                    ),
            )
    }

    /// 历史页：卡片式分轨/混音列表 + 打开目录 + 清空。
    ///
    /// 长设备名与文件名统一单行省略，避免撑破卡片；行高按卡片实际高度估算，
    /// 条目较多时由内层滚动区承载，不再出现文字相互裁切重叠。
    fn history_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.history.len();
        // 每张卡片约 70px + 8px 间距，留足余量；封顶后由内层滚动。
        let list_height = if count == 0 {
            px(96.0)
        } else {
            px((count as f32 * 82.0 + 12.0).clamp(96.0, 460.0))
        };

        div()
            .id("results")
            .v_flex()
            .gap_4()
            .child(
                div()
                    .v_flex()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_lg()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x1e293b))
                                            .child("录音历史"),
                                    )
                                    .child(
                                        div()
                                            .px_2()
                                            .py_1()
                                            .rounded_full()
                                            .bg(rgba(0x6366f114))
                                            .text_size(px(12.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(0x4f46e5))
                                            .child(format!("{count} 条")),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Button::new("open_folder_history")
                                            .secondary()
                                            .label("打开目录")
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.on_open_folder(cx);
                                            })),
                                    )
                                    .child(
                                        // 轻量文字按钮替代醒目的红色危险按钮，避免喧宾夺主；
                                        // 空列表时点击直接忽略。
                                        div()
                                            .id("clear_history")
                                            .cursor_pointer()
                                            .px_2()
                                            .py_1()
                                            .rounded(px(8.0))
                                            .text_sm()
                                            .text_color(if count == 0 {
                                                rgb(0xcbd5e1)
                                            } else {
                                                rgb(0xdc2626)
                                            })
                                            .hover(|style| {
                                                style.bg(rgba(0xef444414)).text_color(rgb(0xb91c1c))
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                if this.history.is_empty() {
                                                    return;
                                                }
                                                let entity = cx.entity();
                                                window.open_alert_dialog(cx, move |alert, _, _cx| {
                                                    let entity = entity.clone();
                                                    alert
                                                        .confirm()
                                                        .title("清空录音历史")
                                                        .description("确定要清空所有录音历史记录吗？\n只会把记录从列表中移除，不会删除磁盘上的音频文件。")
                                                        .button_props(
                                                            DialogButtonProps::default()
                                                                .ok_text("清空")
                                                                .ok_variant(ButtonVariant::Danger)
                                                                .cancel_text("取消")
                                                                // button_props 会整体替换 confirm() 设好的属性,
                                                                // 必须显式重新打开取消按钮,否则对话框只有“清空”。
                                                                .show_cancel(true),
                                                        )
                                                        .on_ok(move |_, _, cx| {
                                                            entity.update(cx, |this, cx| {
                                                                this.on_clear_history(cx)
                                                            });
                                                            true
                                                        })
                                                });
                                            }))
                                            .child("清空历史"),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(0x94a3b8))
                            .child("点击记录可内置播放（再次点击暂停 / 继续），清空历史不会删除磁盘上的音频文件"),
                    ),
            )
            .child(
                div()
                    .id("results_list_wrap")
                    .overflow_hidden()
                    .h(list_height)
                    .child(
                        div()
                            .id("results_list")
                            .v_flex()
                            .gap_2()
                            .overflow_y_scrollbar()
                            .children(self.history.iter().enumerate().map(|(idx, h)| {
                                let path = h.path.clone();
                                let is_opus = h.format == "opus";
                                // 正在内置播放的条目高亮，并显示实时播放进度。
                                let playing_here =
                                    self.player.active_path() == Some(path.as_str());
                                let play_state = if playing_here {
                                    self.player.state()
                                } else {
                                    audio::PlaybackState::Idle
                                };
                                div()
                                    .id(("history_item", idx))
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .w_full()
                                    .p_3()
                                    .rounded(px(14.0))
                                    .bg(if playing_here {
                                        rgba(0xf5f3ffee)
                                    } else {
                                        rgba(0xffffffdd)
                                    })
                                    .border(px(1.0))
                                    .border_color(if playing_here {
                                        rgba(0x818cf8cc)
                                    } else {
                                        rgba(0xcbd5e1aa)
                                    })
                                    .shadow(vec![box_shadow(
                                        px(0.0),
                                        px(4.0),
                                        px(14.0),
                                        px(0.0),
                                        rgba(0x1e293b0a).into(),
                                    )])
                                    .cursor_pointer()
                                    .hover(|style| {
                                        style
                                            .bg(rgba(0xffffff))
                                            .border_color(rgba(0x818cf899))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.on_play(&path, cx);
                                    }))
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .px_2()
                                                    .py_1()
                                                    .rounded(px(6.0))
                                                    .bg(if is_opus {
                                                        rgba(0x6366f114)
                                                    } else {
                                                        rgba(0x0f172a0d)
                                                    })
                                                    .text_size(px(11.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(if is_opus {
                                                        rgb(0x4f46e5)
                                                    } else {
                                                        rgb(0x475569)
                                                    })
                                                    .child(if is_opus { "Opus" } else { "WAV" }),
                                            )
                                            .when(playing_here, |this| {
                                                this.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .whitespace_nowrap()
                                                        .text_size(px(11.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(0x4f46e5))
                                                        .child(match play_state {
                                                            audio::PlaybackState::Paused => "已暂停",
                                                            _ => "播放中",
                                                        }),
                                                )
                                            })
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(rgb(0x334155))
                                                    .child(h.device.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(0x94a3b8))
                                                    .child(format!(
                                                        "{} · {}",
                                                        format_duration(h.duration),
                                                        format_size(h.size_bytes)
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                div()
                                                    .flex_shrink_0()
                                                    .whitespace_nowrap()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(0x94a3b8))
                                                    .child(format_datetime(h.recorded_at)),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .whitespace_nowrap()
                                                    .text_ellipsis()
                                                    .text_size(px(12.0))
                                                    .text_color(rgb(0x64748b))
                                                    .child(file_name(&h.path))
                                            )
                                            .when(playing_here, |this| {
                                                this.child(
                                                    div()
                                                        .flex_shrink_0()
                                                        .whitespace_nowrap()
                                                        .text_size(px(12.0))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .text_color(rgb(0x4f46e5))
                                                        .child(format!(
                                                            "{} / {}",
                                                            format_duration(
                                                                self.player.position().unwrap_or(0.0)
                                                            ),
                                                            format_duration(h.duration)
                                                        )),
                                                )
                                            })
                                    )
                            }))
                            .when(count == 0, |this| {
                                this.child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .justify_center()
                                        .gap_2()
                                        .h_full()
                                        .rounded(px(14.0))
                                        .bg(rgba(0xffffffaa))
                                        .border(px(1.0))
                                        .border_color(rgba(0xcbd5e180))
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(rgb(0x64748b))
                                                .child("暂无录音记录"),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.0))
                                                .text_color(rgb(0x94a3b8))
                                                .child("点击左侧「录制」开始拾取声音"),
                                        ),
                                )
                            }),
                    ),
            )
    }

    /// 关于页：版本与仓库、检查更新、开机启动与诊断日志入口。
    ///
    /// 对齐 Rupix 设置页「关于」Tab 的家族体验：用户最关心的就是版本、
    /// 去哪下载、怎么开机自启，以及出问题时去哪找日志。
    fn about_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let checking = matches!(self.update_state, UpdateState::Checking);
        let summary = self.update_summary();
        let download_url = match &self.update_state {
            UpdateState::Done(updater::UpdateCheck::Available { url, .. }) => Some(url.clone()),
            _ => None,
        };
        let log_path = log::log_path()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "不可用".into());

        let mut update_actions = div().h_flex().items_center().gap_2().child(
            Button::new("check_update")
                .primary()
                .label("检查更新")
                .loading(checking)
                .on_click(cx.listener(|this, _, _, cx| this.on_check_update(cx))),
        );
        if let Some(url) = download_url {
            update_actions = update_actions.child(
                Button::new("download_update")
                    .secondary()
                    .label("前往下载")
                    .on_click(cx.listener(move |_, _, _, _| {
                        updater::open_release_page(&url);
                    })),
            );
        }

        div()
            .v_flex()
            .gap_2()
            .child(
                Card::new().title("关于 Ruvox · 拾声").child(
                    div()
                        .v_flex()
                        .gap_2()
                        .p_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9ca3af))
                                .child(format!("版本：v{}", env!("CARGO_PKG_VERSION"))),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9ca3af))
                                .child("拾取所闻：基于 Rust + rgpui 的轻量级 Windows 录音工具。"),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9ca3af))
                                .child(format!("仓库：{REPO_URL}")),
                        )
                        .child(
                            Button::new("open_repo")
                                .secondary()
                                .label("打开仓库")
                                .on_click(|_, _, cx| {
                                    cx.open_with_system(std::path::Path::new(REPO_URL));
                                }),
                        ),
                ),
            )
            .child(
                Card::new().title("检查更新").child(
                    div()
                        .v_flex()
                        .gap_2()
                        .p_2()
                        .child(div().text_sm().child(summary))
                        .child(update_actions),
                ),
            )
            .child(
                Card::new().title("通用与诊断").child(
                    div()
                        .v_flex()
                        .gap_2()
                        .p_2()
                        .when(autostart::is_supported(), |this| {
                            this.child(
                                Switch::new("autostart")
                                    .label("开机启动")
                                    .checked(self.autostart)
                                    .on_change(cx.listener_value(|this, checked: bool, _, cx| {
                                        this.on_toggle_autostart(checked, cx);
                                    })),
                            )
                        })
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9ca3af))
                                .child(format!("诊断日志：{log_path}")),
                        )
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(0x9ca3af))
                                .child("记录启动、录制起止与异常，写日志失败不会影响录音。"),
                        )
                        .child(
                            Button::new("open_log_dir")
                                .secondary()
                                .label("打开日志目录")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.on_open_log_dir(cx);
                                })),
                        ),
                ),
            )
    }
}

impl Drop for RecorderApp {
    fn drop(&mut self) {
        if let Some(app) = self.active.take() {
            // 窗口关闭时若仍在录制,先保存文件(含混音)并把记录写入历史。
            let _ = self.finish_recording(&app);
        }
    }
}

impl Render for RecorderApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dialog_layer = Root::render_dialog_layer(window, cx);

        // 自定义标题栏：取代系统原生标题栏，半透明融入极光背景，只保留品牌标识；
        // 录制状态由主界面的圆形按钮与声波条表达，标题栏不再重复提示。
        let title_bar = TitleBar::new().h(px(42.0)).bg(rgba(0xffffffb3)).child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .size(px(18.0))
                        .rounded_full()
                        .bg(linear_gradient(
                            135.0,
                            linear_color_stop(rgb(0x6366f1), 0.0),
                            linear_color_stop(rgb(0x8b5cf6), 1.0),
                        ))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(div().size(px(6.0)).rounded_full().bg(rgb(0xffffff))),
                )
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(rgb(0x334155))
                        .child("Ruvox · 拾声"),
                ),
        );

        // 傻瓜模式：一屏视图 + 仅在有提示时显示底部消息，保持极简。
        // 品牌名与状态都在自定义标题栏，内容区不再重复展示。
        if self.view_mode == ViewMode::Simple {
            let mut simple = div()
                .relative()
                .flex_1()
                .min_h_0()
                .child(self.simple_view(cx));
            if !self.message.is_empty() {
                // 消息条叠在极光背景之上，避免挤占居中主按钮的视觉重心。
                let msg = self.message.clone();
                simple = simple.child(
                    div()
                        .absolute()
                        .bottom(px(4.0))
                        .left(px(16.0))
                        .right(px(16.0))
                        .text_sm()
                        .text_color(rgb(0x64748b))
                        .text_ellipsis()
                        .child(msg),
                );
            }
            return div()
                .v_flex()
                .size_full()
                .child(title_bar)
                .child(simple)
                .when_some(dialog_layer, |this, layer| this.child(layer));
        }

        // 高级模式 · 左侧竖 tab 栏(定宽 + 撑满高度,内容顶部对齐；标题栏已有品牌名)。
        let sidebar = div()
            .v_flex()
            .w(px(132.0))
            .h_full()
            .p_2()
            .gap_1()
            .child(
                Button::new("back_to_simple")
                    .secondary()
                    .label("← 简洁模式")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.on_view_mode(ViewMode::Simple, cx);
                    })),
            )
            .child(self.tab_button(ActiveTab::Record, "tab_record", cx))
            .child(self.tab_button(ActiveTab::Settings, "tab_settings", cx))
            .child(self.tab_button(ActiveTab::History, "tab_history", cx))
            .child(self.tab_button(ActiveTab::About, "tab_about", cx));

        // 右侧内容:滚动区 + 底部全局消息条(各 tab 操作的提示都在这里看)。
        let content = match self.tab {
            ActiveTab::Record => self.record_view(cx).into_any_element(),
            ActiveTab::Settings => self.settings_view(cx).into_any_element(),
            ActiveTab::History => self.history_view(cx).into_any_element(),
            ActiveTab::About => self.about_view(cx).into_any_element(),
        };
        let body = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            // 与简洁模式共用浅色渐变底，两种界面切换时视觉连贯。
            .bg(linear_gradient(
                155.0,
                linear_color_stop(rgb(0xf8fafc), 0.0),
                linear_color_stop(rgb(0xeef2ff), 1.0),
            ))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_4()
                    .child(content),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(rgb(0x9ca3af))
                    .child(self.message.clone()),
            );

        div()
            .v_flex()
            .size_full()
            .child(title_bar)
            .child(
                div()
                    .h_flex()
                    // h_flex 默认 items_center,会把侧栏垂直居中并压塌右侧高度,
                    // 这里必须顶部对齐,高度由子元素撑满。
                    .items_start()
                    .flex_1()
                    .min_h_0()
                    .child(sidebar)
                    .child(body),
            )
            // 对话框浮层必须最后渲染(官方示例写法),保证盖在内容之上且不受滚动裁剪。
            .when_some(dialog_layer, |this, layer| this.child(layer))
    }
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// 用系统默认程序打开文件(Windows)，仅作内置播放器不可用时的降级通道。
fn open_file(path: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", path])
        .spawn();
}

/// 格式化时长为固定 8 字符的 `时:分:秒`,避免录制时数字位数变化引起文字抖动。
fn format_duration(secs: f64) -> String {
    let t = secs.round().max(0.0) as u64;
    let h = t / 3600;
    let m = (t % 3600) / 60;
    let s = t % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

/// 人类可读的文件大小。
fn format_size(bytes: u64) -> String {
    if bytes >= 1 << 30 {
        format!("{:.1} GB", bytes as f64 / (1 << 30) as f64)
    } else if bytes >= 1 << 20 {
        format!("{:.1} MB", bytes as f64 / (1 << 20) as f64)
    } else if bytes >= 1 << 10 {
        format!("{:.1} KB", bytes as f64 / (1 << 10) as f64)
    } else {
        format!("{bytes} B")
    }
}

/// 系统时区相对 UTC 的偏移秒数(东八区为 +8h → 28800)。
///
/// 通过 `GetTimeZoneInformation` 读取,`Bias`(分钟)= UTC − 本地,
/// 因此偏移 = −Bias × 60;处于夏令时区时用 `Bias + DaylightBias`。
fn utc_offset_secs() -> i64 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    if id == u32::MAX {
        return 0;
    }
    // TIME_ZONE_ID_DAYLIGHT = 2
    let bias = if id == 2 {
        tz.Bias + tz.DaylightBias
    } else {
        tz.Bias
    };
    -(bias as i64) * 60
}

/// Unix 秒 → "YYYY-MM-DD HH:MM"(本地墙上时钟,不依赖 chrono)。
fn format_datetime(unix: u64) -> String {
    let secs = unix as i64 + utc_offset_secs();
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };

    format!("{yr:04}-{mo:02}-{d:02} {hh:02}:{mm:02}")
}

fn timestamp() -> String {
    let now = std::time::SystemTime::now();
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64
        + utc_offset_secs();

    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };

    format!("{yr:04}{mo:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}

/// 生成圆角竖条的 SVG 路径（SvgPath 支持 M/H/V/Q/Z，不支持 rect 的 rx 属性）。
fn wave_bar_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> String {
    let r = r.min(w * 0.5).min(h * 0.5);
    format!(
        "M {:.1} {:.1} H {:.1} Q {:.1} {:.1} {:.1} {:.1} V {:.1} Q {:.1} {:.1} {:.1} {:.1} H {:.1} Q {:.1} {:.1} {:.1} {:.1} V {:.1} Q {:.1} {:.1} {:.1} {:.1} Z",
        x + r,
        y,
        x + w - r,
        x + w,
        y,
        x + w,
        y + r,
        y + h - r,
        x + w,
        y + h,
        x + w - r,
        y + h,
        x + r,
        x,
        y + h,
        x,
        y + h - r,
        y + r,
        x,
        y,
        x + r,
        y
    )
}

/// 由 24 段实时音频能量拼出声波条路径；空闲时呈现柔和的低幅静态波浪。
fn wave_path(levels: Option<&[u32]>) -> String {
    const BARS: usize = 24;
    let bar_w = 6.0;
    let gap = (WAVE_WIDTH - BARS as f32 * bar_w) / (BARS - 1) as f32;
    let mut path = String::with_capacity(BARS * 160);
    for i in 0..BARS {
        let x = i as f32 * (bar_w + gap);
        let level = match levels {
            Some(levels) => levels.get(i).copied().unwrap_or(0) as f32 / 100.0,
            None => 0.10 + 0.07 * (i as f32 * 0.55).sin().abs(),
        };
        // 中间高、两端低的包络，让声波更像自然起伏而不是等高的矩形栅栏。
        let envelope = 0.55 + 0.45 * ((i as f32 + 0.5) / BARS as f32 * std::f32::consts::PI).sin();
        let h = (6.0 + level * 48.0 * envelope).clamp(6.0, WAVE_HEIGHT - 4.0);
        let y = (WAVE_HEIGHT - h) * 0.5;
        path.push_str(&wave_bar_path(x, y, bar_w, h, 3.0));
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 时长固定为 8 字符的时分秒,避免录制时数字位数变化引起文字抖动。
    #[test]
    fn duration_has_fixed_width() {
        assert_eq!(format_duration(7.0), "00:00:07");
        assert_eq!(format_duration(75.0), "00:01:15");
        assert_eq!(format_duration(3661.0), "01:01:01");
        assert_eq!(format_duration(7.0).len(), format_duration(3661.0).len());
    }
}
