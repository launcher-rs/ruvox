//! 系统托盘：图标、工具提示、右键菜单与动作分发。
//!
//! 架构文档 §5 /「双界面 UI」§8 落地：关闭窗口只隐藏到托盘，托盘常驻期间
//! 可直接「开始 / 停止录音」「显示窗口」「检查更新」与「退出」，无论当前是
//! 傻瓜模式还是高级模式都调用同一套录制状态机。

use std::cell::RefCell;
use std::rc::Rc;

use rgpui::{App, AppContext, Entity, TrayIconEvent, TrayMenuItem};

use crate::{log, ui::RecorderApp};

/// 托盘菜单唯一 id：唤出主窗口。
const ID_SHOW: &str = "show_window";
/// 托盘菜单唯一 id：开始 / 停止录音。
const ID_TOGGLE_RECORD: &str = "toggle_record";
/// 托盘菜单唯一 id：检查更新。
const ID_CHECK_UPDATE: &str = "check_update";
/// 托盘菜单唯一 id：退出程序。
const ID_QUIT: &str = "quit";

/// 生成托盘右键菜单；录制中把「开始录音」切换为「停止录音」。
pub fn menu(recording: bool) -> Vec<TrayMenuItem> {
    vec![
        TrayMenuItem::Action {
            label: "显示窗口".into(),
            id: ID_SHOW.into(),
        },
        TrayMenuItem::Action {
            label: if recording {
                "停止录音"
            } else {
                "开始录音"
            }
            .into(),
            id: ID_TOGGLE_RECORD.into(),
        },
        TrayMenuItem::Action {
            label: "检查更新".into(),
            id: ID_CHECK_UPDATE.into(),
        },
        TrayMenuItem::Separator,
        TrayMenuItem::Action {
            label: "退出".into(),
            id: ID_QUIT.into(),
        },
    ]
}

/// 注册托盘图标、提示、右键菜单与全部事件回调。
///
/// 主视图实体经 `Rc<RefCell<Option<...>>>` 桥接：托盘回调必须先于建窗注册，
/// 建窗完成后由 `main.rs` 填入实体。
pub fn setup(cx: &mut App, main_view: Rc<RefCell<Option<Entity<RecorderApp>>>>) {
    cx.set_tray_icon(Some(include_bytes!("../../assets/tray_idle.png")));
    cx.set_tray_tooltip("Ruvox · 拾声");
    cx.set_tray_menu(menu(false));

    // 左键 / 双击托盘图标 → 唤出主界面。
    cx.on_tray_icon_event(|event, cx| {
        if matches!(event, TrayIconEvent::LeftClick | TrayIconEvent::DoubleClick) {
            show_window(cx);
        }
    });

    // 托盘右键菜单动作。
    // rgpui-windows 在 TrackPopupMenu 模态循环期间持有 tray 的 RefCell 可变借用，
    // 菜单回调里若同步切换托盘图标/提示或退出，会触发 RefCell already borrowed panic；
    // 因此把动作投递到菜单关闭后的下一轮主线程循环再执行。
    cx.on_tray_menu_action(move |id, cx| {
        let id = id.to_string();
        let main_view = main_view.clone();
        cx.spawn(async move |app_cx| {
            app_cx.update(|cx| match id.as_str() {
                ID_SHOW => show_window(cx),
                ID_TOGGLE_RECORD => {
                    if let Some(view) = main_view.borrow().as_ref() {
                        log::info("从托盘菜单切换录制状态");
                        cx.update_entity(view, |app, view_cx| app.on_toggle_record(view_cx));
                    }
                }
                ID_CHECK_UPDATE => {
                    if let Some(view) = main_view.borrow().as_ref() {
                        log::info("从托盘菜单触发检查更新");
                        show_window(cx);
                        cx.update_entity(view, |app, view_cx| app.on_check_update(view_cx));
                    }
                }
                ID_QUIT => {
                    log::info("从托盘菜单退出");
                    cx.quit();
                }
                _ => {}
            });
        })
        .detach();
    });
}

/// 唤出主界面：窗口存在则激活显示；不存在（理论上不会）则保持托盘驻留。
pub fn show_window(cx: &mut App) {
    if let Some(&handle) = cx.windows().first() {
        let _ = cx.update_window(handle, |_, window, _| window.activate_window());
    }
}
