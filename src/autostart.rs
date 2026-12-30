//! 开机启动模块：把本程序登记进当前用户的登录自启动项。
//!
//! 参照 Rupix 的 `autostart.rs` 实现，保持 Ru* 家族一致行为：
//! - Windows 写 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 的 `REG_SZ`（值为带引号的 exe 绝对路径）；
//! - 只写当前用户范围，无需管理员权限；
//! - 「是否开启」一律实时读系统登记，不另存期望值，被任务管理器改动后界面仍显示真实状态；
//! - 登记路径与当前 exe 不一致时按未开启处理，用户再点一次即用新路径覆盖（搬目录后自愈）。

use std::path::PathBuf;

/// 当前 exe 的绝对路径（自启动项要登记的就是它）。
fn exe_path() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("读取当前程序路径失败：{e}"))
}

/// 当前平台是否支持开机启动（Ruvox 面向 Windows，非 Windows 返回 `false`）。
pub fn is_supported() -> bool {
    cfg!(target_os = "windows")
}

/// 开机启动当前是否已开启（实时读注册表，不缓存）。
pub fn is_enabled() -> bool {
    platform::enabled()
}

/// 开启或关闭开机启动。
///
/// # 参数
/// - `on`: `true` 登记自启动项，`false` 删除登记（已不存在视为成功，可重复调用）。
///
/// # 返回
/// 成功返回 `Ok(())`；失败返回中文原因，由设置页状态栏原样展示，开关状态保持不变。
pub fn set_enabled(on: bool) -> Result<(), String> {
    platform::set(on)
}

// ————————————————————————— Windows —————————————————————————

#[cfg(target_os = "windows")]
mod platform {
    //! Windows 实现：往 `HKCU\...\CurrentVersion\Run` 写 / 删 `REG_SZ` 值。

    use super::exe_path;
    use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ, RRF_RT_REG_SZ, RegCloseKey,
        RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };

    /// Run 键路径（HKCU = 当前用户，无需管理员权限）。
    const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    /// 自启动项的值名（与品牌标识一致）。
    const VALUE_NAME: &str = "Ruvox";

    /// Rust 字符串 → UTF-16 结尾串（所有 `*W` 系 API 都要）。
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// 读 Run 键里的自启动项，且要求登记路径就是当前 exe。
    pub(super) fn enabled() -> bool {
        let Ok(exe) = exe_path() else {
            return false;
        };
        let sub_key = wide(RUN_KEY);
        let name = wide(VALUE_NAME);
        // 2KB 缓冲足够装下任何合法路径；RegGetValueW 按字节返回数据长度。
        let mut buf = [0u16; 1024];
        let mut bytes = (buf.len() * 2) as u32;
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        if err != ERROR_SUCCESS {
            // 文件不存在 = 没开过；其他错误一律按未开启处理，不阻断设置页。
            return false;
        }
        let units = &buf[..((bytes as usize / 2).min(buf.len()))];
        // 我们写入时带引号，比对前剥掉引号；Windows 路径大小写不敏感。
        decode_reg_sz(units)
            .trim_matches('"')
            .eq_ignore_ascii_case(&exe.to_string_lossy())
    }

    /// 把 `RegGetValueW` 读回的 REG_SZ UTF-16 数据解码成字符串。
    ///
    /// `RegGetValueW` 对 REG_SZ 返回的字节数包含结尾 NUL，必须先剔干净：
    /// 否则 `from_utf16_lossy` 会保留 `'\0'`，导致尾部引号剥不掉、路径比对恒不相等。
    fn decode_reg_sz(units: &[u16]) -> String {
        let end = units
            .iter()
            .rposition(|unit| *unit != 0)
            .map_or(0, |pos| pos + 1);
        String::from_utf16_lossy(&units[..end])
    }

    /// 写入或删除 Run 键中的自启动值。
    pub(super) fn set(on: bool) -> Result<(), String> {
        // 先算好写入内容再开句柄，避免出错时句柄泄漏。
        let value = if on {
            // 路径可能含空格，整体加引号，否则开机启动会被拆成两段执行。
            Some(format!("\"{}\"", exe_path()?.display()))
        } else {
            None
        };
        let sub_key = wide(RUN_KEY);
        let mut key: HKEY = std::ptr::null_mut();
        let opened = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                sub_key.as_ptr(),
                0,
                KEY_SET_VALUE,
                &mut key,
            )
        };
        if opened != ERROR_SUCCESS {
            return Err(format!("打开注册表 Run 键失败（错误码 {opened}）"));
        }
        let name = wide(VALUE_NAME);
        // 写 / 删结果统一在这里收口，HKEY 无 Drop，必须手动关闭。
        let result = if let Some(value) = &value {
            let units: Vec<u16> = value.encode_utf16().chain(std::iter::once(0)).collect();
            let bytes: Vec<u8> = units.iter().flat_map(|unit| unit.to_le_bytes()).collect();
            unsafe {
                RegSetValueExW(
                    key,
                    name.as_ptr(),
                    0,
                    REG_SZ,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                )
            }
        } else {
            unsafe { RegDeleteValueW(key, name.as_ptr()) }
        };
        let _ = unsafe { RegCloseKey(key) };
        match result {
            ERROR_SUCCESS => Ok(()),
            // 关闭时值本来就不在 = 已经是关闭状态，视为成功（幂等）。
            ERROR_FILE_NOT_FOUND if value.is_none() => Ok(()),
            code => Err(format!(
                "{}注册表自启动项失败（错误码 {code}）",
                if value.is_some() { "写入" } else { "删除" }
            )),
        }
    }

    #[cfg(test)]
    mod tests {
        //! Windows 自启动单测：只测纯字符串解码逻辑（不读写注册表）。

        use super::decode_reg_sz;

        /// 模拟 RegGetValueW 读回的数据（带引号 + 结尾 NUL）。
        #[test]
        fn decode_reg_sz_strips_quotes_and_trailing_nul() {
            let raw: Vec<u16> = "\"C:\\Program Files\\ruvox.exe\"\0"
                .encode_utf16()
                .collect();
            assert!(
                decode_reg_sz(&raw)
                    .trim_matches('"')
                    .eq_ignore_ascii_case("c:\\program files\\ruvox.exe")
            );
        }

        /// 无引号登记 + 连续多个 NUL 也应被正确剥离。
        #[test]
        fn decode_reg_sz_handles_unquoted_and_multi_nul() {
            let raw: Vec<u16> = "C:\\a\\ruvox.exe\0\0".encode_utf16().collect();
            assert_eq!(decode_reg_sz(&raw), "C:\\a\\ruvox.exe");
        }
    }
}

// ————————————————————————— 其他平台 —————————————————————————

#[cfg(not(target_os = "windows"))]
mod platform {
    //! 未适配平台：一律报告不支持，设置页隐藏开机启动开关。

    pub(super) fn enabled() -> bool {
        false
    }

    pub(super) fn set(_on: bool) -> Result<(), String> {
        Err("当前系统暂不支持开机启动".into())
    }
}
