// 系统音频回环录制 GUI（rgpui + rgpui-component）
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;

use std::sync::Arc;
use std::time::Duration;

use rgpui::{
    App, Bounds, Context, FontWeight, SharedString, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, px, rgb, size, prelude::*,
};
use rgpui_component::button::{Button, ButtonVariants};
use rgpui_component::list::ListItem;
use rgpui_component::progress::Progress;
use rgpui_component::separator::Separator;
use rgpui_component::spinner::Spinner;
use rgpui_component::switch::Switch;
use rgpui_component::tag::Tag;
use rgpui_component::{ActiveTheme, Disableable, StyledExt};
use rgpui_component_assets::Assets;
use rgpui_platform::application;

use audio::RecordingState;

/// 主界面状态
struct RecorderApp {
    devices: Vec<audio::DeviceInfo>,       // 可用的输出（回环）设备列表
    save_dir: String,                      // 录音保存目录
    selected: usize,                       // 当前选中的设备下标
    all: bool,                             // 是否录制所有设备
    active: Option<Arc<RecordingState>>,   // 进行中的录制会话
    results: Vec<audio::RecordResult>,     // 已完成的录制结果
    message: SharedString,                 // 底部状态提示文字
}

impl RecorderApp {
    fn new(cx: &mut Context<Self>) -> Self {
        let devices = audio::list_output_devices().unwrap_or_default();
        let save_dir = audio::recordings_dir().unwrap_or_else(|_| ".".into());

        // 定时器：录制期间每秒重绘约 10 次，让电平表/计时保持实时刷新。
        cx.spawn(async move |this, cx| loop {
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
            active: None,
            results: Vec::new(),
            message: SharedString::from(""),
        }
    }

    /// 选择某个设备作为录制目标
    fn on_select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index;
        self.all = false;
        cx.notify();
    }

    /// 开始录制
    fn on_start(&mut self, cx: &mut Context<Self>) {
        if self.active.is_some() {
            return;
        }
        let base = format!("{}\\recording-{}.wav", self.save_dir, timestamp());
        let selected = if self.all { None } else { Some(self.selected) };
        match audio::start_recording(self.all, selected, &base) {
            Ok(app) => {
                self.active = Some(app);
                self.message = SharedString::from(format!("正在录制 -> {base}"));
            }
            Err(e) => {
                self.message = SharedString::from(format!("启动失败: {e}"));
            }
        }
        cx.notify();
    }

    /// 停止录制并在后台完成收尾（写文件头、转 Opus）
    fn on_stop(&mut self, cx: &mut Context<Self>) {
        let Some(app) = self.active.take() else {
            return;
        };
        self.message = SharedString::from("正在停止...");
        cx.notify();

        cx.spawn(async move |this, cx| {
            let results = audio::stop_and_finalize(&app);
            let _ = this.update(cx, |app, cx| {
                app.results = results;
                app.message = SharedString::from("已停止");
                cx.notify();
            });
        })
        .detach();
    }

    /// 用资源管理器打开保存目录
    fn on_open_folder(&self) {
        let _ = std::process::Command::new("explorer.exe").arg(&self.save_dir).spawn();
    }
}

impl Drop for RecorderApp {
    fn drop(&mut self) {
        // 窗口关闭时若仍在录制，则先收尾保存，避免数据丢失
        if let Some(app) = self.active.take() {
            let _ = audio::stop_and_finalize(&app);
        }
    }
}

impl Render for RecorderApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // 当前是否正在录制，以及录制中的已用时与实时峰值
        let recording = self.active.is_some();
        let (elapsed, peak) = if let Some(app) = &self.active {
            (app.elapsed_secs(), app.take_peak_percent())
        } else {
            (0, 0)
        };

        let meter_color = if recording { rgb(0x22c55e) } else { rgb(0x4b5563) };

        // 感知电平曲线：对低/中音量做增强，使电平表在信号未到满幅时也有明显摆动。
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

        let stopping = self.message.as_ref() == "正在停止...";
        let status_tag = if recording {
            Tag::success().child("录制中")
        } else {
            Tag::secondary().child("空闲")
        };

        div()
            .v_flex()
            .size_full()
            .p_4()
            .gap_3()
            // 顶栏：标题 + 保存目录 + 状态标签 + 打开文件夹
            .child(
                div()
                    .h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .v_flex()
                            .gap_0p5()
                            .child(
                                div()
                                    .text_2xl()
                                    .font_weight(FontWeight::BOLD)
                                    .child("record_rs"),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(0x9ca3af))
                                    .child(format!("Save to: {}", self.save_dir)),
                            ),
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
            // 设备选择区：设备列表 + “录制所有设备”开关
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
                                            .on_click(cx.listener(
                                                move |this, _, _w, cx| this.on_select(i, cx),
                                            ))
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
                    ),
            )
            .child(Separator::horizontal())
            // 控制区：开始 / 停止按钮 + 状态提示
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
                    .when(stopping, |this| this.child(Spinner::new()))
                    .child(div().text_sm().child(self.message.clone())),
            )
            // 状态区：计时 / 峰值 / 录制模式 + 实时电平表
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
                                    ListItem::new(("res", idx))
                                        .child(format!("{} ({:.1}s)", r.name, r.duration))
                                        .child(div().text_color(rgb(0x9ca3af)).child(format!(
                                            "{} · {}",
                                            file_name(&r.opus),
                                            file_name(&r.wav)
                                        )))
                                }),
                            ),
                    ),
            )
    }
}

fn main() {
    let app = application().with_assets(Assets);
    app.run(|cx: &mut App| {
        // 必须先初始化组件库，再使用任何 rgpui-component 功能。
        rgpui_component::init(cx);
        rgpui_tokio::init(cx);

        // 所有窗口关闭后退出程序
        cx.on_window_closed(|cx, _id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(None, size(px(560.0), px(660.0)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("record_rs".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                let view = cx.new(|cx| RecorderApp::new(cx));
                cx.new(|cx| {
                    rgpui_component::Root::new(view, window, cx).bg(cx.theme().background)
                })
            },
        )
        .unwrap();
    });
}

/// 取路径中的文件名部分用于界面显示。
fn file_name(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

/// 本地墙上时钟时间戳 `YYYYMMDD-HHMMSS`（不依赖外部 chrono 库）。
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

    // 从“自公历纪元起的天数”换算年/月/日（Howard Hinnant 算法）。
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