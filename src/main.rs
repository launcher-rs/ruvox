// 系统音频回环录制 GUI(rgpui + rgpui-component)
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audio;
mod ui;

use rgpui::{
    App, Bounds, TitlebarOptions, WindowBounds, WindowOptions, size, px, prelude::*,
};
use rgpui_component::ActiveTheme;
use rgpui_platform::application;

use rgpui_component_assets::Assets;

fn main() {
    let app = application().with_assets(Assets);
    app.run(|cx: &mut App| {
        // 必须先初始化组件库,再使用任何 rgpui-component 功能。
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
                let view = cx.new(ui::RecorderApp::new);
                cx.new(|cx| {
                    rgpui_component::Root::new(view, window, cx).bg(cx.theme().background)
                })
            },
        )
        .unwrap();
    });
}
