//! 输出格式可插拔的编码器抽象。
//!
//! [`Encoder`] trait 定义统一编码接口;具体编码器放在各子模块:
//!
//! - [`wav`]:16-bit PCM WAV(现状行为,写入即落盘)
//! - [`opus`]:流式 Ogg-Opus(内部自选 Opus 后端,见 [`codec`])
//! - `flac`(计划):无损 FLAC
//!
//! 音频进入编码器的统一形态是**交织 f32 采样 + 原生采样率**,
//! 编码器内部自行处理重采样(opus)或直接写入(wav)。
//!
//! > 注:0.2.0 录制仍走同步 WAV 路径,`create_encoder`/`Encoder::push` 供文档
//! > 「管线化(步骤 2)」/「实时编码(步骤 3)」使用,暂允许 dead_code。

#![allow(dead_code)]

pub mod codec;
pub mod opus;
pub mod wav;

use std::path::Path;

/// 输出格式编码器。实现须 `Send`(在编码 worker 线程中运行)。
pub trait Encoder: Send {
    /// 当前写入路径(供 UI 展示/打开)。
    fn path(&self) -> &str;

    /// 喂入交织 f32 采样 + 原生声道数/采样率。
    /// 编码器内部自行重采样到目标格式所需采样率。
    fn push(&mut self, samples: &[f32], channels: u16, sample_rate: u32) -> Result<(), String>;

    /// 冲刷残留并封口(写 EOS / 修正总采样数),此后不可再 push。
    fn finish(&mut self) -> Result<(), String>;
}

/// 用给定格式创建编码器,文件写入 `output`(完整路径)。
pub fn create_encoder(
    format: super::config::OutputFormat,
    output: &str,
    channels: u16,
    sample_rate: u32,
) -> Result<Box<dyn Encoder>, String> {
    match format {
        super::config::OutputFormat::Wav => {
            Ok(Box::new(wav::WavEncoder::create(output, channels, sample_rate)?))
        }
        super::config::OutputFormat::Opus => {
            Ok(Box::new(opus::OggOpusEncoder::create(output, channels)?))
        }
        super::config::OutputFormat::Flac => Err("FLAC 编码器尚未实现".into()),
    }
}

/// 输出文件完整路径。
pub fn resolve_output(save_dir: &str, base: &str, ext: &str) -> String {
    Path::new(save_dir)
        .join(format!("{}.{}", base, ext))
        .to_string_lossy()
        .into_owned()
}
