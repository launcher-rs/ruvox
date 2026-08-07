use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Data, Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
};
use opus2::{Application, Channels, Encoder};
use windows_sys::core::BOOL;
use windows_sys::Win32::System::Console::{
    SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
    CTRL_SHUTDOWN_EVENT,
};

/// How often recorded data is flushed to disk (and the WAV header updated)
/// so that an interrupted process still leaves a playable file.
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

/// A minimal 16-bit PCM WAV writer.
///
/// The data is written through a `BufWriter`; [`flush`](Self::flush) pushes it
/// to disk and patches the RIFF/data sizes, so a crash mid-recording leaves a
/// valid WAV.
pub struct WavWriter {
    file: BufWriter<File>,
    channels: u16,
    sample_rate: u32,
    data_len: u32,
    initialized: bool,
}

impl WavWriter {
    fn new(path: &str, channels: u16, sample_rate: u32) -> Result<Self, Box<dyn std::error::Error>> {
        let file = BufWriter::new(File::create(path)?);
        Ok(Self {
            file,
            channels,
            sample_rate,
            data_len: 0,
            initialized: false,
        })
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

    fn push_i16(&mut self, sample: i16) -> Result<(), Box<dyn std::error::Error>> {
        self.ensure_header()?;
        self.file.write_all(&sample.to_le_bytes())?;
        self.data_len = self.data_len.wrapping_add(1);
        Ok(())
    }

    fn finalize(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        self.flush()?;
        self.file.flush()?;
        Ok(())
    }

    /// Flush buffered audio to disk and update the RIFF/data size fields so the
    /// file is valid at any point in time (survives crashes / SIGKILL).
    fn flush(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.initialized {
            return Ok(());
        }
        self.file.flush()?;
        let bytes = self.data_len as u32 * 2;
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

/// Writes any sample format to i16, and computes peak amplitude for the meter.
fn write_buffer<T>(wav: &mut WavWriter, data: &Data, peak: &AtomicU32) -> Result<(), Box<dyn std::error::Error>>
where
    T: SizedSample,
    i16: FromSample<T>,
{
    let samples = data
        .as_slice::<T>()
        .ok_or("unexpected sample format")?;
    let mut max: u32 = 0;
    for &s in samples {
        let v = s.to_sample::<i16>();
        let mag = u32::from(v.unsigned_abs());
        if mag > max {
            max = mag;
        }
        wav.push_i16(v)?;
    }
    peak.fetch_max(max / 327, Ordering::Relaxed);
    Ok(())
}

fn write_any_format(
    wav: &mut WavWriter,
    data: &Data,
    format: SampleFormat,
    peak: &AtomicU32,
) -> Result<(), Box<dyn std::error::Error>> {
    match format {
        SampleFormat::I8 => write_buffer::<i8>(wav, data, peak),
        SampleFormat::U8 => write_buffer::<u8>(wav, data, peak),
        SampleFormat::I16 => write_buffer::<i16>(wav, data, peak),
        SampleFormat::U16 => write_buffer::<u16>(wav, data, peak),
        SampleFormat::I24 => write_buffer::<cpal::I24>(wav, data, peak),
        SampleFormat::U24 => write_buffer::<cpal::U24>(wav, data, peak),
        SampleFormat::I32 => write_buffer::<i32>(wav, data, peak),
        SampleFormat::U32 => write_buffer::<u32>(wav, data, peak),
        SampleFormat::I64 => write_buffer::<i64>(wav, data, peak),
        SampleFormat::U64 => write_buffer::<u64>(wav, data, peak),
        SampleFormat::F32 => write_buffer::<f32>(wav, data, peak),
        SampleFormat::F64 => write_buffer::<f64>(wav, data, peak),
        other => Err(format!("unsupported sample format: {other}").into()),
    }
}

fn device_name(device: &Device) -> String {
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".into())
}

pub struct DeviceInfo {
    pub name: String,
}

pub struct RecordResult {
    pub name: String,
    pub wav: String,
    pub opus: String,
    pub duration: f64,
}

pub fn list_output_devices() -> Result<Vec<DeviceInfo>, String> {
    let host = cpal::default_host();
    let mut out = Vec::new();
    for device in host.output_devices().map_err(|e| e.to_string())? {
        out.push(DeviceInfo {
            name: device_name(&device),
        });
    }
    Ok(out)
}

/// Absolute path of the default recordings folder, creating it on demand.
///
/// Uses a `recordings` subdirectory of the current directory so recordings
/// never land in an unexpected root, and reports the full path for the UI.
pub fn recordings_dir() -> Result<String, String> {
    let dir = std::env::current_dir()
        .map_err(|e| e.to_string())?
        .join("recordings");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}

/// A recording session on a single device: its stream plus the WAV writer it feeds.
struct Session {
    #[allow(dead_code)] // kept alive for the duration of recording
    stream: Stream,
    name: String,
    writer: Arc<Mutex<WavWriter>>,
    channels: u16,
    sample_rate: u32,
    path: String,
}

fn open_session(device: &Device, output: &str, peak: Arc<AtomicU32>) -> Result<Session, Box<dyn std::error::Error>> {
    let name = device_name(device);
    let name_err = name.clone();
    let config = device.default_output_config()?;
    let sample_rate = config.sample_rate();
    let channels = config.channels();
    let sample_format = config.sample_format();
    let stream_config: StreamConfig = config.config();
    let writer = Arc::new(Mutex::new(WavWriter::new(output, channels, sample_rate)?));

    let w = writer.clone();
    let p = peak.clone();
    let stream = device.build_input_stream_raw(
        stream_config,
        sample_format,
        move |data: &Data, _: &cpal::InputCallbackInfo| {
            let mut wav = match w.lock() {
                Ok(w) => w,
                Err(_) => return,
            };
            if let Err(e) = write_any_format(&mut wav, data, sample_format, &p) {
                eprintln!("write error: {e}");
            }
        },
        move |err| eprintln!("stream error ({name_err}): {err}"),
        None,
    )?;
    stream.play()?;

    Ok(Session {
        stream,
        name,
        writer,
        channels,
        sample_rate,
        path: output.to_string(),
    })
}

/// Estimate a sensible output filename given the default name and a device index.
fn output_for(output: &str, index: usize) -> String {
    let p = std::path::Path::new(output);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("wav");
    match p.parent() {
        Some(dir) => format!("{}\\{}-{}.{}", dir.display(), stem, index, ext),
        None => format!("{}-{}.{}", stem, index, ext),
    }
}

/// Shared handle to an in-progress recording, safe to use across threads.
pub struct RecordingState {
    pub peak: Arc<AtomicU32>,
    pub started: Instant,
    stop: Arc<AtomicBool>,
    sessions: Arc<Mutex<Option<Vec<Session>>>>,
    flush_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl RecordingState {
    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// Read the accumulated peak and reset it, so the meter fluctuates like the
    /// CLI's level bar instead of staying stuck at the highest value.
    pub fn take_peak_percent(&self) -> u32 {
        self.peak.swap(0, Ordering::Relaxed)
    }
}

pub fn start_recording(
    all: bool,
    selected: Option<usize>,
    output_base: &str,
) -> Result<Arc<RecordingState>, String> {
    let host = cpal::default_host();
    let devices: Vec<Device> = if all {
        host.output_devices().map_err(|e| e.to_string())?.collect()
    } else {
        let list: Vec<Device> = host.output_devices().map_err(|e| e.to_string())?.collect();
        match selected {
            Some(sel) => list.into_iter().nth(sel).into_iter().collect(),
            None => host.default_output_device().into_iter().collect(),
        }
    };
    if devices.is_empty() {
        return Err("no output device available".into());
    }

    let peak = Arc::new(AtomicU32::new(0));
    let mut sessions = Vec::new();
    for (i, device) in devices.iter().enumerate() {
        let path = if all { output_for(output_base, i) } else { output_base.to_string() };
        match open_session(device, &path, peak.clone()) {
            Ok(s) => {
                register_writer(s.writer.clone());
                sessions.push(s);
            }
            Err(e) => eprintln!("[{i}] {path}: skipped ({e})"),
        }
    }
    if sessions.is_empty() {
        return Err("could not open any loopback stream".into());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let sessions_shared = Arc::new(Mutex::new(Some(sessions)));
    let (s1, s2) = (Arc::clone(&sessions_shared), Arc::clone(&stop));
    let flush_thread = std::thread::spawn(move || {
        let mut last = Instant::now();
        while !s2.load(Ordering::Relaxed) {
            if last.elapsed() >= FLUSH_INTERVAL {
                let guard = match s1.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                if let Some(ss) = guard.as_ref() {
                    flush_sessions(ss);
                }
                last = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let guard = match s1.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if let Some(ss) = guard.as_ref() {
            flush_sessions(ss);
        }
    });

    Ok(Arc::new(RecordingState {
        peak,
        started: Instant::now(),
        stop,
        sessions: sessions_shared,
        flush_thread: Mutex::new(Some(flush_thread)),
    }))
}

/// Stop the recording, join the flusher, finalize every WAV and return the results.
pub fn stop_and_finalize(app: &RecordingState) -> Vec<RecordResult> {
    app.stop.store(true, Ordering::Relaxed);
    if let Ok(mut ft) = app.flush_thread.lock() {
        if let Some(t) = ft.take() {
            let _ = t.join();
        }
    }
    let mut guard = match app.sessions.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let sessions = guard.take().unwrap_or_default();
    sessions
        .into_iter()
        .map(|s| {
            let duration = {
                let mut w = match s.writer.lock() {
                    Ok(w) => w,
                    Err(p) => p.into_inner(),
                };
                let _ = w.finalize();
                w.data_len as f64 / (s.sample_rate as f64 * s.channels as f64)
            };
            let opus = wav_to_opus(&s.path).unwrap_or_default();
            RecordResult {
                name: s.name,
                wav: s.path.clone(),
                opus,
                duration,
            }
        })
        .collect()
}

fn flush_sessions(sessions: &[Session]) {
    for s in sessions {
        if let Ok(mut w) = s.writer.lock() {
            let _ = w.flush();
        }
    }
}

// --- Console control handler: flush everything on Ctrl+C / window close -----

static GLOBAL_WRITERS: Mutex<Vec<Arc<Mutex<WavWriter>>>> = Mutex::new(Vec::new());

unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> BOOL {
    if let Ok(writers) = GLOBAL_WRITERS.lock() {
        for w in writers.iter() {
            if let Ok(mut wav) = w.lock() {
                let _ = wav.flush();
            }
        }
    }
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
        | CTRL_SHUTDOWN_EVENT => 1,
        _ => 0,
    }
}

fn register_writer(writer: Arc<Mutex<WavWriter>>) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    });
    if let Ok(mut writers) = GLOBAL_WRITERS.lock() {
        writers.push(writer);
    }
}

// ============================ WAV -> OPUS ====================================

const OPUS_SAMPLE_RATE: u32 = 48_000; // Opus decodes at 48 kHz regardless of input
const OPUS_FRAME: usize = 960; // 20 ms at 48 kHz
const OGG_PAGE_THRESHOLD: usize = 4096;

/// Reads a 16-bit PCM WAV file into interleaved samples.
fn read_wav_pcm(path: &str) -> Result<(u16, u32, Vec<i16>), String> {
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

    // Locate the "data" chunk.
    let mut pos = 12usize;
    let mut data = None;
    while pos + 8 <= buf.len() {
        let chunk_len = u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]])
            as usize;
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

/// Convert `i16` interleaved samples to `f32` amplitude (interleaved).
fn to_f32(samples: &[i16]) -> Vec<f32> {
    samples.iter().map(|&s| f32::from(s) / 32768.0).collect()
}

/// Downmix and resample per-channel to the Opus sample rate (48 kHz).
fn preprocess(
    interleaved: &[f32],
    channels: u16,
    src_rate: u32,
) -> Result<(usize, Vec<f32>), String> {
    let nch = if channels >= 2 { 2 } else { 1 };
    let total = interleaved.len() / channels as usize;
    if total == 0 {
        return Ok((nch, Vec::new()));
    }

    // De-interleave, keeping the first `nch` channels (mono/stereo).
    let mut planes: Vec<Vec<f32>> = (0..nch)
        .map(|c| {
            (0..total)
                .map(|i| interleaved[i * channels as usize + c as usize])
                .collect()
        })
        .collect();

    // Resample from src_rate -> OPUS_SAMPLE_RATE.
    if src_rate != OPUS_SAMPLE_RATE {
        let ratio = f64::from(src_rate) / f64::from(OPUS_SAMPLE_RATE);
        let out_len = ((total as f64) / ratio).round() as usize;
        for plane in planes.iter_mut() {
            *plane = resample_plane(plane, ratio, out_len);
        }
    }

    // Re-interleave.
    let per = planes[0].len();
    let mut out = Vec::with_capacity(per * nch);
    for i in 0..per {
        for c in 0..nch {
            out.push(planes[c][i]);
        }
    }
    Ok((nch, out))
}

/// Simple linear-resampling of a single channel.
fn resample_plane(src: &[f32], ratio: f64, out_len: usize) -> Vec<f32> {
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

// --- Minimal Ogg page writer -------------------------------------------------

fn ogg_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    for i in 0usize..256 {
        let mut r = (i as u32) << 24;
        for _ in 0..8 {
            r = if r & 0x8000_0000 != 0 { (r << 1) ^ 0x04c1_1db7 } else { r << 1 };
        }
        table[i] = r;
    }
    table
}

fn ogg_crc(table: &[u32; 256], data: &[u8], mut crc: u32) -> u32 {
    for &b in data {
        crc = (crc << 8) ^ table[(((crc >> 24) & 0xff) as usize) ^ (b as usize)];
    }
    crc
}

/// Assemble an Ogg page from complete packets, producing a proper lacing table.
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

/// Lacing segments for a single whole packet (no cross-page continuation here).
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
    fn opus_head(channels: u8, preskip: u16) -> Vec<u8> {
    let mut h = Vec::with_capacity(19);
    h.extend_from_slice(b"OpusHead");
    h.push(1); // version
    h.push(channels);
    h.extend_from_slice(&preskip.to_le_bytes()); // pre-skip (encoder lookahead)
    h.extend_from_slice(&OPUS_SAMPLE_RATE.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // output gain
    h.push(0); // mapping family
    h
}

fn opus_tags() -> Vec<u8> {
    let vendor = b"record_rs";
    let mut t = Vec::with_capacity(8 + 4 + vendor.len() + 4);
    t.extend_from_slice(b"OpusTags");
    t.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    t.extend_from_slice(vendor);
    t.extend_from_slice(&0u32.to_le_bytes()); // no user comments
    t
}

/// Encode the given interleaved f32 audio (48k, 1/2ch) into an Ogg-Opus file.
fn encode_opus_to(
    file: &mut dyn std::io::Write,
    interleaved: &[f32],
    channels: usize,
) -> Result<(), String> {
    let ch = if channels == 1 {
        Channels::Mono
    } else {
        Channels::Stereo
    };
    let mut enc = Encoder::new(OPUS_SAMPLE_RATE, ch, Application::Audio).map_err(|e| e.to_string())?;
    let preskip = enc.get_lookahead().map_err(|e| e.to_string())?.max(0) as u16;

    let serial = 0x52_75_7374u32; // "Rust"
    let mut seq = 0u32;
    // BOS page: OpusHead.
    let head = ogg_page_packets(0x02, 0, serial, seq, &vec![opus_head(channels as u8, preskip)]);
    file.write_all(&head).map_err(|e| e.to_string())?;
    seq += 1;
    // OpusTags page.
    let tags = ogg_page_packets(0x00, 0, serial, seq, &vec![opus_tags()]);
    file.write_all(&tags).map_err(|e| e.to_string())?;
    seq += 1;

    // Encode 20 ms frames (pad the last one with silence), keeping packet
    // boundaries exact so every page holds only complete packets.
    let frame = OPUS_FRAME * channels;
    let total_frames = (interleaved.len() + frame - 1) / frame;

    let mut packets: Vec<Vec<u8>> = Vec::new();
    let mut page_bytes = 0usize;
    let mut out = vec![0u8; 4096];
    let mut fed: u64 = 0; // 48 kHz samples fed so far

    fn flush_page(
        file: &mut dyn std::io::Write,
        packets: &mut Vec<Vec<u8>>,
        page_bytes: &mut usize,
        header_type: u8,
        granule: u64,
        serial: u32,
        seq: &mut u32,
    ) -> Result<(), String> {
        file.write_all(&ogg_page_packets(header_type, granule, serial, *seq, packets))
            .map_err(|e| e.to_string())?;
        *seq += 1;
        packets.clear();
        *page_bytes = 0;
        Ok(())
    }

    for f in 0..total_frames {
        let start = f * frame;
        let len = (interleaved.len() - start).min(frame);
        let mut block = vec![0.0f32; frame];
        block[..len].copy_from_slice(&interleaved[start..start + len]);
        let n = enc.encode_float(&block, &mut out).map_err(|e| e.to_string())?;
        packets.push(out[..n].to_vec());
        page_bytes += n;
        fed += OPUS_FRAME as u64; // one 20 ms frame per encode call

        if page_bytes >= OGG_PAGE_THRESHOLD {
            flush_page(
                file,
                &mut packets,
                &mut page_bytes,
                0x00,
                fed.saturating_sub(u64::from(preskip)),
                serial,
                &mut seq,
            )?;
        }
    }

    // Final page (EOS). Granule equals total decodable samples after pre-skip.
    flush_page(
        file,
        &mut packets,
        &mut page_bytes,
        0x04,
        fed.saturating_sub(u64::from(preskip)),
        serial,
        &mut seq,
    )?;
    file.flush().map_err(|e| e.to_string())?;
    Ok(())
}

/// Convert a recorded 16-bit PCM WAV into a playable .opus (Ogg-Opus) file,
/// keeping the WAV unchanged. Returns the opus path.
fn wav_to_opus(wav_path: &str) -> Result<String, String> {
    let (channels, sample_rate, samples) = read_wav_pcm(wav_path)?;
    let interleaved = to_f32(&samples);
    let (nch, interleaved) = preprocess(&interleaved, channels, sample_rate)?;

    let opus_path = Path::new(wav_path).with_extension("opus");
    let file = std::fs::File::create(&opus_path).map_err(|e| e.to_string())?;
    encode_opus_to(&mut std::io::BufWriter::new(file), &interleaved, nch)?;
    Ok(opus_path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(path: &str, channels: u16, rate: u32, seconds: f64) {
        let mut w = WavWriter::new(path, channels, rate).unwrap();
        let n = (rate as f64 * seconds) as usize;
        for i in 0..n {
            let s = ((i as f32 * 440.0 * 2.0 * std::f32::consts::PI / rate as f32)
                .sin()
                * 0.5
                * 32767.0) as i16;
            for _ in 0..channels {
                w.push_i16(s).unwrap();
            }
        }
        w.finalize().unwrap();
    }

    #[test]
    fn converts_48000_stereo_to_valid_ogg() {
        let dir = std::env::temp_dir().join("record_rs_test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("t48.wav");
        make_wav(wav.to_str().unwrap(), 2, 48000, 1.0);

        let opus = wav_to_opus(wav.to_str().unwrap()).unwrap();
        let data = std::fs::read(&opus).unwrap();

        assert!(data.starts_with(b"OggS"), "starts with OggS");
        assert!(find(&data, b"OpusHead"), "has OpusHead");
        assert!(find(&data, b"OpusTags"), "has OpusTags");
        // Must have at least the two header pages plus audio pages.
        assert!(data.len() > 27 * 3, "audio pages present");
    }

    #[test]
    fn opus_roundtrip() {
        use opus2::{Decoder, Encoder};
        let mut enc = Encoder::new(OPUS_SAMPLE_RATE, Channels::Stereo, Application::Audio).unwrap();
        let mut dec = Decoder::new(OPUS_SAMPLE_RATE, Channels::Stereo).unwrap();
        let frame = OPUS_FRAME;
        let mut input = Vec::with_capacity(frame * 2);
        for i in 0..frame {
            let s = (i as f32 * 440.0 * 2.0 * std::f32::consts::PI / OPUS_SAMPLE_RATE as f32)
                .sin()
                * 0.5;
            input.push(s);
            input.push(s);
        }
        let mut pkt = vec![0u8; 4096];
        let mut out = vec![0i16; frame * 2];
        let n = enc.encode_float(&input, &mut pkt).unwrap();
        assert!(n > 1, "encoded packet should be >1 byte");
        let got = dec.decode(&pkt[..n], &mut out, false).unwrap();
        assert!(got > 0, "decoded some samples");
        let max = out[..got * 2].iter().fold(0i16, |m, &v| m.max(v.abs()));
        assert!(max > 100, "roundtrip not silent, max={max}");
        eprintln!("packet {} bytes -> decode {} samples", n, got);
    }

    #[test]
    fn resamples_44100_to_48000() {
        let dir = std::env::temp_dir().join("record_rs_test");
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("t44.wav");
        make_wav(wav.to_str().unwrap(), 2, 44100, 0.5);

        let opus = wav_to_opus(wav.to_str().unwrap()).unwrap();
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

    fn find(hay: &[u8], needle: &[u8]) -> bool {
        locate(hay, needle).is_some()
    }
    fn locate(hay: &[u8], needle: &[u8]) -> Option<usize> {
        hay.windows(needle.len()).position(|w| w == needle)
    }
}
