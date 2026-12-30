//! 多设备混音:把一次录制的各设备分轨混成单个文件。
//!
//! 同一会话内所有分轨格式相同(录制时一次选定),混音成品与源同格式,
//! 文件名固定为 `mix.{ext}`(纯 ASCII),与分轨落在同一会话目录里。
//! 混音只做“能直接听”的合并:统一到 48 kHz 立体声,等长对齐后相加限幅。
//! 各源时长以最长者为准,短的补零;声道少的补成立体声(单声道复制)。

use std::path::Path;

use super::config::OutputFormat;
use super::device::RecordResult;
use super::encode::create_encoder;
use super::resample::{OPUS_SAMPLE_RATE, resample_plane};

/// 混音目标声道数(立体声,兼容绝大多数播放器)。
const MIX_CHANNELS: usize = 2;

/// 单个 Opus 包允许的最大帧数(120 ms @ 48 kHz),解码缓冲按此开。
const MAX_OPUS_FRAME: usize = 5760;

/// 解码后的单轨:交织 f32 采样 + 原生声道数/采样率。
struct Track {
    samples: Vec<f32>,
    channels: usize,
    sample_rate: u32,
}

/// 把一次多设备录制的分轨混成单个文件,成功返回混音文件的录制结果。
///
/// 源不足两个(或能解码的不足两个)时返回 `Err`,调用方直接跳过混音、
/// 保留分轨即可,不视为失败。
pub fn mix_session(results: &[RecordResult], format: OutputFormat) -> Result<RecordResult, String> {
    if matches!(format, OutputFormat::Flac) {
        return Err("FLAC 暂不支持混音".into());
    }
    // 收集同会话的有效源文件(与界面历史同逻辑:优先 opus 路径)。
    let mut sources: Vec<(String, String)> = Vec::new();
    for r in results {
        let path = if !r.opus.is_empty() {
            r.opus.clone()
        } else {
            r.wav.clone()
        };
        if path.is_empty() || !Path::new(&path).is_file() {
            continue;
        }
        sources.push((r.name.clone(), path));
    }
    if sources.len() < 2 {
        return Err("可混音源不足两个,跳过混音".into());
    }

    // 逐个解码:单个源坏了只跳过它,不阻断其它源。
    let mut tracks: Vec<Track> = Vec::new();
    for (name, path) in &sources {
        match decode_audio_file(path) {
            Ok(t) => tracks.push(t),
            Err(e) => crate::log::warn(&format!("混音跳过无法解码的源 {name}（{path}）：{e}")),
        }
    }
    if tracks.len() < 2 {
        return Err("成功解码的源不足两个,跳过混音".into());
    }

    let mixed = mix_tracks(&tracks);
    // 成品与分轨同目录,固定名 `mix.{ext}`,天然归档在一起。
    let dir = Path::new(&sources[0].1)
        .parent()
        .ok_or("无法定位会话目录")?;
    let ext = match format {
        OutputFormat::Wav => "wav",
        OutputFormat::Opus => "opus",
        OutputFormat::Flac => return Err("FLAC 暂不支持混音".into()),
    };
    let out = dir.join(format!("mix.{ext}"));
    let out_str = out.to_string_lossy().into_owned();
    let mut enc = create_encoder(format, &out_str, MIX_CHANNELS as u16, OPUS_SAMPLE_RATE)?;
    enc.push(&mixed, MIX_CHANNELS as u16, OPUS_SAMPLE_RATE)?;
    enc.finish()?;

    let duration = mixed.len() as f64 / MIX_CHANNELS as f64 / OPUS_SAMPLE_RATE as f64;
    let audible_secs = results
        .iter()
        .map(|r| r.audible_secs)
        .fold(0.0_f64, f64::max);
    let mut result = RecordResult {
        name: "混音".into(),
        wav: String::new(),
        opus: String::new(),
        duration,
        audible_secs,
    };
    match format {
        OutputFormat::Wav => result.wav = out_str,
        OutputFormat::Opus => result.opus = out_str,
        OutputFormat::Flac => {}
    }
    Ok(result)
}

/// 按扩展名把音频文件解码为原始采样轨。
fn decode_audio_file(path: &str) -> Result<Track, String> {
    let lower = path.to_lowercase();
    if lower.ends_with(".wav") {
        let (channels, sample_rate, pcm) = super::encode::opus::read_wav_pcm(path)?;
        let samples = pcm.iter().map(|&s| f32::from(s) / 32768.0).collect();
        Ok(Track {
            samples,
            channels: channels as usize,
            sample_rate,
        })
    } else if lower.ends_with(".opus") {
        let (channels, _preskip, samples) = read_ogg_opus(path)?;
        Ok(Track {
            samples,
            channels: channels as usize,
            sample_rate: OPUS_SAMPLE_RATE,
        })
    } else {
        Err(format!("不支持混音的文件类型: {path}"))
    }
}

/// 把各轨统一到 48 kHz 立体声后等长相加,限幅到 [-1, 1]。
fn mix_tracks(tracks: &[Track]) -> Vec<f32> {
    // 先转统一形态,再按最长轨补零相加。
    let prepared: Vec<Vec<f32>> = tracks.iter().map(to_stereo_48k).collect();
    let max_len = prepared.iter().map(|s| s.len()).max().unwrap_or(0);
    let mut mixed = vec![0f32; max_len];
    for s in &prepared {
        for (i, &v) in s.iter().enumerate() {
            mixed[i] += v;
        }
    }
    // 多轨相加可能超界,硬限幅保证不削出杂音文件(响度优先,轻微压限可接受)。
    for s in mixed.iter_mut() {
        *s = s.clamp(-1.0, 1.0);
    }
    mixed
}

/// 单轨转 48 kHz 立体声交织:先按声道拆开重采样,再声道变换。
fn to_stereo_48k(track: &Track) -> Vec<f32> {
    let channels = track.channels.max(1);
    let frames = track.samples.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    // 目标帧数(四舍五入),源与目标同率时 resample_plane 会原样返回。
    let out_frames = ((frames as u64 * OPUS_SAMPLE_RATE as u64 + track.sample_rate as u64 / 2)
        / track.sample_rate.max(1) as u64) as usize;
    let ratio = track.sample_rate as f64 / OPUS_SAMPLE_RATE as f64;
    // 拆声道 → 逐声道重采样。
    let mut planes: Vec<Vec<f32>> = Vec::with_capacity(channels);
    for ch in 0..channels {
        let src: Vec<f32> = (0..frames)
            .map(|f| track.samples[f * channels + ch])
            .collect();
        planes.push(resample_plane(&src, ratio, out_frames));
    }
    // 声道变换:单声道复制成双声道,多余声道只取前两路。
    let left = &planes[0];
    let right: &[f32] = if channels >= 2 { &planes[1] } else { left };
    let mut out = Vec::with_capacity(out_frames * MIX_CHANNELS);
    for (&l, &r) in left.iter().zip(right.iter()) {
        out.push(l);
        out.push(r);
    }
    out
}

// ---------------------------------------------------------------------------
// Ogg-Opus 读取(与自家写入格式配对)
// ---------------------------------------------------------------------------

/// 从自家 `OggOpusEncoder` 写出的文件读回 (声道数, preskip, 48 kHz 交织 f32)。
///
/// 只认单流、包不跨页的文件(正是写入器的输出形态);preskip 段(编码延迟)
/// 会被丢弃,读回的是有效音频。
fn read_ogg_opus(path: &str) -> Result<(u16, u16, Vec<f32>), String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let packets = read_ogg_packets(&data)?;
    if packets.len() < 2 {
        return Err("Ogg 包太少,缺头".into());
    }
    // 首包 OpusHead:魔数(8)+版本(1)+声道(1)+preskip(2LE)+…。
    let head = &packets[0];
    if head.len() < 19 || &head[..8] != b"OpusHead" {
        return Err("缺 OpusHead".into());
    }
    let channels = head[9] as usize;
    if channels == 0 || channels > 2 {
        return Err(format!("不支持的声道数: {channels}"));
    }
    let preskip = u16::from_le_bytes([head[10], head[11]]);
    // 第 2 包是 OpusTags,音频包从第 3 包开始。
    let decoded = decode_opus_packets(&packets[2..], channels)?;
    // 丢掉编码延迟段,对齐有效音频起点。
    let drop_n = (preskip as usize * channels).min(decoded.len());
    Ok((channels as u16, preskip, decoded[drop_n..].to_vec()))
}

/// Ogg 页走查,把载荷按 lacing 表切回完整包(跨页续包直接报错,写入器不产生这种形态)。
fn read_ogg_packets(data: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut cur: Vec<u8> = Vec::new();
    let mut serial: Option<u32> = None;
    let mut pos = 0usize;
    while pos + 27 <= data.len() {
        if &data[pos..pos + 4] != b"OggS" {
            return Err(format!("页魔数错误(偏移 {pos})"));
        }
        if data[pos + 4] != 0 {
            return Err("不支持的 Ogg 版本".into());
        }
        let cur_serial = u32::from_le_bytes(
            data[pos + 14..pos + 18]
                .try_into()
                .map_err(|_| "页头截断".to_string())?,
        );
        match serial {
            None => serial = Some(cur_serial),
            Some(s) if s != cur_serial => return Err("多流 Ogg,暂不支持".into()),
            _ => {}
        }
        let nsegs = data[pos + 26] as usize;
        if pos + 27 + nsegs > data.len() {
            return Err("段表截断".into());
        }
        let segs = &data[pos + 27..pos + 27 + nsegs];
        let body_len: usize = segs.iter().map(|&s| s as usize).sum();
        let body = pos + 27 + nsegs;
        if body + body_len > data.len() {
            return Err("页载荷截断".into());
        }
        let mut off = body;
        for &s in segs {
            let s = s as usize;
            cur.extend_from_slice(&data[off..off + s]);
            off += s;
            // 段长不足 255 即包结束(含 0 长终止段)。
            if s < 255 {
                packets.push(std::mem::take(&mut cur));
            }
        }
        pos = off;
    }
    if pos != data.len() {
        return Err("文件尾有多余字节".into());
    }
    if !cur.is_empty() {
        return Err("最后一个包被截断".into());
    }
    if serial.is_none() {
        return Err("空 Ogg 流".into());
    }
    Ok(packets)
}

/// 用当前编码后端配套的解码器逐包解码,拼成交织 f32(48 kHz)。
#[cfg(feature = "backend-opus2")]
fn decode_opus_packets(packets: &[Vec<u8>], channels: usize) -> Result<Vec<f32>, String> {
    use opus2::{Channels, Decoder};

    let ch = if channels == 1 {
        Channels::Mono
    } else {
        Channels::Stereo
    };
    let mut dec = Decoder::new(OPUS_SAMPLE_RATE, ch).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut buf = vec![0f32; MAX_OPUS_FRAME * channels];
    for p in packets {
        if p.is_empty() {
            continue;
        }
        let n = dec
            .decode_float(p, &mut buf, false)
            .map_err(|e| e.to_string())?;
        out.extend_from_slice(&buf[..n * channels]);
    }
    Ok(out)
}

/// 用当前编码后端配套的解码器逐包解码,拼成交织 f32(48 kHz)。
#[cfg(feature = "backend-opus-rs")]
fn decode_opus_packets(packets: &[Vec<u8>], channels: usize) -> Result<Vec<f32>, String> {
    let mut dec =
        opus_rs::OpusDecoder::new(OPUS_SAMPLE_RATE as i32, channels).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    let mut buf = vec![0f32; MAX_OPUS_FRAME * channels];
    for (idx, p) in packets.iter().enumerate() {
        if p.is_empty() {
            continue;
        }
        let n = dec
            .decode(p, MAX_OPUS_FRAME, &mut buf)
            .map_err(|e| format!("packet {idx} (len {}, toc {:02x}): {e}", p.len(), p[0]))?;
        out.extend_from_slice(&buf[..n * channels]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::encode::wav::WavWriter;

    fn write_sine_wav(path: &Path, channels: u16, rate: u32, secs: f64, freq: f32) {
        let mut w = WavWriter::new(path.to_str().unwrap(), channels, rate).unwrap();
        let n = (rate as f64 * secs) as usize;
        for i in 0..n {
            let s = ((i as f32 * freq * 2.0 * std::f32::consts::PI / rate as f32).sin()
                * 0.4
                * 32767.0) as i16;
            for _ in 0..channels {
                w.push_i16(s).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    fn energy(samples: &[f32]) -> f32 {
        samples.iter().map(|&s| s * s).sum::<f32>() / samples.len().max(1) as f32
    }

    #[test]
    fn mix_two_wavs_different_rates() {
        let dir = std::env::temp_dir().join("ruvox_mix_test");
        std::fs::create_dir_all(&dir).unwrap();
        // 44.1 kHz 单声道 + 48 kHz 立体声:覆盖重采样与声道变换分支。
        let a = dir.join("a.wav");
        let b = dir.join("b.wav");
        write_sine_wav(&a, 1, 44100, 1.0, 440.0);
        write_sine_wav(&b, 2, 48000, 1.5, 660.0);

        let results = vec![
            RecordResult {
                name: "输出".into(),
                wav: a.to_string_lossy().into_owned(),
                opus: String::new(),
                duration: 1.0,
                audible_secs: 1.0,
            },
            RecordResult {
                name: "输入".into(),
                wav: b.to_string_lossy().into_owned(),
                opus: String::new(),
                duration: 1.5,
                audible_secs: 1.5,
            },
        ];
        let mixed = mix_session(&results, OutputFormat::Wav).expect("mix should succeed");
        assert_eq!(mixed.name, "混音");
        assert!(mixed.wav.ends_with("mix.wav"), "mixed path: {}", mixed.wav);

        // 读回验证:立体声 48 kHz、时长取最长者、有信号。
        let (ch, rate, pcm) = super::super::encode::opus::read_wav_pcm(&mixed.wav).unwrap();
        assert_eq!((ch, rate), (2, OPUS_SAMPLE_RATE));
        let secs = pcm.len() as f64 / 2.0 / OPUS_SAMPLE_RATE as f64;
        assert!(
            (secs - 1.5).abs() < 0.05,
            "mixed duration ~1.5s, got {secs}"
        );
        let f: Vec<f32> = pcm.iter().map(|&s| f32::from(s) / 32768.0).collect();
        assert!(energy(&f) > 0.01, "mixed must not be silent");
    }

    #[test]
    fn mix_needs_two_sources() {
        let one = vec![RecordResult {
            name: "输出".into(),
            wav: "dummy.wav".into(),
            opus: String::new(),
            duration: 1.0,
            audible_secs: 1.0,
        }];
        assert!(mix_session(&one, OutputFormat::Wav).is_err());
        assert!(mix_session(&[], OutputFormat::Wav).is_err());
    }

    /// 空录制(create 后直接 finish)的 Opus 必须是合法 Ogg(头 + EOS),
    /// 且能被自家 reader 解回 0 采样,不报错。
    #[test]
    fn empty_recording_still_valid_opus() {
        use crate::audio::encode::Encoder;
        use crate::audio::encode::opus::OggOpusEncoder;

        let dir = std::env::temp_dir().join("ruvox_mix_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("empty.opus");
        let ps = path.to_string_lossy().into_owned();
        let mut enc = OggOpusEncoder::create(&ps, 2).unwrap();
        enc.finish().unwrap();
        // 编码器持有 BufWriter,先 drop 落盘再读回。
        drop(enc);

        let data = std::fs::read(&ps).unwrap();
        assert!(data.starts_with(b"OggS"));
        let (ch, _, samples) = read_ogg_opus(&ps).unwrap();
        assert_eq!(ch, 2);
        assert!(samples.is_empty());
    }

    #[test]
    fn ogg_reader_roundtrip() {
        use crate::audio::encode::Encoder;
        use crate::audio::encode::opus::OggOpusEncoder;

        let dir = std::env::temp_dir().join("ruvox_mix_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rt.opus");
        let ps = path.to_string_lossy().into_owned();
        // 1 秒 440 Hz 正弦,立体声。
        let mut enc = OggOpusEncoder::create(&ps, 2).unwrap();
        let n = OPUS_SAMPLE_RATE as usize;
        let block: Vec<f32> = (0..n)
            .flat_map(|i| {
                let s = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / OPUS_SAMPLE_RATE as f32)
                    .sin()
                    * 0.5;
                [s, s]
            })
            .collect();
        enc.push(&block, 2, OPUS_SAMPLE_RATE).unwrap();
        enc.finish().unwrap();
        // 编码器持有 BufWriter,先 drop 落盘再读回。
        drop(enc);

        let (ch, _preskip, samples) = read_ogg_opus(&ps).expect("read back own opus");
        assert_eq!(ch, 2);
        // 丢 preskip 后时长约 1 秒(±10%)且有信号(有损,能量阈值放宽)。
        let secs = samples.len() as f64 / 2.0 / OPUS_SAMPLE_RATE as f64;
        assert!((secs - 1.0).abs() < 0.1, "decoded ~1s, got {secs}");
        assert!(energy(&samples) > 0.01, "decoded must not be silent");
    }

    #[test]
    fn mix_two_opus_files() {
        use crate::audio::encode::Encoder;
        use crate::audio::encode::opus::OggOpusEncoder;

        let dir = std::env::temp_dir().join("ruvox_mix_test");
        std::fs::create_dir_all(&dir).unwrap();
        let mut paths = Vec::new();
        for (i, freq) in [440.0f32, 660.0].iter().enumerate() {
            let p = dir.join(format!("m{i}.opus"));
            let ps = p.to_string_lossy().into_owned();
            let mut enc = OggOpusEncoder::create(&ps, 2).unwrap();
            let n = (OPUS_SAMPLE_RATE as f64 * 0.5) as usize;
            let block: Vec<f32> = (0..n)
                .flat_map(|k| {
                    let s = (k as f32 * freq * 2.0 * std::f32::consts::PI
                        / OPUS_SAMPLE_RATE as f32)
                        .sin()
                        * 0.4;
                    [s, s]
                })
                .collect();
            enc.push(&block, 2, OPUS_SAMPLE_RATE).unwrap();
            enc.finish().unwrap();
            paths.push(ps);
        }
        let results: Vec<RecordResult> = paths
            .iter()
            .enumerate()
            .map(|(i, p)| RecordResult {
                name: format!("src{i}"),
                wav: String::new(),
                opus: p.clone(),
                duration: 0.5,
                audible_secs: 0.5,
            })
            .collect();
        let mixed = mix_session(&results, OutputFormat::Opus).expect("opus mix should succeed");
        assert!(!mixed.opus.is_empty());
        let data = std::fs::read(&mixed.opus).unwrap();
        assert!(data.starts_with(b"OggS"), "mixed opus must be Ogg");
        // 混音成品本身可再解码(往返闭环)。
        let (ch, _, samples) = read_ogg_opus(&mixed.opus).unwrap();
        assert_eq!(ch, 2);
        assert!(energy(&samples) > 0.005, "mixed opus must not be silent");
    }
}
