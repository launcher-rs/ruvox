//! 主界面状态机与渲染(高级模式)。
//!
//! 架构文档「双界面 UI」的 `ViewMode` 抽象:当前实现高级视图,傻瓜试图/
//! 托盘后续补充。

use std::sync::Arc;
use std::time::Duration;

use rgpui::prelude::*;
use rgpui::{
    Button, ButtonVariant, ButtonVariants, Card, Context, DialogButtonProps, Disableable,
    FontWeight, ScrollableElement, Selectable, SharedString, StyledExt, Switch, Tag, Window,
    WindowExt, div, list::ListItem, px, relative, rgb,
};
use rgpui::{RadioGroup, Root};

use crate::audio::{self, RecordingState};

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
}

impl ActiveTab {
    /// 侧栏展示名。
    fn label(&self) -> &'static str {
        match self {
            ActiveTab::Record => "录制",
            ActiveTab::Settings => "设置",
            ActiveTab::History => "历史记录",
        }
    }
}

/// 主界面状态。
pub struct RecorderApp {
    tab: ActiveTab,                  // 当前竖 tab
    devices: Vec<audio::DeviceInfo>, // 可用设备列表
    save_dir: String,                // 保存目录
    selected: usize,
    all: bool,
    format: audio::OutputFormat,         // 输出格式
    mix: bool,                           // 多设备时自动合成混音轨
    active: Option<Arc<RecordingState>>, // 进行中的录制
    history: Vec<audio::HistoryEntry>,   // 录制历史(持久化)
    message: SharedString,
}

impl RecorderApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // 统一设备列表(输出在前、输入在后),与管线 start_recording 的下标顺序一致。
        let devices = audio::list_devices().unwrap_or_default();
        let save_dir = audio::recordings_dir().unwrap_or_else(|_| ".".into());
        let settings = audio::load_settings();
        let history = audio::load_history();

        // 循环定时器:录制期间每 100ms 重绘一次(更新耗时/电平)。
        // 注意:不能是单次触发,否则鼠标不移动时界面不再刷新。
        cx.spawn(async move |this, cx| {
            let mut timer = cx.background_executor().timer(Duration::from_millis(100));
            loop {
                timer.await;
                let _ = this.update(cx, |app, cx| {
                    if app.active.is_some() {
                        cx.notify();
                    }
                });
                timer = cx.background_executor().timer(Duration::from_millis(100));
            }
        })
        .detach();

        Self {
            tab: ActiveTab::Record,
            devices,
            save_dir,
            selected: settings.selected,
            all: settings.all,
            format: settings.format,
            mix: settings.mix,
            active: None,
            history,
            message: SharedString::from(""),
        }
    }

    /// 把当前界面选择写入 settings.json(配置目录),下次启动恢复。
    fn persist_settings(&self) {
        let s = audio::Settings {
            format: self.format,
            selected: self.selected,
            all: self.all,
            mix: self.mix,
        };
        let _ = audio::save_settings(&s);
    }

    /// 竖 tab 切换。
    fn on_tab(&mut self, tab: ActiveTab, cx: &mut Context<Self>) {
        self.tab = tab;
        cx.notify();
    }

    pub fn on_select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.all = false;
        self.persist_settings();
        cx.notify();
    }

    pub fn on_start(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        // 每次录制一个会话目录,分轨与混音成品都归档在里面,天然关联、方便管理。
        let ts = timestamp();
        let mut session = format!("{}\\recording-{ts}", self.save_dir);
        // 时间戳只到秒,同秒内重复录制时加序号,避免复用目录覆盖旧文件。
        let mut n = 1;
        while std::path::Path::new(&session).exists() {
            n += 1;
            session = format!("{}\\recording-{ts}-{n}", self.save_dir);
        }
        let selected = if self.all { None } else { Some(self.selected) };
        match audio::start_recording(self.all, selected, &session, self.format) {
            Ok(app) => {
                self.active = Some(app);
                cx.set_tray_icon(Some(include_bytes!("../../assets/tray_recording.png")));
                self.message = SharedString::from(format!("正在录制 -> {session}"));
            }
            Err(e) => {
                self.message = SharedString::from(format!("启动失败: {e}"));
            }
        }
        cx.notify();
    }

    pub fn on_stop(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.active.take() else {
            return;
        };
        self.message = SharedString::from("正在停止(含混音)...");
        cx.set_tray_icon(Some(include_bytes!("../../assets/tray_idle.png")));
        cx.notify();

        let msg = self.finish_recording(&app);
        self.message = SharedString::from(msg);
        cx.notify();
    }

    /// 停止录制并收尾:停流 + join 编码 worker(分轨即成品),
    /// 多设备时再混一轨方便直接取用,最后写入历史,返回展示消息。
    fn finish_recording(&mut self, app: &RecordingState) -> String {
        let mut results = audio::stop_and_finalize(app);
        // 多分轨且开了混音开关时额外混一轨(失败也不影响分轨,仅记日志)。
        if self.mix && results.len() >= 2 {
            match audio::mix_session(&results, self.format) {
                Ok(mixed) => results.insert(0, mixed),
                Err(e) => eprintln!("混音跳过(分轨文件不受影响): {e}"),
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
        let _ = audio::save_history(&history);
        self.history = history;
        msg
    }

    pub fn on_open_folder(&mut self, cx: &mut Context<Self>) {
        // 目录可能被用户误删,先确保存在再打开;成功/失败都给用户一句明确提示,
        // 避免静默无反应(之前 spawn 的错误被直接丢弃,用户以为按钮坏了)。
        match std::fs::create_dir_all(&self.save_dir) {
            Ok(()) => {
                // 转绝对路径再交给 explorer,相对路径在托盘常驻等场景下可能解析漂移。
                let dir = std::path::Path::new(&self.save_dir)
                    .canonicalize()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| self.save_dir.clone());
                match std::process::Command::new("explorer.exe").arg(&dir).spawn() {
                    Ok(_) => {
                        self.message = SharedString::from(format!("已打开目录: {dir}"));
                    }
                    Err(e) => {
                        self.message = SharedString::from(format!("打开目录失败: {e}"));
                    }
                }
            }
            Err(e) => {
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
        let _ = audio::save_history(&self.history);
        self.message = SharedString::from(format!("已清空 {count} 条历史记录（文件未删除）"));
        cx.notify();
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
                    .child(Tag::secondary().child(format!("峰值 {peak}%")))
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
                                    .child("选择要录制的设备(输出=系统声音回环,输入=麦克风等外部声音);或开启「录制所有设备」同时录制全部。"),
                            )
                            .child(
                                RadioGroup::vertical("dev_radio")
                                    .selected_index(if self.all { None } else { Some(self.selected) })
                                    .disabled(self.all)
                                    .on_change(cx.listener_value(|this, i: usize, _, cx| this.on_select(i, cx)))
                                    .children(self.devices.iter().map(|d| d.display_name())),
                            )
                            .child(
                                Switch::new("all")
                                    .label("录制所有设备")
                                    .checked(self.all)
                                    .on_change(cx.listener_value(|this, checked: bool, _, cx| {
                                        this.all = checked;
                                        this.selected = 0;
                                        this.persist_settings();
                                        cx.notify();
                                    })),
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

    /// 历史页:分轨/混音列表 + 打开目录 + 清空。
    fn history_view(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // 列表高度:随条目增长,封顶后内部滚动。
        let list_height = if self.history.is_empty() {
            px(32.0)
        } else {
            px((self.history.len() as f32 * 64.0).clamp(48.0, 340.0))
        };

        div()
            .id("results")
            .v_flex()
            .gap_1()
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("录音历史"))
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_sm().text_color(rgb(0x9ca3af)).child("点击记录可打开文件"))
                            .child(
                                Button::new("open_folder_history")
                                    .secondary()
                                    .label("打开目录")
                                    .on_click(cx.listener(|this, _, _, cx| this.on_open_folder(cx))),
                            )
                            .child(
                                Button::new("clear_history")
                                    .danger()
                                    .label("清空历史")
                                    .disabled(self.history.is_empty())
                                    .on_click(cx.listener(|_this, _, window, cx| {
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
                                                    entity.update(cx, |this, cx| this.on_clear_history(cx));
                                                    true
                                                })
                                        });
                                    })),
                            ),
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
                            .gap_0p5()
                            .overflow_y_scrollbar()
                            .children(
                                self.history.iter().enumerate().map(|(idx, h)| {
                                    let fmt_tag = if h.format == "opus" {
                                        Tag::info().child("Opus")
                                    } else {
                                        Tag::secondary().child("WAV")
                                    };
                                    let path = h.path.clone();
                                    ListItem::new(("res", idx))
                                        .on_click(cx.listener(move |_this, _ev, _w, _cx| {
                                            open_file(&path);
                                        }))
                                        .child(
                                            div()
                                                .v_flex()
                                                .gap_0p5()
                                                .w_full()
                                                .child(
                                                    div()
                                                        .h_flex()
                                                        .items_center()
                                                        .gap_2()
                                                        .child(fmt_tag)
                                                        .child(
                                                            div()
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .child(h.device.clone()),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_color(rgb(0x9ca3af))
                                                                .child(format!(
                                                                    "{} · {}",
                                                                    format_duration(h.duration),
                                                                    format_size(h.size_bytes)
                                                                )),
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_color(rgb(0x9ca3af))
                                                        .child(format!(
                                                            "{} · {}",
                                                            format_datetime(h.recorded_at),
                                                            file_name(&h.path)
                                                        )),
                                                ),
                                        )
                                }),
                            )
                            .when(self.history.is_empty(), |this| {
                                this.child(
                                    div()
                                        .p_1()
                                        .text_sm()
                                        .text_color(rgb(0x9ca3af))
                                        .child("暂无录音记录"),
                                )
                            }),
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

        // 左侧竖 tab 栏(定宽 + 撑满高度,内容顶部对齐)。
        let sidebar = div()
            .v_flex()
            .w(px(132.0))
            .h_full()
            .p_2()
            .gap_1()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Ruvox · 拾声"),
            )
            .child(self.tab_button(ActiveTab::Record, "tab_record", cx))
            .child(self.tab_button(ActiveTab::Settings, "tab_settings", cx))
            .child(self.tab_button(ActiveTab::History, "tab_history", cx));

        // 右侧内容:滚动区 + 底部全局消息条(各 tab 操作的提示都在这里看)。
        let content = match self.tab {
            ActiveTab::Record => self.record_view(cx).into_any_element(),
            ActiveTab::Settings => self.settings_view(cx).into_any_element(),
            ActiveTab::History => self.history_view(cx).into_any_element(),
        };
        let body = div()
            .v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scrollbar()
                    .p_3()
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
            .h_flex()
            // h_flex 默认 items_center,会把侧栏垂直居中并压塌右侧高度,
            // 这里必须顶部对齐,高度由子元素 h_full 撑满。
            .items_start()
            .size_full()
            .child(sidebar)
            .child(body)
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

/// 用系统默认程序打开文件(Windows)。
fn open_file(path: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "", path])
        .spawn();
}

/// 时长转为友好格式:<60 秒显示「N 秒」,否则「MM:SS」,超 1 小时「H:MM:SS」。
fn format_duration(secs: f64) -> String {
    let t = secs.round().max(0.0) as u64;
    let h = t / 3600;
    let m = (t % 3600) / 60;
    let s = t % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else if t >= 60 {
        format!("{m:02}:{s:02}")
    } else {
        format!("{s} 秒")
    }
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
