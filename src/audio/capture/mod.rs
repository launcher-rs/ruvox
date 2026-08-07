//! 可插拔采集源。
//!
//! [`CaptureSource`] 定义统一采集接口;当前实现回环捕获(loopback),
//! 后续可按 `input`(麦克风)、`mix`(混音)扩展。
//!
//! > 注:0.2.0 录制仍走同步 WAV 路径,此抽象供文档「管线化(步骤 2)」使用,
//! > 故暂允许 dead_code。

#![allow(dead_code)]

pub mod loopback;

use std::sync::mpsc;

/// 由采集源推给编码管线的音频数据块(交织 f32)。
pub type AudioBlock = Vec<f32>;

/// 一个采集源推送的一帧样本(含必要的元信息)。
pub struct SampleBlock {
    /// 交织 f32 采样。
    pub samples: AudioBlock,
    pub channels: u16,
    pub sample_rate: u32,
}

/// 采集源抽象:每类设备(loopback / input / mix)实现一个。
pub trait CaptureSource: Send {
    /// 显示名。
    fn name(&self) -> String;
    /// 该源原生采样率(编码器内部再重采样)。
    fn sample_rate(&self) -> u32;
    /// 该源声道数。
    fn channels(&self) -> u16;
    /// 打开流;采样回调把数据推进共享通道并更新峰值原子量。
    fn open(
        &self,
        tx: mpsc::Sender<SampleBlock>,
        peak: std::sync::Arc<std::sync::atomic::AtomicU32>,
    ) -> Result<cpal::Stream, String>;
}

/// 把任意采样格式转为 i16,同时计算用于电平表的峰值幅度,写入 WAV 写入器。
pub fn write_buffer<T>(
    wav: &mut crate::audio::encode::wav::WavWriter,
    data: &cpal::Data,
    peak: &std::sync::atomic::AtomicU32,
) -> Result<(), Box<dyn std::error::Error>>
where
    T: cpal::SizedSample,
    i16: cpal::FromSample<T>,
{
    let samples = data.as_slice::<T>().ok_or("unexpected sample format")?;
    let mut max: u32 = 0;
    for &s in samples {
        let v = s.to_sample::<i16>();
        let mag = u32::from(v.unsigned_abs());
        if mag > max {
            max = mag;
        }
        wav.push_i16(v)?;
    }
    peak.fetch_max(max / 327, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// 按实际采样格式分派写入 WAV。
pub fn write_any_format(
    wav: &mut crate::audio::encode::wav::WavWriter,
    data: &cpal::Data,
    format: cpal::SampleFormat,
    peak: &std::sync::atomic::AtomicU32,
) -> Result<(), String> {
    use cpal::{I24, U24};
    use cpal::SampleFormat as SF;
    let r = match format {
        SF::I8 => write_buffer::<i8>(wav, data, peak),
        SF::U8 => write_buffer::<u8>(wav, data, peak),
        SF::I16 => write_buffer::<i16>(wav, data, peak),
        SF::U16 => write_buffer::<u16>(wav, data, peak),
        SF::I24 => write_buffer::<I24>(wav, data, peak),
        SF::U24 => write_buffer::<U24>(wav, data, peak),
        SF::I32 => write_buffer::<i32>(wav, data, peak),
        SF::U32 => write_buffer::<u32>(wav, data, peak),
        SF::I64 => write_buffer::<i64>(wav, data, peak),
        SF::U64 => write_buffer::<u64>(wav, data, peak),
        SF::F32 => write_buffer::<f32>(wav, data, peak),
        SF::F64 => write_buffer::<f64>(wav, data, peak),
        other => Err(format!("unsupported sample format: {other}").into()),
    };
    r.map_err(|e| e.to_string())
}