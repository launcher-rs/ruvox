//! Opus 编码器后端抽象。
//!
//! 通过 Cargo feature 在编译期选定后端:
//!
//! - `backend-opus2`(默认):libopus C 实现,音质最佳,正确暴露 preskip。
//! - `backend-opus-rs`:纯 Rust 实现,编码更快、二进制更小,但无 preskip。
//!
//! 主程序与 Ogg-Opus 封装层只依赖 [`OpusEncoder`] trait,切换后端只需改 Cargo.toml。

/// 一次 Opus 编码帧的输入/输出。
///
/// `input` 为交织的 `f32` 采样(1 或 2 声道),`frame_size` 为**每声道**的采样数
/// (如 48 kHz / 20 ms 为 960)。`output` 缓冲由调用方复用,应不小于 4000 字节。
pub trait OpusEncoder {
    /// 创建编码器。`sample_rate` 与 `channels` 由音频源决定。
    fn new(sample_rate: i32, channels: usize) -> Result<Self, String>
    where
        Self: Sized;

    /// 编码一帧。返回写入 `output` 的字节数。
    fn encode_frame(
        &mut self,
        input: &[f32],
        frame_size: usize,
        output: &mut [u8],
    ) -> Result<usize, String>;

    /// 编码器的 lookahead 采样数,用于 Ogg-Opus 头的 `preskip` 字段。
    fn lookahead(&mut self) -> usize;
}

// ============================== backend-opus2 =================================

#[cfg(feature = "backend-opus2")]
pub struct Opus2Encoder {
    inner: opus2::Encoder,
    channels: usize,
}

#[cfg(feature = "backend-opus2")]
impl OpusEncoder for Opus2Encoder {
    fn new(sample_rate: i32, channels: usize) -> Result<Self, String> {
        let ch = if channels == 1 {
            opus2::Channels::Mono
        } else {
            opus2::Channels::Stereo
        };
        let inner = opus2::Encoder::new(sample_rate as u32, ch, opus2::Application::Audio)
            .map_err(|e| e.to_string())?;
        Ok(Self { inner, channels })
    }

    fn encode_frame(
        &mut self,
        input: &[f32],
        frame_size: usize,
        output: &mut [u8],
    ) -> Result<usize, String> {
        debug_assert_eq!(input.len(), frame_size * self.channels);
        let n = self
            .inner
            .encode_float(input, output)
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    fn lookahead(&mut self) -> usize {
        self.inner.get_lookahead().unwrap_or(0).max(0) as usize
    }
}

// ============================ backend-opus-rs =================================

#[cfg(feature = "backend-opus-rs")]
pub struct OpusRsEncoder {
    inner: opus_rs::OpusEncoder,
    channels: usize,
}

#[cfg(feature = "backend-opus-rs")]
impl OpusEncoder for OpusRsEncoder {
    fn new(sample_rate: i32, channels: usize) -> Result<Self, String> {
        let mut inner =
            opus_rs::OpusEncoder::new(sample_rate, channels, opus_rs::Application::Audio)
                .map_err(|e| e.to_string())?;
        inner.bitrate_bps = 64_000;
        inner.complexity = 10;
        Ok(Self { inner, channels })
    }

    fn encode_frame(
        &mut self,
        input: &[f32],
        frame_size: usize,
        output: &mut [u8],
    ) -> Result<usize, String> {
        debug_assert_eq!(input.len(), frame_size * self.channels);
        let n = self
            .inner
            .encode(input, frame_size, output)
            .map_err(|e| e.to_string())?;
        Ok(n)
    }

    fn lookahead(&mut self) -> usize {
        // opus-rs 不暴露 lookahead,preskip 记 0。
        0
    }
}

// ================================ 后端选择 =====================================

#[cfg(not(any(feature = "backend-opus2", feature = "backend-opus-rs")))]
compile_error!(
    "必须启用一个 Opus 编码器后端:feature backend-opus2(默认)或 backend-opus-rs"
);

#[cfg(all(feature = "backend-opus2", feature = "backend-opus-rs"))]
compile_error!("backend-opus2 与 backend-opus-rs 只能二选一");

/// 当前选中的编码器具体类型。
#[cfg(feature = "backend-opus2")]
pub type OpusEncoderImpl = Opus2Encoder;

#[cfg(feature = "backend-opus-rs")]
pub type OpusEncoderImpl = OpusRsEncoder;
