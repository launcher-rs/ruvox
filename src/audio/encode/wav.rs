//! 16-bit PCM WAV 编码器。

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};

use super::Encoder;

/// 一个极简的 16 位 PCM WAV 写入器。
///
/// 数据通过 `BufWriter` 写入;`flush` 会把缓冲推到磁盘并修正 RIFF/data 大小字段,
/// 因此录音中途崩溃也会留下一个有效的 WAV 文件。
pub struct WavWriter {
    file: BufWriter<File>,
    channels: u16,
    sample_rate: u32,
    data_len: u32,
    initialized: bool,
}

impl WavWriter {
    pub fn new(
        path: &str,
        channels: u16,
        sample_rate: u32,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let file = BufWriter::new(File::create(path)?);
        Ok(Self {
            file,
            channels,
            sample_rate,
            data_len: 0,
            initialized: false,
        })
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    #[allow(dead_code)] // 供调用方查询/展示,当前内置 WAV 路径未直接读取
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// 已写入的采样数(单声道计)。
    #[allow(dead_code)]
    pub fn data_len(&self) -> u32 {
        self.data_len
    }

    fn ensure_header(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if self.initialized {
            return Ok(());
        }
        let bytes_per_sample = 2u16;
        let block_align = self.channels * bytes_per_sample;
        let byte_rate = self.sample_rate * u32::from(block_align);

        let mut header = Vec::with_capacity(44);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&0u32.to_le_bytes());
        header.extend_from_slice(b"WAVE");
        header.extend_from_slice(b"fmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&1u16.to_le_bytes()); // PCM
        header.extend_from_slice(&self.channels.to_le_bytes());
        header.extend_from_slice(&self.sample_rate.to_le_bytes());
        header.extend_from_slice(&byte_rate.to_le_bytes());
        header.extend_from_slice(&block_align.to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
        header.extend_from_slice(b"data");
        header.extend_from_slice(&0u32.to_le_bytes());

        self.file.write_all(&header)?;
        self.initialized = true;
        Ok(())
    }

    pub fn push_i16(&mut self, sample: i16) -> Result<(), Box<dyn std::error::Error>> {
        self.ensure_header()?;
        self.file.write_all(&sample.to_le_bytes())?;
        self.data_len = self.data_len.wrapping_add(1);
        Ok(())
    }

    pub fn finalize(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        // 静音/空录制时可能一个采样都没推过,此时也先补写文件头,
        // 保证落盘的永远是合法 WAV(仅 44 字节头),而非 0 字节损坏文件。
        self.ensure_header()?;
        self.flush()?;
        self.file.flush()?;
        Ok(())
    }

    /// Flush buffered audio to disk and update the RIFF/data size fields so the
    /// file is valid at any point in time (survives crashes / SIGKILL).
    pub fn flush(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.initialized {
            return Ok(());
        }
        self.file.flush()?;
        let bytes = self.data_len * 2;
        let riff_size = 36 + bytes;

        let inner = self.file.get_mut();
        inner.seek(SeekFrom::Start(4))?;
        inner.write_all(&riff_size.to_le_bytes())?;
        inner.seek(SeekFrom::Start(40))?;
        inner.write_all(&bytes.to_le_bytes())?;
        // Leave the underlying file cursor at the END of the data so the next
        // buffered chunk appends after it (otherwise it would overwrite the
        // header/data that is already on disk).
        inner.seek(SeekFrom::Start(44 + u64::from(bytes)))?;
        inner.flush()?;
        Ok(())
    }
}

impl Drop for WavWriter {
    fn drop(&mut self) {
        let _ = self.flush();
    }
}

/// WAV 编码器:`Encoder` trait 适配器。
pub struct WavEncoder {
    inner: WavWriter,
    path: String,
}

impl WavEncoder {
    pub fn create(path: &str, channels: u16, sample_rate: u32) -> Result<Self, String> {
        Ok(Self {
            inner: WavWriter::new(path, channels, sample_rate).map_err(|e| e.to_string())?,
            path: path.to_string(),
        })
    }
}

impl Encoder for WavEncoder {
    fn path(&self) -> &str {
        &self.path
    }

    fn push(&mut self, samples: &[f32], channels: u16, _sample_rate: u32) -> Result<(), String> {
        debug_assert_eq!(channels, self.inner.channels());
        let mut block = vec![0i16; samples.len()];
        for (i, &s) in samples.iter().enumerate() {
            block[i] = (s.clamp(-1.0, 1.0) * 32767.0) as i16;
        }
        for &s in &block {
            self.inner.push_i16(s).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        self.inner.finalize().map_err(|e| e.to_string())
    }
}
