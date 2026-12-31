//! 应用入口模块：初始化 rgpui，挂载主窗口与托盘，单实例常驻。
//!
//! Ruvox（拾声）：录制系统声音，拾取所闻。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod autostart;
mod log;
mod single_instance;
mod ui;
mod updater;

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rgpui::{
    ActiveTheme, App, Bounds, Entity, WindowBounds, prelude::*, px, size, title_bar::TitleBar,
};
use rgpui_platform::application;

fn main() {
    // 命令行快速校验：--version / -V / --help 直接输出信息并退出，供 CI 冒烟验证 exe 可运行；
    // 放在单实例互斥锁之前，避免占用锁或启动 GUI 与托盘。
    match std::env::args().nth(1).as_deref() {
        Some("-V" | "--version") => {
            println!("Ruvox · 拾声 {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        Some("-h" | "--help") => {
            println!(
                "Ruvox · 拾声\n用法：ruvox [-V|--version] [-h|--help]\n无参数时启动主窗口并常驻托盘。"
            );
            return;
        }
        _ => {}
    }
    // 防止多开:已有实例运行时不重复启动,而是唤起它的窗口后退出。
    if !single_instance::acquire() {
        single_instance::request_show_window();
        return;
    }
    // 初始化诊断日志（写入 %APPDATA%\ruvox\ruvox.log），随后才执行其余启动流程。
    log::init();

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
                    cx.update(ui::tray::show_window);
                }
                timer = cx.background_executor().timer(Duration::from_millis(300));
            }
        })
        .detach();

        // 关闭窗口只是隐藏到托盘,不退出;仅托盘菜单「退出」才真正退出。
        cx.set_keep_alive_without_windows(true);

        // 主视图实体经 Rc 桥接给托盘回调：建窗后才能拿到，但回调需在此前注册。
        let main_view: Rc<RefCell<Option<Entity<ui::RecorderApp>>>> = Rc::new(RefCell::new(None));
        ui::tray::setup(cx, main_view.clone());

        let bounds = Bounds::centered(None, size(px(640.0), px(660.0)), cx);
        // 隐藏系统标题栏，由 TitleBar 组件自绘品牌、状态与窗口控制按钮；
        // 仍保留窗口标题供任务栏 / Alt+Tab 与窗口查找识别。
        let mut window_options = TitleBar::window_options();
        window_options.titlebar = Some(rgpui::TitlebarOptions {
            title: Some("Ruvox · 拾声".into()),
            ..TitleBar::title_bar_options()
        });
        window_options.window_bounds = Some(WindowBounds::Windowed(bounds));
        cx.open_window(window_options, |window, cx| {
            // 点关闭按钮时隐藏到托盘而非销毁窗口。
            window.on_window_should_close(cx, |window, _cx| {
                window.hide_window();
                false
            });

            let view = cx.new(ui::RecorderApp::new);
            *main_view.borrow_mut() = Some(view.clone());
            cx.new(|cx| rgpui::Root::new(view, cx).bg(cx.theme().background))
        })
        .unwrap();
    });
}
