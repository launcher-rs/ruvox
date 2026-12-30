//! 设备枚举。

use cpal::Device;
use cpal::traits::{DeviceTrait, HostTrait};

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
    /// 超过可闻阈值的音频时长(秒)；为 0 表示全程静音、不应保存为录音。
    pub audible_secs: f64,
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
    /// 设备类型(输出 = 系统声音回环,输入 = 麦克风等外部声音)。
    pub kind: DeviceKind,
}

impl DeviceInfo {
    /// 界面展示名,带类型前缀,便于区分同名设备(如输出/输入都叫 Realtek)。
    pub fn display_name(&self) -> String {
        self.kind.with_name(&self.name)
    }
}

/// 设备类型:输出设备走回环捕获(系统声音),输入设备走直采(麦克风等外部声音)。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum DeviceKind {
    /// 输出设备(如扬声器),录制时以输入流形式打开(回环)。
    Output,
    /// 输入设备(如麦克风),录制时直接采集。
    Input,
}

impl DeviceKind {
    /// 界面展示用的中文类型名前缀。
    pub fn label(&self) -> &'static str {
        match self {
            DeviceKind::Output => "输出",
            DeviceKind::Input => "输入",
        }
    }

    /// 文件名用的 ASCII 类型标记,文件名里不放中文。
    pub fn file_tag(&self) -> &'static str {
        match self {
            DeviceKind::Output => "output",
            DeviceKind::Input => "input",
        }
    }

    /// 由原始设备名拼出界面展示名(与 [`DeviceInfo::display_name`] 同格式),
    /// 供尚未组装成 `DeviceInfo` 的调用方(录制管线)使用。
    pub fn with_name(&self, name: &str) -> String {
        format!("{} · {}", self.label(), name)
    }
}

/// 列出所有可用的输出设备(用于回环录制)。
pub fn list_output_devices() -> Result<Vec<DeviceInfo>, String> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for device in host.output_devices().map_err(|e| e.to_string())? {
        out.push(DeviceInfo {
            name: device_name(&device),
            kind: DeviceKind::Output,
        });
    }
    Ok(out)
}

/// 列出所有可用的输入设备(如麦克风,用于录制外部声音)。
pub fn list_input_devices() -> Result<Vec<DeviceInfo>, String> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for device in host.input_devices().map_err(|e| e.to_string())? {
        out.push(DeviceInfo {
            name: device_name(&device),
            kind: DeviceKind::Input,
        });
    }
    Ok(out)
}

/// 列出全部可用设备:输出在前、输入在后,顺序即界面单选与录制下标的依据。
///
/// 调用方(界面选择 `selected`、管线 `start_recording`)必须使用同一顺序,
/// 否则下标会指向错误的设备。
pub fn list_devices() -> Result<Vec<DeviceInfo>, String> {
    let mut all = list_output_devices()?;
    all.extend(list_input_devices()?);
    Ok(all)
}

/// 从设备名提炼纯 ASCII 文件名片段:只保留 ASCII 字母数字及 `_-+.()`,
/// 其余字符(含中文、空格)一律视为分隔符(连续的只产生一个 `-`)。
/// 全空时回落为 `device`(序号前缀保证同会话内不重名)。
/// 界面与历史仍显示完整中文名,只有落盘文件名是 ASCII 的。
pub(crate) fn ascii_token(name: &str) -> String {
    let mut out = String::new();
    // 前一个是分隔符时,下一个有效字符前补一个 `-`(开头不补)。
    let mut need_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+' | '(' | ')') {
            if need_dash && !out.is_empty() {
                out.push('-');
            }
            need_dash = false;
            out.push(c);
        } else {
            need_dash = true;
        }
    }
    // 掐掉首尾分隔符(Windows 尾空格/点非法),按字符截断防超长。
    let trimmed = out.trim_matches(|c| c == '-' || c == '_' || c == '.');
    let mut short: String = trimmed.chars().take(40).collect();
    while short.ends_with('-') || short.ends_with('_') || short.ends_with('.') {
        short.pop();
    }
    if short.is_empty() {
        short.push_str("device");
    }
    short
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_keeps_ascii_drops_chinese() {
        // 中文系统设备名:中文部分丢掉,ASCII 部分保留为标识。
        assert_eq!(
            ascii_token("扬声器 (Realtek(R) Audio)"),
            "(Realtek(R)-Audio)"
        );
        assert_eq!(ascii_token("麦克风阵列"), "device");
        assert_eq!(
            ascii_token("USB-Audio 2.0 (High+Def)"),
            "USB-Audio-2.0-(High+Def)"
        );
    }

    #[test]
    fn token_strips_illegal_and_trims() {
        // Windows 非法字符变分隔符,首尾分隔符掐掉。
        assert_eq!(ascii_token("A/B\\C:D*E?F\"G<H>I|J"), "A-B-C-D-E-F-G-H-I-J");
        assert_eq!(ascii_token("  spaced . . "), "spaced");
        // 全分隔符回落。
        assert_eq!(ascii_token("···"), "device");
        assert_eq!(ascii_token(""), "device");
    }
}
