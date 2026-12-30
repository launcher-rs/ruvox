//! 回环捕获源:捕获系统输出设备(声卡输出)为输入流。

use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
    mpsc,
};

use cpal::{
    Data, Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

const DEFAULT_DEVICE_ERR: &str = "no output device available";

use super::SampleBlock;

/// 单个回环设备的信息。
#[derive(Clone)]
pub struct LoopbackDevice {
    pub name: String,
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".into())
}

/// 列出所有可用的输出设备(用于回环录制)。
pub fn list_output_devices() -> Result<Vec<LoopbackDevice>, String> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for device in host.output_devices().map_err(|e| e.to_string())? {
        out.push(LoopbackDevice {
            name: device_name(&device),
        });
    }
    Ok(out)
}

/// 把任意采样格式转为 i16,同时计算用于电平表的峰值幅度。
fn write_buffer<T>(
    tx_sink: &mut Vec<f32>,
    data: &Data,
    peak: &AtomicU32,
) -> Result<(), Box<dyn std::error::Error>>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let samples = data.as_slice::<T>().ok_or("unexpected sample format")?;
    let mut max: u32 = 0;
    for &s in samples {
        let v = s.to_sample::<f32>();
        let mag = (v * 32768.0).abs() as u32;
        if mag > max {
            max = mag;
        }
        tx_sink.push(s.to_sample::<f32>());
    }
    peak.fetch_max(max / 327, Ordering::Relaxed);
    Ok(())
}

fn convert_any_format(
    out: &mut Vec<f32>,
    data: &Data,
    format: SampleFormat,
    peak: &AtomicU32,
) -> Result<(), String> {
    let r: Result<(), Box<dyn std::error::Error>> = match format {
        SampleFormat::I8 => write_buffer::<i8>(out, data, peak),
        SampleFormat::U8 => write_buffer::<u8>(out, data, peak),
        SampleFormat::I16 => write_buffer::<i16>(out, data, peak),
        SampleFormat::U16 => write_buffer::<u16>(out, data, peak),
        SampleFormat::I24 => write_buffer::<cpal::I24>(out, data, peak),
        SampleFormat::U24 => write_buffer::<cpal::U24>(out, data, peak),
        SampleFormat::I32 => write_buffer::<i32>(out, data, peak),
        SampleFormat::U32 => write_buffer::<u32>(out, data, peak),
        SampleFormat::I64 => write_buffer::<i64>(out, data, peak),
        SampleFormat::U64 => write_buffer::<u64>(out, data, peak),
        SampleFormat::F32 => write_buffer::<f32>(out, data, peak),
        SampleFormat::F64 => write_buffer::<f64>(out, data, peak),
        other => Err(format!("unsupported sample format: {other}").into()),
    };
    r.map_err(|e| e.to_string())
}

/// 回环采集源:录一个输出设备。
pub struct LoopbackSource {
    name: String,
    /// 设备下标(`None` 默认设备)。
    index: Option<usize>,
    /// true 表示录制所有输出设备(忽略 index)。
    all: bool,
}

impl LoopbackSource {
    /// `selected`:指定下标则录该设备;为 `None` 用默认输出设备。
    pub fn single(selected: Option<usize>) -> Self {
        Self {
            name: "loopback".into(),
            index: selected,
            all: false,
        }
    }

    pub fn all_devices() -> Self {
        Self {
            name: "loopback-all".into(),
            index: None,
            all: true,
        }
    }
}

impl super::CaptureSource for LoopbackSource {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn sample_rate(&self) -> u32 {
        // 由具体设备决定;这里返回占位,实际以 open 时为准。
        48_000
    }

    fn channels(&self) -> u16 {
        2
    }

    fn open(&self, tx: mpsc::Sender<SampleBlock>, peak: Arc<AtomicU32>) -> Result<Stream, String> {
        let host = cpal::default_host();
        let devices: Result<Vec<Device>, String> = if self.all {
            host.output_devices()
                .map_err(|e| e.to_string())
                .map(|it| it.collect())
        } else {
            let list: Vec<Device> = host.output_devices().map_err(|e| e.to_string())?.collect();
            match self.index {
                Some(sel) => list
                    .into_iter()
                    .nth(sel)
                    .map(|d| vec![d])
                    .ok_or_else(|| "no such output device".into()),
                None => match host.default_output_device() {
                    Some(d) => Ok(vec![d]),
                    None => Err("no default output device".into()),
                },
            }
        };
        let devices = devices?;
        // 我们对首个设备建立流(多设备扩展见 pipeline 的多源聚合)。
        let device = devices
            .into_iter()
            .next()
            .ok_or_else(|| DEFAULT_DEVICE_ERR.to_string())?;
        let name = device_name(&device);
        let name_err = name.clone();
        let config = device.default_output_config().map_err(|e| e.to_string())?;
        let sample_rate = config.sample_rate();
        let channels = config.channels();
        let sample_format = config.sample_format();
        let stream_config: StreamConfig = config.config();

        let p = peak.clone();
        let stream = device
            .build_input_stream_raw(
                stream_config,
                sample_format,
                move |data: &Data, _: &cpal::InputCallbackInfo| {
                    let mut buf: Vec<f32> = Vec::new();
                    if let Err(e) = convert_any_format(&mut buf, data, sample_format, &p) {
                        crate::log::error(&format!("回环采样转换失败（{name}）：{e}"));
                        return;
                    }
                    let _ = tx.send(SampleBlock {
                        samples: buf,
                        channels,
                        sample_rate,
                    });
                },
                move |err| crate::log::error(&format!("回环音频流异常（{name_err}）：{err}")),
                None,
            )
            .map_err(|e| e.to_string())?;
        stream.play().map_err(|e| e.to_string())?;
        Ok(stream)
    }
}
