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

/// 一条录制历史记录,持久化到配置文件(`%APPDATA%\ruvox\history.json`)。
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

/// 应用配置目录的绝对路径(`%APPDATA%\ruvox`),不存在则自动创建。
///
/// 与录音文件分开存放:设置(settings.json)与历史(history.json)这类
/// 缓存不随 `recordings` 目录混在一起。
///
/// 改名迁移:曾用名 `record_rs` 时期的旧配置目录如存在,且新目录下
/// 对应文件缺失,会自动复制过来,老用户升级不丢设置与历史。
pub fn config_dir() -> Result<String, String> {
    let base = std::env::var("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_default());
    let dir = base.join("ruvox");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    migrate_legacy_config(&base, &dir);
    Ok(dir.to_string_lossy().into_owned())
}

/// 从旧 `record_rs` 配置目录迁移 settings.json / history.json。
///
/// 只复制新目录缺失的文件,不覆盖、不删除旧目录,失败静默跳过
/// （配置缺失时上层本就回落默认值,不应阻塞启动）。
fn migrate_legacy_config(base: &std::path::Path, dir: &std::path::Path) {
    // 旧目录不存在时直接返回,避免无谓 IO。
    let legacy = base.join("record_rs");
    if legacy == dir || !legacy.is_dir() {
        return;
    }
    for name in ["settings.json", "history.json"] {
        let target = dir.join(name);
        if !target.exists() {
            let source = legacy.join(name);
            if source.is_file() {
                let _ = std::fs::copy(&source, &target);
            }
        }
    }
}