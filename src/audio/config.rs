//! 录制配置:采集模式、输出格式、设备与目录。
//!
//! > 注:0.2.0 尚未接入 UI 配置,此类型供文档「双界面 UI」/「采集模式扩展」,
//! > 暂允许 dead_code。

#![allow(dead_code)]

/// 采集模式
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CaptureMode {
    /// 默认输出设备回环(现状)
    LoopbackDefault,
    /// 所有输出设备回环
    LoopbackAll,
    /// 麦克风/外接输入
    Input,
    /// 输入 + 回环混音
    Mix,
}

/// 输出格式
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum OutputFormat {
    /// 16-bit PCM WAV
    Wav,
    /// 有损压缩,极小体积
    Opus,
    /// 无损压缩(计划)
    Flac,
}

/// 一次录制的完整配置
#[derive(Clone, Debug)]
pub struct RecorderConfig {
    pub mode: CaptureMode,
    pub format: OutputFormat,
    /// 按名选设备;`None` 用默认设备
    pub device: Option<String>,
    /// 输出文件基础名(不含扩展名,如 `recording-20260807-153001`)
    pub output_base: String,
    pub save_dir: String,
}

impl RecorderConfig {
    /// 傻瓜模式默认配置:默认输出设备回环,输出 Opus。
    pub fn simple_default() -> Self {
        Self {
            mode: CaptureMode::LoopbackDefault,
            format: OutputFormat::Opus,
            device: None,
            output_base: String::new(),
            save_dir: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 用户设置持久化(settings.json,存于保存目录)
// ---------------------------------------------------------------------------

/// 可记忆的用户设置:界面选择结果,下次启动恢复。
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Settings {
    pub format: OutputFormat,
    pub selected: usize,
    pub all: bool,
    /// 多设备录制后是否自动合成混音轨(老版本配置文件缺该字段时默认开)。
    #[serde(default = "default_mix")]
    pub mix: bool,
}

/// 新字段的缺省值(开):老用户升级不断行为。
fn default_mix() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            format: OutputFormat::Opus,
            selected: 0,
            all: false,
            mix: true,
        }
    }
}

const SETTINGS_FILE: &str = "settings.json";

/// 设置文件完整路径(位于应用配置目录)。
fn settings_path() -> Option<std::path::PathBuf> {
    super::config_dir().ok().map(|dir| {
        std::path::Path::new(&dir)
            .join(SETTINGS_FILE)
            .to_owned()
    })
}

/// 读取设置;文件不存在或解析失败时返回默认值。
pub fn load_settings() -> Settings {
    let Some(path) = settings_path() else {
        return Settings::default();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Settings::default(),
    }
}

/// 保存设置。
pub fn save_settings(settings: &Settings) -> Result<(), String> {
    let path = settings_path().ok_or("无法定位配置目录")?;
    let text = serde_json::to_string_pretty(settings).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}
