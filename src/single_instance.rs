//! 单实例防护:命名互斥锁防止多开,并支持新实例唤起已有实例的窗口。
//!
//! - 首次启动:创建 `Local\record_rs` 互斥锁并持有到进程结束(句柄故意泄漏,
//!   由 OS 在进程退出时回收),后续实例 `CreateMutexW` 会得到
//!   `ERROR_ALREADY_EXISTS`,判断为多开。
//! - 多开时:置位 `Local\record_rs_show` 命名事件,通知已在运行的实例把
//!   主界面唤起(它有托盘驻留逻辑,窗口可能已隐藏),然后本进程退出。

use std::sync::atomic::{AtomicPtr, Ordering};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject};

const MUTEX_NAME: &str = "Local\\record_rs_single_instance";
const SHOW_EVENT_NAME: &str = "Local\\record_rs_show_window";

/// 本进程持有的单实例互斥锁句柄。放进 static 保证进程生命周期内不被释放,
/// 进程退出时由 OS 自动回收。
static MUTEX_HANDLE: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(std::ptr::null_mut());

/// 尝试获取单实例锁。
///
/// 返回 `true` 表示本进程是唯一实例,应继续启动;返回 `false` 表示已有
/// 实例在运行,调用方应通知对方并退出。
pub fn acquire() -> bool {
    unsafe {
        let wide: Vec<u16> = MUTEX_NAME.encode_utf16().chain(Some(0)).collect();
        let handle = CreateMutexW(std::ptr::null(), 0, wide.as_ptr());
        if handle.is_null() {
            // 创建失败(如权限/环境异常):不阻塞,放行,避免误判导致无法启动。
            return true;
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return false;
        }
        MUTEX_HANDLE.store(handle, Ordering::Relaxed);
        true
    }
}

/// 通知已在运行的实例把主界面唤起(窗口可能被隐藏到托盘)。
pub fn request_show_window() {
    unsafe {
        let wide: Vec<u16> = SHOW_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
        let handle = CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr());
        if handle.is_null() {
            return;
        }
        let _ = SetEvent(handle);
        let _ = CloseHandle(handle);
    }
}

/// 检查是否收到「唤起窗口」信号(由新启动的实例置位),读取后自动复位。
pub fn take_show_request() -> bool {
    unsafe {
        let wide: Vec<u16> = SHOW_EVENT_NAME.encode_utf16().chain(Some(0)).collect();
        let handle = CreateEventW(std::ptr::null(), 0, 0, wide.as_ptr());
        if handle.is_null() {
            return false;
        }
        let signaled = WaitForSingleObject(handle, 0) == WAIT_OBJECT_0;
        let _ = CloseHandle(handle);
        signaled
    }
}
