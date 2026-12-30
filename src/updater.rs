//! 应用内更新检查：通过 GitHub Releases API 查询最新版本。
//!
//! 参考 Rupix 的发版约定（`launcher-rs/<app>`、tag `vX.Y.Z`）设计，供开源后
//! 首次发版直接生效；当前仓库尚无 Release 时优雅降级为「暂无发布版本」。
//! 请求走 Windows 自带 WinHTTP，不引入 reqwest/ureq 等第三方 HTTP 依赖，
//! 与「轻量级」定位和最小发布体积保持一致。

use windows_sys::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_DEFAULT_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPTION_CONNECT_TIMEOUT,
    WINHTTP_OPTION_RECEIVE_TIMEOUT, WINHTTP_OPTION_SEND_TIMEOUT, WINHTTP_QUERY_FLAG_NUMBER,
    WINHTTP_QUERY_STATUS_CODE, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest,
    WinHttpSetOption,
};

use crate::log;

/// 仓库组织与名称（与 GitHub remote `launcher-rs/ruvox` 一致）。
const REPO_OWNER: &str = "launcher-rs";
const REPO_NAME: &str = "ruvox";
/// 更新检查 API 主机与路径。
const API_HOST: &str = "api.github.com";
const API_PORT: u16 = 443;
/// 单次网络超时（毫秒）：网络异常时不让「检查更新」长期卡住。
const TIMEOUT_MS: u32 = 5_000;
/// 响应体上限（256 KB），防止异常响应占内存。
const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// 更新检查结果，供界面展示不同提示文案。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheck {
    /// 当前版本已是最新。
    UpToDate,
    /// 发现新版本：`version` 为 tag 版本号，`url` 为发布页，`notes` 为发布说明摘要。
    Available {
        /// 远端版本号（如 `0.3.0`）。
        version: String,
        /// 发布下载地址。
        url: String,
        /// 发布说明摘要（可能为空）。
        notes: String,
    },
    /// 仓库尚无正式 Release（开源初期常见状态）。
    NoRelease,
    /// 检查失败，附带便于排查的中文原因。
    Failed(String),
}

/// 检查是否有新版本（含阻塞网络 IO，调用方应在后台线程执行）。
///
/// 无论成功、无发布还是失败都会写一行诊断日志，便于用户反馈问题时取证。
pub fn check_latest() -> UpdateCheck {
    log::info("开始检查更新（GitHub Releases）");
    let path = format!("/repos/{REPO_OWNER}/{REPO_NAME}/releases/latest");
    let result = https_get(API_HOST, &path);
    let outcome = match result {
        Err(e) => UpdateCheck::Failed(e),
        Ok((404, _)) => UpdateCheck::NoRelease,
        // GitHub 未认证 API 对共享出口 IP 常会限流，给出可操作的提示而非裸状态码。
        Ok((403, _)) => {
            UpdateCheck::Failed("更新服务暂时限流，请稍后重试或前往仓库 Releases 页查看".into())
        }
        Ok((status, _)) if status != 200 => {
            UpdateCheck::Failed(format!("更新服务器返回 HTTP {status}"))
        }
        Ok((_, body)) => parse_release(&body).unwrap_or_else(UpdateCheck::Failed),
    };
    match &outcome {
        UpdateCheck::Available { version, .. } => {
            log::info(&format!("发现新版本：{version}"));
        }
        UpdateCheck::UpToDate => log::info("当前已是最新版本"),
        UpdateCheck::NoRelease => log::info("仓库暂无正式 Release"),
        UpdateCheck::Failed(e) => log::warn(&format!("检查更新失败：{e}")),
    }
    outcome
}

/// 在系统默认浏览器中打开发布页，由用户自行下载新版安装包。
///
/// 只放行本仓库的 HTTPS 发布页链接，避免远端数据拼接出任意命令；
/// 返回 `true` 表示已成功拉起浏览器。
pub fn open_release_page(url: &str) -> bool {
    let prefix = format!("https://github.com/{REPO_OWNER}/{REPO_NAME}/");
    if !url.starts_with(&prefix) || url.contains('&') || url.contains('"') {
        return false;
    }
    // 与历史页打开文件一致，用 cmd start 交给系统默认浏览器。
    std::process::Command::new("cmd")
        .args(["/c", "start", "", url])
        .spawn()
        .is_ok()
}

/// WinHTTP 句柄包装：任一错误分支提前返回时也自动关闭系统句柄，避免资源泄漏。
struct WinHttpHandle(*mut std::ffi::c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }
}

/// 通过 WinHTTP 发起一次 HTTPS GET，返回 `(HTTP 状态码, 响应体)`。
fn https_get(host: &str, path: &str) -> Result<(u32, String), String> {
    // session → connect → request 的声明顺序保证 drop 时按 request → connect → session 关闭。
    let session = WinHttpHandle(unsafe {
        WinHttpOpen(
            std::ptr::null(),
            WINHTTP_ACCESS_TYPE_DEFAULT_PROXY,
            std::ptr::null(),
            std::ptr::null(),
            0,
        )
    });
    if session.0.is_null() {
        return Err("初始化网络组件失败".into());
    }
    // 连接、发送、接收分别设超时，避免代理或断网时检查更新卡死。
    for option in [
        WINHTTP_OPTION_CONNECT_TIMEOUT,
        WINHTTP_OPTION_SEND_TIMEOUT,
        WINHTTP_OPTION_RECEIVE_TIMEOUT,
    ] {
        unsafe {
            WinHttpSetOption(
                session.0,
                option,
                (&TIMEOUT_MS as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    let host_wide = wide(host);
    let connect =
        WinHttpHandle(unsafe { WinHttpConnect(session.0, host_wide.as_ptr(), API_PORT, 0) });
    if connect.0.is_null() {
        return Err("连接更新服务器失败".into());
    }

    let verb = wide("GET");
    let path_wide = wide(path);
    let request = WinHttpHandle(unsafe {
        WinHttpOpenRequest(
            connect.0,
            verb.as_ptr(),
            path_wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        )
    });
    if request.0.is_null() {
        return Err("创建更新请求失败".into());
    }

    // GitHub API 要求 User-Agent；Accept 指定 v3 JSON 格式。
    let headers = wide(&format!(
        "User-Agent: {REPO_NAME}/{}\r\nAccept: application/vnd.github+json\r\n",
        env!("CARGO_PKG_VERSION")
    ));
    if unsafe {
        WinHttpSendRequest(
            request.0,
            headers.as_ptr(),
            u32::MAX, // -1：按 NUL 结尾自动计算请求头长度。
            std::ptr::null(),
            0,
            0,
            0,
        )
    } == 0
    {
        return Err("发送更新请求失败".into());
    }
    if unsafe { WinHttpReceiveResponse(request.0, std::ptr::null_mut()) } == 0 {
        return Err("接收更新响应失败".into());
    }

    let mut status: u32 = 0;
    let mut status_len = std::mem::size_of::<u32>() as u32;
    if unsafe {
        WinHttpQueryHeaders(
            request.0,
            // 必须带 FLAG_NUMBER，否则 WinHTTP 按文本返回状态码，4 字节数值缓冲会查询失败。
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            std::ptr::null(),
            (&mut status as *mut u32).cast(),
            &mut status_len,
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err("读取更新响应状态失败".into());
    }

    let mut body = Vec::new();
    loop {
        let mut chunk = [0u8; 4096];
        let mut read = 0u32;
        if unsafe {
            WinHttpReadData(
                request.0,
                chunk.as_mut_ptr().cast(),
                chunk.len() as u32,
                &mut read,
            )
        } == 0
        {
            return Err("读取更新响应内容失败".into());
        }
        if read == 0 {
            break;
        }
        if body.len() + read as usize > MAX_RESPONSE_BYTES {
            return Err("更新响应内容过大".into());
        }
        body.extend_from_slice(&chunk[..read as usize]);
    }
    let text = String::from_utf8(body).map_err(|_| "更新响应编码异常".to_string())?;
    Ok((status, text))
}

/// 解析 GitHub `/releases/latest` 的 JSON 响应，并与当前编译版本比较。
fn parse_release(json: &str) -> Result<UpdateCheck, String> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("解析更新信息失败：{e}"))?;
    // /releases/latest 默认只返回最新正式版，这里仍兜底跳过草稿与预发布。
    if value
        .get("draft")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
        || value
            .get("prerelease")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    {
        return Ok(UpdateCheck::NoRelease);
    }
    let tag = value.get("tag_name").and_then(|v| v.as_str()).unwrap_or("");
    let latest = parse_version(tag).ok_or_else(|| format!("无法识别发布版本号：{tag}"))?;
    let current = parse_version(env!("CARGO_PKG_VERSION")).unwrap_or((0, 0, 0));
    if latest <= current {
        return Ok(UpdateCheck::UpToDate);
    }
    let url = value
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if url.is_empty() {
        return Err("发布信息缺少下载地址".into());
    }
    // 发布说明只取前 120 字符，去掉换行，供状态栏 / 对话框简短展示。
    let notes: String = value
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .replace(['\r', '\n'], " ")
        .chars()
        .take(120)
        .collect();
    Ok(UpdateCheck::Available {
        version: tag.trim_start_matches('v').to_string(),
        url,
        notes: notes.trim().to_string(),
    })
}

/// 解析 `v?MAJOR.MINOR.PATCH` 形式为可比较的三元组；解析失败返回 `None`。
fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.trim().trim_start_matches(['v', 'V']).split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    Some((major, minor, patch))
}

/// Rust 字符串转 UTF-16 结尾串（`*W` 系 Win32 API 要求）。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    //! 更新检查纯逻辑单测：不发起实际网络请求。

    use super::*;

    #[test]
    fn parse_version_handles_v_prefix() {
        assert_eq!(parse_version("v0.3.0"), Some((0, 3, 0)));
        assert_eq!(parse_version("1.9.4"), Some((1, 9, 4)));
        assert_eq!(parse_version("v1.2"), None);
    }

    #[test]
    fn parse_release_detects_newer_version() {
        let json = r#"{
            "tag_name": "v99.0.0",
            "html_url": "https://github.com/launcher-rs/ruvox/releases/tag/v99.0.0",
            "body": "新版说明\n第二行",
            "draft": false,
            "prerelease": false
        }"#;
        assert_eq!(
            parse_release(json),
            Ok(UpdateCheck::Available {
                version: "99.0.0".into(),
                url: "https://github.com/launcher-rs/ruvox/releases/tag/v99.0.0".into(),
                notes: "新版说明 第二行".into(),
            })
        );
    }

    #[test]
    fn parse_release_skips_old_and_prerelease() {
        let old = r#"{"tag_name":"v0.0.1","html_url":"https://github.com/launcher-rs/ruvox/releases/tag/v0.0.1"}"#;
        assert_eq!(parse_release(old), Ok(UpdateCheck::UpToDate));
        let pre = r#"{"tag_name":"v99.0.0","prerelease":true,"html_url":"https://github.com/launcher-rs/ruvox/releases/tag/v99.0.0"}"#;
        assert_eq!(parse_release(pre), Ok(UpdateCheck::NoRelease));
    }

    /// 手动联调：验证 WinHTTP 到 GitHub Releases API 的真实请求链路。
    /// 运行：`cargo test updater::tests::live_check_latest -- --ignored --nocapture`
    #[test]
    #[ignore = "需要联网访问 GitHub，仅在手动联调时运行"]
    fn live_check_latest() {
        eprintln!("实际检查结果：{:?}", check_latest());
    }
}
