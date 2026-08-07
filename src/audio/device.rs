//! 设备枚举。

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::Device;

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".into())
}

/// 一次录制的最终结果。
#[derive(Clone, Debug)]
pub struct RecordResult {
    pub name: String, // 设备名
    pub wav: String,  // WAV 文件路径
    pub opus: String, // Opus 文件路径(可能为空)
    pub duration: f64,
}

/// 一条录制历史记录,持久化到配置文件(`%APPDATA%\record_rs\history.json`)。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct HistoryEntry {
    pub device: String,   // 设备名
    pub path: String,     // 文件完整路径
    pub format: String,   // "opus" / "wav"
    pub duration: f64,    // 时长(秒)
    pub size_bytes: u64,  // 文件大小
    pub recorded_at: u64, // 录制完成时间(Unix 秒)
}

/// 可用设备信息。
pub struct DeviceInfo {
    pub name: String,
}

/// 列出所有可用的输出设备(用于回环录制)。
pub fn list_output_devices() -> Result<Vec<DeviceInfo>, String> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for device in host.output_devices().map_err(|e| e.to_string())? {
        out.push(DeviceInfo {
            name: device_name(&device),
        });
    }
    Ok(out)
}

/// 默认录音目录的绝对路径,不存在则自动创建。
///
/// 使用当前目录下的 `recordings` 子目录,避免录音落到意外的根目录,
/// 并向上层界面返回完整路径。
pub fn recordings_dir() -> Result<String, String> {
    let dir = std::env::current_dir()
        .map_err(|e| e.to_string())?
        .join("recordings");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

/// 应用配置目录的绝对路径(`%APPDATA%\record_rs`),不存在则自动创建。
///
/// 与录音文件分开存放:设置(settings.json)与历史(history.json)这类
/// 缓存不随 `recordings` 目录混在一起。
pub fn config_dir() -> Result<String, String> {
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
    let dir = base.join("record_rs");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}