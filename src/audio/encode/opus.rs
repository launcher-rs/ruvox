//! 流式 Ogg-Opus 编码器。
//!
//! 输入交织 f32 采样(任意采样率),内部重采样到 48 kHz,逐帧编码为 Ogg-Opus。
//! 编码后端由 [`codec`] 的 Cargo feature 决定(opus2 / opus-rs)。
//!
//! 实时管线按块调用 [`Encoder::push`],编码器内部用
//! `audio::resample::StreamingResampler` 保持块间重采样相位连续;
//! 单次转录则一次性喂完整段亦可。

use std::fs::File;
use std::io::{BufWriter, Write};

use super::Encoder;
use super::codec::{OpusEncoder as _, OpusEncoderImpl};
use crate::audio::resample::{OPUS_SAMPLE_RATE, StreamingResampler};

const OPUS_FRAME: usize = 960; // 48 kHz 下 20 ms 的采样数
const OGG_PAGE_THRESHOLD: usize = 4096;

/// 流式 Ogg-Opus 编码器。
pub struct OggOpusEncoder {
    file: BufWriter<File>,
    path: String,
    channels: usize,
    preskip: u16,
    serial: u32,
    seq: u32,
    enc: OpusEncoderImpl,
    packets: Vec<Vec<u8>>,
    page_bytes: usize,
    /// 已编码的 48k 采样总数(每帧加 OPUS_FRAME)。
    fed: u64,
    /// 尚未凑满一帧的残留采样(交织,48k)。
    pending: Vec<f32>,
    /// 流式重采样器(按块喂入时保持相位连续);`(源采样率, 重采样器)`。
    resampler: Option<(u32, StreamingResampler)>,
    finished: bool,
}

/// 极简 Ogg 页写入器。
fn ogg_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut r = (i as u32) << 24;
        for _ in 0..8 {
            r = if r & 0x8000_0000 != 0 {
                (r << 1) ^ 0x04c1_1db7
            } else {
                r << 1
            };
        }
        *slot = r;
    }
    table
}

fn ogg_crc(table: &[u32; 256], data: &[u8], mut crc: u32) -> u32 {
    for &b in data {
        crc = (crc << 8) ^ table[(((crc >> 24) & 0xff) as usize) ^ (b as usize)];
    }
    crc
}

/// 单个完整数据包的 lacing 分段(这里不做跨页续传)。
fn ogg_lace_single(p: &[u8]) -> Vec<u8> {
    let mut segs = Vec::new();
    let mut remaining = p.len();
    loop {
        if remaining == 0 {
            segs.push(0);
            break;
        }
        let take = remaining.min(255);
        segs.push(take as u8);
        remaining -= take;
        if take < 255 {
            break;
        }
        if remaining == 0 {
            segs.push(0);
            break;
        }
    }
    segs
}

/// 由完整的数据包组装一个 Ogg 页,生成正确的 lacing 表。
fn ogg_page_packets(
    header_type: u8,
    granule: u64,
    serial: u32,
    seq: u32,
    packets: &[Vec<u8>],
) -> Vec<u8> {
    let mut segs: Vec<u8> = Vec::new();
    let mut data_len = 0usize;
    for p in packets {
        segs.extend_from_slice(&ogg_lace_single(p));
        data_len += p.len();
    }
    let mut payload = Vec::with_capacity(data_len);
    for p in packets {
        payload.extend_from_slice(p);
    }

    // 单页 lacing 段表最多 255 字节,调用方 write_page 已按此上限切分。
    debug_assert!(segs.len() <= 255, "单页 Ogg 段表超过 255");
    let mut page = Vec::with_capacity(27 + segs.len() + data_len);
    page.extend_from_slice(b"OggS");
    page.push(0); // version
    page.push(header_type);
    page.extend_from_slice(&granule.to_le_bytes());
    page.extend_from_slice(&serial.to_le_bytes());
    page.extend_from_slice(&seq.to_le_bytes());
    page.extend_from_slice(&[0u8; 4]); // checksum placeholder
    page.push(segs.len() as u8);
    page.extend_from_slice(&segs);
    page.extend_from_slice(&payload);

    let table = ogg_crc_table();
    let crc = ogg_crc(&table, &page, 0);
    page[22..26].copy_from_slice(&crc.to_le_bytes());
    page
}

fn opus_head(channels: u8, preskip: u16) -> Vec<u8> {
    let mut h = Vec::with_capacity(19);
    h.extend_from_slice(b"OpusHead");
    h.push(1); // 版本
    h.push(channels);
    h.extend_from_slice(&preskip.to_le_bytes()); // pre-skip（编码器前视采样）
    h.extend_from_slice(&OPUS_SAMPLE_RATE.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // 输出增益
    h.push(0); // 映射家族（0 = 单声道/立体声）
    h
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"ruvox";
    let mut t = Vec::with_capacity(8 + 4 + vendor.len() + 4);
    t.extend_from_slice(b"OpusTags");
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor);
    t.extend_from_slice(&0u32.to_le_bytes()); // 无用户注释
    t
}

impl OggOpusEncoder {
    pub fn create(path: &str, channels: u16) -> Result<Self, String> {
        let channels = channels as usize;
        let mut enc =
            OpusEncoderImpl::new(OPUS_SAMPLE_RATE as i32, channels).map_err(|e| e.to_string())?;
        let preskip = enc.lookahead().min(u16::MAX as usize) as u16;

        let file = BufWriter::new(File::create(path).map_err(|e| e.to_string())?);
        let mut this = Self {
            file,
            path: path.to_string(),
            channels,
            preskip,
            serial: 0x5275_7374u32, // "Rust"
            seq: 0,
            enc,
            packets: Vec::new(),
            page_bytes: 0,
            fed: 0,
            pending: Vec::new(),
            resampler: None,
            finished: false,
        };
        this.write_headers()?;
        Ok(this)
    }

    fn write_headers(&mut self) -> Result<(), String> {
        let ch = self.channels as u8;
        let head = ogg_page_packets(
            0x02,
            0,
            self.serial,
            self.seq,
            &[opus_head(ch, self.preskip)],
        );
        self.file.write_all(&head).map_err(|e| e.to_string())?;
        self.seq += 1;
        let tags = ogg_page_packets(0x00, 0, self.serial, self.seq, &[opus_tags()]);
        self.file.write_all(&tags).map_err(|e| e.to_string())?;
        self.seq += 1;
        Ok(())
    }

    /// 把交织采样重采样到 48k。块间相位用 `StreamingResampler` 保持连续,
    /// 故实时管线按块喂入也安全;若源采样率变化(罕见)则重建重采样器。
    fn resample_to_48k(&mut self, samples: &[f32], sample_rate: u32) -> Vec<f32> {
        if sample_rate == OPUS_SAMPLE_RATE {
            return samples.to_vec();
        }
        let need_new = match &self.resampler {
            Some((sr, _)) => *sr != sample_rate,
            None => true,
        };
        if need_new {
            self.resampler = Some((
                sample_rate,
                StreamingResampler::new(sample_rate, OPUS_SAMPLE_RATE, self.channels),
            ));
        }
        let (_, r) = self.resampler.as_mut().expect("resampler set above");
        let mut out = vec![0f32; samples.len() + 128];
        let n = r.process(samples, &mut out);
        out.truncate(n);
        out
    }

    /// 把一帧(恰好 OPUS_FRAME*channels 个交织样本)编码并缓存。
    fn encode_frame(&mut self, block: &[f32]) -> Result<(), String> {
        let mut out = vec![0u8; 4096];
        let n = self
            .enc
            .encode_frame(block, OPUS_FRAME, &mut out)
            .map_err(|e| e.to_string())?;
        self.packets.push(out[..n].to_vec());
        self.page_bytes += n;
        self.fed += OPUS_FRAME as u64;
        Ok(())
    }

    /// 若已积累的数据超过阈值,写一页(非 EOS)。
    fn flush_if_full(&mut self) -> Result<(), String> {
        if self.page_bytes >= OGG_PAGE_THRESHOLD {
            self.write_page(0x00)
        } else {
            Ok(())
        }
    }

    /// 把缓存的数据包拆成若干页写出,保证每页 lacing 段表不超过 255 字节。
    ///
    /// 静音时 opus-rs 的 DTX 只输出 1 字节包,若按字节阈值(4096)攒页,
    /// 一页会有 4096 个段,段表长度截断成 u8 后文件损坏、无法解码与混音。
    fn write_page(&mut self, header_type: u8) -> Result<(), String> {
        let total_granule = self.fed.saturating_sub(u64::from(self.preskip));
        let mut start = 0;
        while start < self.packets.len() {
            let mut segs_len = 0usize;
            let mut end = start;
            while end < self.packets.len() {
                let need = ogg_lace_single(&self.packets[end]).len();
                if segs_len + need > 255 {
                    break;
                }
                segs_len += need;
                end += 1;
            }
            let is_last = end == self.packets.len();
            // 只有最后一页携带 EOS 标志与总 granule,中间页按普通数据页写。
            let flags = if is_last { header_type } else { 0x00 };
            let granule = if is_last { total_granule } else { 0 };
            let page = ogg_page_packets(
                flags,
                granule,
                self.serial,
                self.seq,
                &self.packets[start..end],
            );
            self.file.write_all(&page).map_err(|e| e.to_string())?;
            self.seq += 1;
            start = end;
        }
        self.packets.clear();
        self.page_bytes = 0;
        Ok(())
    }
}

impl Encoder for OggOpusEncoder {
    fn path(&self) -> &str {
        &self.path
    }

    fn push(&mut self, samples: &[f32], channels: u16, sample_rate: u32) -> Result<(), String> {
        if self.finished {
            return Err("encoder already finished".into());
        }
        debug_assert_eq!(channels as usize, self.channels);
        let interleaved = self.resample_to_48k(samples, sample_rate);
        self.pending.extend_from_slice(&interleaved);
        let frame = OPUS_FRAME * self.channels;
        while self.pending.len() >= frame {
            let block: Vec<f32> = self.pending.drain(..frame).collect();
            self.encode_frame(&block)?;
            self.flush_if_full()?;
        }
        Ok(())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let frame = OPUS_FRAME * self.channels;
        if !self.pending.is_empty() {
            let mut block = vec![0.0f32; frame];
            let n = self.pending.len().min(frame);
            block[..n].copy_from_slice(&self.pending[..n]);
            self.pending.clear();
            self.encode_frame(&block)?;
            self.flush_if_full()?;
        }
        self.write_page(0x04)
    }
}

/// 读取 16 位 PCM WAV 文件为交织采样数据。
#[allow(dead_code)] // 供 transcode_wav_to_opus / 混音使用(批量转码工具,暂未接入 UI)
pub(crate) fn read_wav_pcm(path: &str) -> Result<(u16, u32, Vec<i16>), String> {
    let buf = std::fs::read(path).map_err(|e| e.to_string())?;
    if buf.len() < 44 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".into());
    }
    let channels = u16::from_le_bytes([buf[22], buf[23]]);
    let sample_rate = u32::from_le_bytes([buf[24], buf[25], buf[26], buf[27]]);
    let bits = u16::from_le_bytes([buf[34], buf[35]]);
    if bits != 16 {
        return Err(format!("unsupported bit depth: {bits}"));
    }

    let mut pos = 12usize;
    let mut data = None;
    while pos + 8 <= buf.len() {
        let chunk_len =
            u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        if &buf[pos..pos + 4] == b"data" {
            data = Some((pos + 8, chunk_len));
            break;
        }
        pos += 8 + chunk_len + (chunk_len & 1);
    }
    let (off, len) = data.ok_or("missing data chunk")?;
    let end = (off + len).min(buf.len());
    let mut samples = Vec::with_capacity((end - off) / 2);
    let mut i = off;
    while i + 2 <= end {
        samples.push(i16::from_le_bytes([buf[i], buf[i + 1]]));
        i += 2;
    }
    Ok((channels, sample_rate, samples))
}

/// 把 16 位 PCM WAV 转成 Ogg-Opus 文件,eopus 伴随 `.opus` 同目录输出。
/// 原 WAV 保持不变。返回 opus 路径。
#[allow(dead_code)] // 批量转码工具,暂未接入 UI;由测试覆盖
pub fn transcode_wav_to_opus(wav_path: &str) -> Result<String, String> {
    let (channels, sample_rate, samples) = read_wav_pcm(wav_path)?;
    let interleaved: Vec<f32> = samples.iter().map(|&s| f32::from(s) / 32768.0).collect();
    let opus_path = std::path::Path::new(wav_path)
        .with_extension("opus")
        .to_string_lossy()
        .into_owned();
    let mut enc = OggOpusEncoder::create(&opus_path, channels)?;
    enc.push(&interleaved, channels, sample_rate)?;
    enc.finish()?;
    Ok(opus_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::encode::wav::WavWriter;

    fn make_wav(path: &str, channels: u16, rate: u32, seconds: f64) {
        let mut w = WavWriter::new(path, channels, rate).unwrap();
        let n = (rate as f64 * seconds) as usize;
        for i in 0..n {
            let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / rate as f32).sin()
                * 0.5
                * 32767.0) as i16;
            for _ in 0..channels {
                w.push_i16(s).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    /// 无声设备(如全设备录制时电脑本身没声音)一个采样都推不进来,
    /// finalize 也必须落出合法 WAV(仅 44 字节头),而不是 0 字节损坏文件。
    #[test]
    fn empty_recording_still_valid_wav() {
        let dir = std::env::temp_dir().join("ruvox_test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("empty.wav");
        let ps = wav.to_str().unwrap();
        let mut w = WavWriter::new(ps, 2, 48000).unwrap();
        w.finalize().unwrap();
        drop(w);

        let data = std::fs::read(ps).unwrap();
        assert!(
            data.len() >= 44,
            "header must exist, got {} bytes",
            data.len()
        );
        assert_eq!(&data[0..4], b"RIFF");
        assert_eq!(&data[8..12], b"WAVE");
        // 头能被自家解析器正常读回(0 采样,不报错)。
        let (ch, rate, pcm) = read_wav_pcm(ps).unwrap();
        assert_eq!((ch, rate), (2, 48000));
        assert!(pcm.is_empty());
    }

    #[test]
    fn converts_48000_stereo_to_valid_ogg() {
        let dir = std::env::temp_dir().join("ruvox_test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("t48.wav");
        make_wav(wav.to_str().unwrap(), 2, 48000, 1.0);

        let opus = transcode_wav_to_opus(wav.to_str().unwrap()).unwrap();
        let data = std::fs::read(&opus).unwrap();

        assert!(data.starts_with(b"OggS"), "starts with OggS");
        assert!(find(&data, b"OpusHead"), "has OpusHead");
        assert!(find(&data, b"OpusTags"), "has OpusTags");
        assert!(data.len() > 27 * 3, "audio pages present");
    }

    #[test]
    fn opus_roundtrip() {
        use crate::audio::encode::codec::{OpusEncoder as _, OpusEncoderImpl};
        let mut enc = OpusEncoderImpl::new(OPUS_SAMPLE_RATE as i32, 2).unwrap();
        let frame = OPUS_FRAME;
        let mut input = Vec::with_capacity(frame * 2);
        for i in 0..frame {
            let s = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / OPUS_SAMPLE_RATE as f32).sin()
                * 0.5;
            input.push(s);
            input.push(s);
        }
        let mut pkt = vec![0u8; 4096];
        let n = enc.encode_frame(&input, frame, &mut pkt).unwrap();
        assert!(n > 1, "encoded packet should be >1 byte");
        let max = decode_max(&pkt[..n]);
        assert!(max > 100, "roundtrip not silent, max={max}");
        eprintln!("packet {} bytes", n);
    }

    #[test]
    fn resamples_44100_to_48000() {
        let dir = std::env::temp_dir().join("ruvox_test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("t44.wav");
        make_wav(wav.to_str().unwrap(), 2, 44100, 0.5);

        let opus = transcode_wav_to_opus(wav.to_str().unwrap()).unwrap();
        let data = std::fs::read(&opus).unwrap();
        assert!(find(&data, b"OpusHead"));
        // OpusHead input-sample-rate field (bytes 12..16 of the head packet)
        let off = locate(&data, b"OpusHead").unwrap();
        let rate = u32::from_le_bytes([
            data[off + 12],
            data[off + 13],
            data[off + 14],
            data[off + 15],
        ]);
        assert_eq!(rate, OPUS_SAMPLE_RATE, "head reports 48 kHz after resample");
    }

    /// 长时间静音会产生大量 1 字节 DTX 包,分页必须保证 Ogg 结构始终合法。
    #[test]
    fn long_silence_keeps_valid_ogg_pages() {
        let dir = std::env::temp_dir().join("ruvox_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("long_silence.opus");
        let path_str = path.to_str().unwrap();
        let mut enc = OggOpusEncoder::create(path_str, 2).unwrap();
        let silent = vec![0.0f32; OPUS_FRAME * 2 * 5000];
        enc.push(&silent, 2, OPUS_SAMPLE_RATE).unwrap();
        enc.finish().unwrap();

        let data = std::fs::read(&path).unwrap();
        let mut pos = 0usize;
        let mut pages = 0usize;
        while pos + 27 <= data.len() {
            assert_eq!(&data[pos..pos + 4], b"OggS", "页魔数错误(偏移 {pos})");
            let nsegs = data[pos + 26] as usize;
            assert!(nsegs <= 255, "段表超长");
            let body: usize = data[pos + 27..pos + 27 + nsegs]
                .iter()
                .map(|&s| s as usize)
                .sum();
            pos += 27 + nsegs + body;
            pages += 1;
        }
        assert_eq!(pos, data.len(), "存在残缺页");
        assert!(pages > 3, "静音应分成多页：{pages}");
        let _ = std::fs::remove_file(&path);
    }

    /// 用与当前编码后端匹配的解码器解码一个包,返回采样绝对值的峰值。
    fn decode_max(pkt: &[u8]) -> i16 {
        #[cfg(feature = "backend-opus2")]
        {
            let mut out = vec![0i16; OPUS_FRAME * 2];
            let mut dec = opus2::Decoder::new(OPUS_SAMPLE_RATE, opus2::Channels::Stereo).unwrap();
            let got = dec.decode(pkt, &mut out, false).unwrap();
            out[..got * 2].iter().fold(0i16, |m, &v| m.max(v.abs()))
        }
        #[cfg(feature = "backend-opus-rs")]
        {
            let mut dec = opus_rs::OpusDecoder::new(OPUS_SAMPLE_RATE as i32, 2).unwrap();
            let mut fbuf = vec![0f32; OPUS_FRAME * 2];
            let got = dec.decode(pkt, OPUS_FRAME, &mut fbuf).unwrap();
            fbuf[..got * 2]
                .iter()
                .fold(0f32, |m, &v| m.max(v.abs()))
                .mul_add(32767.0, 0.0) as i16
        }
    }

    fn find(hay: &[u8], needle: &[u8]) -> bool {
        locate(hay, needle).is_some()
    }
    fn locate(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }
}
