//! 诊断日志模块：把启动、录制与更新检查等关键事件追加到配置目录。
//!
//! 参照 Rupix 的 `cap_log` 取证思路：日志写失败一律静默忽略，绝不阻塞
//! 录音主流程；用户可在设置页「关于」中打开日志目录排查问题。

use std::path::PathBuf;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

/// 日志级别，便于在日志里快速区分常规事件与异常。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// 常规运行事件（启动、录制起止、检查更新）。
    Info,
    /// 可恢复的异常（混音跳过、更新请求失败）。
    Warn,
    /// 影响功能的错误（设备打开失败、录制启动失败）。
    Error,
}

impl Level {
    /// 日志行中的级别标签。
    fn tag(self) -> &'static str {
        match self {
            Level::Info => "INFO",
            Level::Warn => "WARN",
            Level::Error => "ERROR",
        }
    }
}

/// 单个日志文件大小上限（2 MB），超过后把旧文件改名为备份再写新文件。
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// 日志文件名（位于 `%APPDATA%\ruvox\`）。
const LOG_FILE: &str = "ruvox.log";

/// 全局写锁：音频回调与 UI 线程可能并发写日志，避免两行内容交错。
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// 日志文件完整路径（`%APPDATA%\ruvox\ruvox.log`）。
///
/// 与 `settings.json` / `history.json` 同目录，方便用户从设置页一键打开；
/// 配置目录不可用时返回 `None`。
pub fn log_path() -> Option<PathBuf> {
    let dir = crate::audio::config_dir().ok()?;
    Some(PathBuf::from(dir).join(LOG_FILE))
}

/// 记录一条常规信息日志。
pub fn info(msg: &str) {
    write(Level::Info, msg);
}

/// 记录一条可恢复异常的告警日志。
pub fn warn(msg: &str) {
    write(Level::Warn, msg);
}

/// 记录一条影响功能的错误日志。
pub fn error(msg: &str) {
    write(Level::Error, msg);
}

/// 进程启动时写一行版本信息，便于从日志区分不同版本。
pub fn init() {
    info(&format!("启动 Ruvox · 拾声 v{}", env!("CARGO_PKG_VERSION")));
}

/// 写入一条带本地时间、进程号与级别的日志行。
///
/// 锁获取、目录创建或文件写入失败时直接忽略：诊断日志不应成为录音失败的原因。
pub fn write(level: Level, msg: &str) {
    let Ok(_guard) = WRITE_LOCK.lock() else {
        return;
    };
    let Some(path) = log_path() else {
        return;
    };
    // 超过上限时保留上一份备份（ruvox.log.bak），防止日志无限增长占满磁盘。
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > MAX_LOG_BYTES
    {
        let _ = std::fs::rename(&path, path.with_extension("log.bak"));
    }
    let line = format!(
        "[{}] [pid={}] [{}] {msg}\n",
        local_timestamp(),
        std::process::id(),
        level.tag()
    );
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// 读取系统本地墙上时钟，格式化为 `YYYY-MM-DD HH:MM:SS.mmm`。
fn local_timestamp() -> String {
    let mut t: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut t) };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}
