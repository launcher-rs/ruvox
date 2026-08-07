//! 主界面状态机与渲染(高级模式)。
//!
//! 架构文档「双界面 UI」的 `ViewMode` 抽象:当前实现高级视图,傻瓜试图/
//! 托盘后续补充。

use std::sync::Arc;
use std::time::Duration;

use rgpui::prelude::*;
use rgpui::{Context, FontWeight, SharedString, Window, div, rgb};
use rgpui_component::button::{Button, ButtonVariants};
use rgpui_component::list::ListItem;
use rgpui_component::progress::Progress;
use rgpui_component::separator::Separator;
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
    active: Option<Arc<RecordingState>>,   // 进行中的录制
    results: Vec<audio::RecordResult>,     // 已完成结果
    message: SharedString,
}

impl RecorderApp {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let devices = audio::list_output_devices().unwrap_or_default();
        let save_dir = audio::recordings_dir().unwrap_or_else(|_| ".".into());

        // 定时器:录制期间每秒重绘约 10 次,更新耗时/电平。
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(100)).await;
            let _ = this.update(cx, |app, cx| {
                if app.active.is_some() {
                    cx.notify();
                }
            });
        })
        .detach();

        Self {
            devices,
            save_dir,
            selected: 0,
            all: false,
            format: audio::OutputFormat::Wav,
            active: None,
            results: Vec::new(),
            message: SharedString::from(""),
        }
    }

    pub fn on_select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.all = false;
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
        match audio::start_recording(self.all, selected, &base, self.format) {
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
        self.results = results;
        self.message = SharedString::from("已停止");
        cx.notify();
    }

    pub fn on_open_folder(&self) {
        let _ = std::process::Command::new("explorer.exe").arg(&self.save_dir).spawn();
    }
}

impl Drop for RecorderApp {
    fn drop(&mut self) {
        if let Some(app) = self.active.take() {
            // 窗口关闭时若仍在录制,先保存避免丢数据。
            audio::stop_and_finalize(&app);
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
            .label("开始")
            .loading(recording)
            .on_click(cx.listener(|this, _, _, cx| this.on_start(cx)));
        let stop_btn = Button::new("stop")
            .danger()
            .label("停止")
            .disabled(!recording)
            .on_click(cx.listener(|this, _, _, cx| this.on_stop(cx)));

        let status_tag = if recording { Tag::success().child("录制中") } else { Tag::secondary().child("空闲") };

        div()
            .v_flex()
            .size_full()
            .p_4()
            .gap_3()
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
                            .child(div().text_sm().text_color(rgb(0x9ca3af)).child(format!("Save to: {}", self.save_dir))),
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
                                    .label("Open folder")
                                    .on_click(cx.listener(|this, _, _w, _cx| this.on_open_folder())),
                            ),
                    ),
            )
            .child(Separator::horizontal())
            // 设备选择区
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(div().text_lg().child("Devices"))
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .children(
                                self.devices
                                    .iter()
                                    .enumerate()
                                    .map(|(i, d)| {
                                        let selected = i == self.selected && !self.all;
                                        ListItem::new(("dev", i))
                                            .selected(selected)
                                            .on_click(cx.listener(move |this, _, _w, cx| this.on_select(i, cx)))
                                            .child(d.name.clone())
                                    }),
                            ),
                    )
                    .child(
                        Switch::new("all")
                            .label("Record all devices")
                            .checked(self.all)
                            .on_click(cx.listener(|this, checked, _w, cx| {
                                this.all = *checked;
                                this.selected = 0;
                                cx.notify();
                            })),
                    )
                    .child(
                        Switch::new("opus_out")
                            .label("Opus output (else WAV)")
                            .checked(self.format == audio::OutputFormat::Opus)
                            .on_click(cx.listener(|this, checked, _w, cx| {
                                this.format = if *checked {
                                    audio::OutputFormat::Opus
                                } else {
                                    audio::OutputFormat::Wav
                                };
                                cx.notify();
                            })),
                    ),
            )
            .child(Separator::horizontal())
            // 控制区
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
            // 状态区
            .child(
                div()
                    .v_flex()
                    .gap_1()
                    .child(
                        div()
                            .h_flex()
                            .items_center()
                            .gap_2()
                            .child(Tag::secondary().child(format!("Elapsed: {elapsed}s")))
                            .child(Tag::secondary().child(format!("Peak: {peak}%")))
                            .child(Tag::secondary().child(format!("Recording: {}", self.all))),
                    )
                    .child(
                        Progress::new("meter")
                            .value(meter_value as f32)
                            .color(meter_color)
                            .bg(rgb(0x1f2937)),
                    ),
            )
            .child(Separator::horizontal())
            // 录制结果列表
            .child(
                div()
                    .id("results")
                    .v_flex()
                    .size_full()
                    .gap_1()
                    .child(div().text_lg().child("Recordings"))
                    .child(
                        div()
                            .id("results_list")
                            .v_flex()
                            .gap_0p5()
                            .overflow_scroll()
                            .children(
                                self.results.iter().enumerate().map(|(idx, r)| {
                                    let files = [&r.opus, &r.wav]
                                        .into_iter()
                                        .filter(|p| !p.is_empty())
                                        .map(|p| file_name(p))
                                        .collect::<Vec<_>>()
                                        .join(" · ");
                                    ListItem::new(("res", idx))
                                        .child(format!("{} ({:.1}s)", r.name, r.duration))
                                        .child(div().text_color(rgb(0x9ca3af)).child(files))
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

/// 本地墙上时钟时间戳 `YYYYMMDD-HHMMSS`(不依赖外部 chrono 库)。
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