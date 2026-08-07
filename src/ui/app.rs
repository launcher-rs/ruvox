//! 主界面状态机与渲染(高级模式)。
//!
//! 架构文档「双界面 UI」的 `ViewMode` 抽象:当前实现高级视图,傻瓜试图/
//! 托盘后续补充。

use std::sync::Arc;
use std::time::Duration;

use rgpui::prelude::*;
use rgpui::{Context, FontWeight, SharedString, Window, div, rgb};
use rgpui_component::button::{Button, ButtonVariants};
use rgpui_component::group_box::GroupBox;
use rgpui_component::list::ListItem;
use rgpui_component::progress::Progress;
use rgpui_component::radio::RadioGroup;
use rgpui_component::switch::Switch;
use rgpui_component::tag::Tag;
use rgpui_component::{Disableable, StyledExt};

use crate::audio::{self, RecordingState};

/// 主界面状态。
pub struct RecorderApp {
    devices: Vec<audio::DeviceInfo>,       // 可用设备列表
    save_dir: String,                      // 保存目录
    selected: usize,
    all: bool,
    format: audio::OutputFormat,           // 输出格式
    keep_awake: bool,                      // 录制时阻止系统休眠
    active: Option<Arc<RecordingState>>,   // 进行中的录制
    history: Vec<audio::HistoryEntry>,     // 录制历史(持久化)
    message: SharedString,
}

impl RecorderApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let devices = audio::list_output_devices().unwrap_or_default();
        let save_dir = audio::recordings_dir().unwrap_or_else(|_| ".".into());
        let settings = audio::load_settings(&save_dir);
        let history = audio::load_history(&save_dir);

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
            devices,
            save_dir,
            selected: settings.selected,
            all: settings.all,
            format: settings.format,
            keep_awake: settings.keep_awake,
            active: None,
            history,
            message: SharedString::from(""),
        }
    }

    /// 把当前界面选择写入 settings.json,下次启动恢复。
    fn persist_settings(&self) {
        let s = audio::Settings {
            format: self.format,
            selected: self.selected,
            all: self.all,
            keep_awake: self.keep_awake,
        };
        let _ = audio::save_settings(&self.save_dir, &s);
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
        let base = format!("{}\\recording-{}", self.save_dir, timestamp());
        let selected = if self.all { None } else { Some(self.selected) };
        let ext = match self.format {
            audio::OutputFormat::Wav => "wav",
            audio::OutputFormat::Opus => "opus",
            audio::OutputFormat::Flac => "flac",
        };
        match audio::start_recording(self.all, selected, &base, self.format, self.keep_awake) {
            Ok(app) => {
                self.active = Some(app);
                self.message = SharedString::from(format!("正在录制 -> {base}.{ext}"));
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
        self.message = SharedString::from("正在停止...");
        cx.notify();

        // 停流 + join 编码 worker,收尾即成品(WAV/Opus 均实时产出,无需转录)。
        let results = audio::stop_and_finalize(&app);
        let msg = self.append_history(results);
        self.message = SharedString::from(msg);
        cx.notify();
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
        let _ = audio::save_history(&self.save_dir, &history);
        self.history = history;
        msg
    }

    pub fn on_open_folder(&self) {
        let _ = std::process::Command::new("explorer.exe").arg(&self.save_dir).spawn();
    }
}

impl Drop for RecorderApp {
    fn drop(&mut self) {
        if let Some(app) = self.active.take() {
            // 窗口关闭时若仍在录制,先保存文件并把记录写入历史。
            let results = audio::stop_and_finalize(&app);
            let _ = self.append_history(results);
        }
    }
}

impl Render for RecorderApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.active.is_some();
        let (elapsed, peak) = if let Some(app) = &self.active {
            (app.elapsed_secs(), app.take_peak_percent())
        } else {
            (0_u64, 0_u32)
        };

        let meter_color = if recording { rgb(0x22c55e) } else { rgb(0x4b5563) };
        let meter_value = ((peak as f32 / 100.0).powf(0.3) * 100.0).min(100.0) as u32;

        let start_btn = Button::new("start")
            .primary()
            .label(if recording { "录制中…" } else { "开始录音" })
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
            .size_full()
            .p_4()
            .gap_3()
            // ===== 标题栏 =====
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child("record_rs"))
                            .child(div().text_sm().text_color(rgb(0x9ca3af)).child("系统音频回环录音")),
                    )
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(status_tag)
                            .child(
                                Button::new("open_folder")
                                    .secondary()
                                    .label("打开目录")
                                    .on_click(cx.listener(|this, _, _w, _cx| this.on_open_folder())),
                            ),
                    ),
            )
            // ===== 录音来源 =====
            .child(
                GroupBox::new()
                    .title(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("录音来源"))
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child("选择要录制哪个设备的输出;或开启「录制所有设备」。"),
                            )
                            .child(
                                RadioGroup::vertical("dev_radio")
                                    .selected_index(if self.all { None } else { Some(self.selected) })
                                    .disabled(self.all)
                                    .on_click(cx.listener(|this, &i, _w, cx| this.on_select(i, cx)))
                                    .children(self.devices.iter().map(|d| d.name.clone())),
                            )
                            .child(
                                Switch::new("all")
                                    .label("录制所有设备")
                                    .checked(self.all)
                                    .on_click(cx.listener(|this, checked, _w, cx| {
                                        this.all = *checked;
                                        this.selected = 0;
                                        this.persist_settings();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            // ===== 输出设置 =====
            .child(
                GroupBox::new()
                    .title(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("输出设置"))
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                RadioGroup::horizontal("fmt_group")
                                    .selected_index(Some(fmt_selected))
                                    .on_click(cx.listener(|this, &i, _w, cx| {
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
                            ),
                    ),
            )
            // ===== 录制设置 =====
            .child(
                GroupBox::new()
                    .title(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("录制设置"))
                    .child(
                        div()
                            .v_flex()
                            .gap_2()
                            .p_2()
                            .child(
                                Switch::new("keep_awake")
                                    .label("录制时阻止系统休眠")
                                    .checked(self.keep_awake)
                                    .on_click(cx.listener(|this, checked, _w, cx| {
                                        this.keep_awake = *checked;
                                        this.persist_settings();
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child("开启后长时录制不会被系统休眠中断(显示器仍可正常熄灭)。"),
                            ),
                    ),
            )
            // ===== 控制区 =====
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(start_btn)
                    .child(stop_btn),
            )
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .gap_2()
                    .child(div().text_sm().child(self.message.clone())),
            )
            // ===== 状态区 =====
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(Tag::secondary().child(format!("已录制 {}", format_duration(elapsed as f64))))
                            .child(Tag::secondary().child(format!("峰值 {peak}%"))),
                    )
                    .child(
                        Progress::new("meter")
                            .value(meter_value as f32)
                            .color(meter_color)
                            .bg(rgb(0x1f2937)),
                    ),
            )
            // ===== 录音历史 =====
            .child(
                div()
                    .id("results")
                    .v_flex()
                    .size_full()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .justify_between()
                            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("录音历史"))
                            .child(div().text_sm().text_color(rgb(0x9ca3af)).child("点击记录可打开文件")),
                    )
                    .child(
                        div()
                            .id("results_list")
                            .v_flex()
                            .gap_0p5()
                            .overflow_scroll()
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
                            ),
                    ),
            )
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

/// Unix 秒 → "YYYY-MM-DD HH:MM"(本地墙上时钟,不依赖 chrono)。
fn format_datetime(unix: u64) -> String {
    let secs = unix as i64;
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
        .unwrap_or(0) as i64;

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