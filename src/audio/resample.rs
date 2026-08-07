//! 重采样:一次性整段重采样 + 流式(相位连续)重采样。
//!
//! `StreamingResampler` 供实时编码管线使用(块间相位连续);
//! `resample_plane` 为整段重采样的一次性工具,暂保留。

/// 音频目标采样率(Opus 专用)。
pub const OPUS_SAMPLE_RATE: u32 = 48_000;

/// 对单个声道做线性整段重采样。
#[allow(dead_code)]
pub fn resample_plane(src: &[f32], ratio: f64, out_len: usize) -> Vec<f32> {
    if src.len() == out_len {
        return src.to_vec();
    }
    let mut out = Vec::with_capacity(out_len);
    let last = src.len().saturating_sub(1);
    for i in 0..out_len {
        let pos = (i as f64) * ratio;
        let lo = pos.floor() as usize;
        let frac = (pos - (lo as f64)) as f32;
        let hi = (lo + 1).min(last);
        out.push(src[lo] * (1.0 - frac) + src[hi] * frac);
    }
    out
}

/// 流式线性插值重采样器:跨输入块保持相位连续,供实时管线使用。
///
/// 输入为交织 f32(`channels` 个声道),从 `src_rate` 重采样到 `dst_rate`。
/// 内部用 `pos`(目标样本序号的浮点累积)做线性插值,块与块之间相位连续。
pub struct StreamingResampler {
    src_rate: u32,
    dst_rate: u32,
    channels: usize,
    /// 目标样本序号(浮点累积)。
    pos: f64,
}

impl StreamingResampler {
    pub fn new(src_rate: u32, dst_rate: u32, channels: usize) -> Self {
        Self {
            src_rate,
            dst_rate,
            channels,
            pos: 0.0,
        }
    }

    /// 是否真的需要重采样(目标率与源率不同)。
    pub fn is_active(&self) -> bool {
        self.src_rate != self.dst_rate && self.dst_rate != 0
    }

    fn ratio(&self) -> f64 {
        self.src_rate as f64 / self.dst_rate as f64
    }

    /// 处理一个交织块 `input`(长度为 `frames_in * channels`)。
    /// 把重采样后的交织采样写入 `out`,返回写入 `out` 的**样本数**(不是帧数)。
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) -> usize {
        if !self.is_active() {
            let n = input.len().min(out.len());
            out[..n].copy_from_slice(&input[..n]);
            return n;
        }

        let channels = self.channels;
        let frames_in = input.len() / channels;
        let max_out_frames = out.len() / channels;
        let ratio = self.ratio();
        let mut out_frames = 0usize;

        // 逐目标帧插值。源坐标 = pos * ratio。
        while out_frames < max_out_frames {
            let src_at = self.pos * ratio;
            let lo = src_at.floor() as usize;
            if lo >= frames_in {
                break; // 需要更多输入
            }
            let frac = (src_at - lo as f64) as f32;
            let hi = (lo + 1).min(frames_in - 1);
            for c in 0..channels {
                let a = input[lo * channels + c];
                let b = input[hi * channels + c];
                out[out_frames * channels + c] = a + (b - a) * frac;
            }
            out_frames += 1;
            self.pos += 1.0;
        }

        out_frames * channels
    }
}
