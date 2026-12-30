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

/// 把任意采样格式转为交织 f32,同时计算用于电平表的峰值幅度。
fn collect_f32<T>(
    out: &mut Vec<f32>,
    data: &cpal::Data,
    peak: &std::sync::atomic::AtomicU32,
) -> Result<(), Box<dyn std::error::Error>>
where
    T: cpal::SizedSample,
    f32: cpal::FromSample<T>,
{
    let samples = data.as_slice::<T>().ok_or("unexpected sample format")?;
    out.reserve(samples.len());
    let mut max: u32 = 0;
    for &s in samples {
        let v = s.to_sample::<f32>();
        let mag = (v.abs() * 100.0).min(100.0) as u32;
        if mag > max {
            max = mag;
        }
        out.push(v);
    }
    peak.fetch_max(max, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

/// 按实际采样格式把一帧数据转为交织 f32 采样,并更新峰值原子量(0-100)。
/// 供实时采集回调使用:只做轻活,不触碰编码器。
pub fn data_to_f32(
    out: &mut Vec<f32>,
    data: &cpal::Data,
    format: cpal::SampleFormat,
    peak: &std::sync::atomic::AtomicU32,
) -> Result<(), String> {
    use cpal::SampleFormat as SF;
    use cpal::{I24, U24};
    let r = match format {
        SF::I8 => collect_f32::<i8>(out, data, peak),
        SF::U8 => collect_f32::<u8>(out, data, peak),
        SF::I16 => collect_f32::<i16>(out, data, peak),
        SF::U16 => collect_f32::<u16>(out, data, peak),
        SF::I24 => collect_f32::<I24>(out, data, peak),
        SF::U24 => collect_f32::<U24>(out, data, peak),
        SF::I32 => collect_f32::<i32>(out, data, peak),
        SF::U32 => collect_f32::<u32>(out, data, peak),
        SF::I64 => collect_f32::<i64>(out, data, peak),
        SF::U64 => collect_f32::<u64>(out, data, peak),
        SF::F32 => collect_f32::<f32>(out, data, peak),
        SF::F64 => collect_f32::<f64>(out, data, peak),
        other => Err(format!("unsupported sample format: {other}").into()),
    };
    r.map_err(|e| e.to_string())
}
