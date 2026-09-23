//! 应用入口模块：初始化 rgpui，挂载主窗口与托盘，单实例常驻。
//!
//! Ruvox（拾声）：录制系统声音，拾取所闻。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod single_instance;
mod ui;

use std::time::Duration;

use rgpui::{
    ActiveTheme, App, Bounds, TitlebarOptions, TrayIconEvent, TrayMenuItem, WindowBounds,
    WindowOptions, size, px, prelude::*,
};
use rgpui_platform::application;

fn main() {
    // 防止多开:已有实例运行时不重复启动,而是唤起它的窗口后退出。
    if !single_instance::acquire() {
        single_instance::request_show_window();
        return;
    }

    let app = application();
    app.run(|cx: &mut App| {
        // 初始化 rgpui 内置组件库(含主题/菜单/输入/列表/表格/扩展组件)。
        rgpui::init_all(cx);

        // 轮询「唤起窗口」信号:被二次启动的实例触发,把主界面唤回前台。
        cx.spawn(async move |cx| {
            let mut timer = cx.background_executor().timer(Duration::from_millis(300));
            loop {
                timer.await;
                if single_instance::take_show_request() {
                    cx.update(show_window);
                }
                timer = cx.background_executor().timer(Duration::from_millis(300));
            }
        })
        .detach();

        // 关闭窗口只是隐藏到托盘,不退出;仅托盘菜单「退出」才真正退出。
        cx.set_keep_alive_without_windows(true);

        // 系统托盘:图标 + 工具提示 + 右键菜单。
        cx.set_tray_icon(Some(include_bytes!("../assets/tray_idle.png")));
        cx.set_tray_tooltip("Ruvox · 拾声");
        cx.set_tray_menu(vec![
            TrayMenuItem::Action {
                label: "显示窗口".into(),
                id: "show_window".into(),
            },
            TrayMenuItem::Separator,
            TrayMenuItem::Action {
                label: "退出".into(),
                id: "quit".into(),
            },
        ]);

        // 左键 / 双击托盘图标 → 唤出主界面。
        cx.on_tray_icon_event(|event, cx| {
            if matches!(event, TrayIconEvent::LeftClick | TrayIconEvent::DoubleClick) {
                show_window(cx);
            }
        });

        // 托盘右键菜单动作。
        cx.on_tray_menu_action(|id, cx| match id.as_ref() {
            "show_window" => show_window(cx),
            "quit" => cx.quit(),
            _ => {}
        });

        let bounds = Bounds::centered(None, size(px(640.0), px(660.0)), cx);
        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Ruvox · 拾声".into()),
                    ..Default::default()
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                ..Default::default()
            },
            |window, cx| {
                // 点关闭按钮时隐藏到托盘而非销毁窗口。
                window.on_window_should_close(cx, |window, _cx| {
                    window.hide_window();
                    false
                });

                let view = cx.new(ui::RecorderApp::new);
                cx.new(|cx| {
                    rgpui::Root::new(view, cx).bg(cx.theme().background)
                })
            },
        )
        .unwrap();
    });
}

/// 唤出主界面:窗口存在则激活显示;不存在(理论上不会)则不再重建,
/// 保持托盘驻留。
fn show_window(cx: &mut App) {
    if let Some(&handle) = cx.windows().first() {
        let _ = cx.update_window(handle, |_, window, _| window.activate_window());
    }
}
