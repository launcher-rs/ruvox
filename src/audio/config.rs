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
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OutputFormat {
    /// 16-bit PCM WAV(现状默认)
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
