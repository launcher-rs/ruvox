use std::{
    env,
    fs::File,
    io::{BufWriter, Seek, SeekFrom, Write},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Data, Device, FromSample, SampleFormat, SizedSample, Stream, StreamConfig,
};

/// How often recorded data is flushed to disk (and the WAV header updated)
/// so that an interrupted process still leaves a playable file.
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

/// Global "stop recording" flag. Set by the `q`/Enter key listener, the
/// Ctrl+C / window-close handler, or a duration timer.
static GLOBAL_STOP: AtomicBool = AtomicBool::new(false);

#[cfg(windows)]
use windows_sys::core::BOOL;

#[cfg(windows)]
static WIN_WRITERS: Mutex<Vec<Arc<Mutex<WavWriter>>>> = Mutex::new(Vec::new());

/// Windows only: install a console control handler so Ctrl+C and console-window
/// close events flush every open WAV (and stop recording) instead of dropping it.
#[cfg(windows)]
fn install_ctrl_handler() {
    use std::sync::Once;
    use windows_sys::Win32::System::Console::{
        SetConsoleCtrlHandler, CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT,
        CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        unsafe extern "system" fn handler(ctrl_type: u32) -> BOOL {
            GLOBAL_STOP.store(true, Ordering::Relaxed);
            if let Ok(writers) = WIN_WRITERS.lock() {
                for w in writers.iter() {
                    if let Ok(mut wav) = w.lock() {
                        let _ = wav.flush();
                    }
                }
            }
            match ctrl_type {
                CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT
                | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => 1,
                _ => 0,
            }
        }
        unsafe {
            let _ = SetConsoleCtrlHandler(Some(handler), 1);
        }
    });
}

#[cfg(windows)]
fn register_writer(writer: Arc<Mutex<WavWriter>>) {
    install_ctrl_handler();
    if let Ok(mut writers) = WIN_WRITERS.lock() {
        writers.push(writer);
    }
}

#[cfg(not(windows))]
fn register_writer(_writer: Arc<Mutex<WavWriter>>) {}

/// Background thread that stops recording as soon as `q`, `Q`, or Enter is
/// pressed (no need to press Enter twice). Falls back to a plain line read when
/// the process has no console (e.g. piped stdin).
#[cfg(windows)]
fn spawn_stop_listener(stop_flag: &'static AtomicBool) {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        GetStdHandle, ReadConsoleInputW, INPUT_RECORD, KEY_EVENT, STD_INPUT_HANDLE,
    };
    std::thread::spawn(move || unsafe {
        let handle = GetStdHandle(STD_INPUT_HANDLE);
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return;
        }
        loop {
            let mut n: u32 = 0;
            let mut rec: [INPUT_RECORD; 1] = [INPUT_RECORD::default()];
            if ReadConsoleInputW(handle, rec.as_mut_ptr(), 1, &mut n) == 0 {
                return;
            }
            if n == 0 {
                continue;
            }
            if rec[0].EventType == KEY_EVENT as u16 {
                let key = rec[0].Event.KeyEvent;
                if key.bKeyDown != 0 {
                    let c = key.uChar.UnicodeChar as u8;
                    if c == b'q' || c == b'Q' || c == b'\r' || c == b'\n' {
                        stop_flag.store(true, Ordering::Relaxed);
                        return;
                    }
                }
            }
        }
    });
}

#[cfg(not(windows))]
fn spawn_stop_listener(stop_flag: &'static AtomicBool) {
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = std::io::stdin().read_line(&mut buf);
        stop_flag.store(true, Ordering::Relaxed);
    });
}

/// A minimal 16-bit PCM WAV writer.
///
/// The data is written through a `BufWriter`; [`flush`](Self::flush) pushes it
/// to disk and patches the RIFF/data sizes, so a crash mid-recording leaves a
/// valid WAV.
struct WavWriter {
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

/// Writes any sample format to i16, and computes peak amplitude for the live meter.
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

fn list_devices() -> Result<(), Box<dyn std::error::Error>> {
    let host = cpal::default_host();
    println!("Available output (loopback-capable) devices:");
    for (i, device) in host.output_devices()?.enumerate() {
        println!("  [{}] {}", i, device_name(&device));
    }
    Ok(())
}

fn pick_device(host: &cpal::Host, selection: &Option<String>) -> Result<Option<Device>, Box<dyn std::error::Error>> {
    match selection {
        Some(sel) => {
            for device in host.output_devices()? {
                if device_name(&device) == *sel {
                    return Ok(Some(device));
                }
            }
            Err(format!("no output device named '{sel}'").into())
        }
        None => Ok(host
            .default_output_device()),
    }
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
    let writer = Arc::new(Mutex::new(WavWriter::new(&output, channels, sample_rate)?));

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

/// Estimate a sensible output filename given the default name and a device name.
fn output_for(output: &str, index: usize) -> String {
    if index == 0 {
        output.to_string()
    } else {
        let p = std::path::Path::new(output);
        let stem = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("wav");
        match p.parent() {
            Some(dir) => format!("{}\\{}-{}.{}", dir.display(), stem, index, ext),
            None => format!("{}-{}.{}", stem, index, ext),
        }
    }
}

fn record(host: &cpal::Host, device_sel: &Option<String>, output: &str, duration: Option<f64>, all: bool) -> Result<(), Box<dyn std::error::Error>> {
    let devices: Vec<Device> = if all {
        host.output_devices()?.collect()
    } else {
        match pick_device(host, device_sel)? {
            Some(d) => vec![d],
            None => {
                eprintln!("No default output device found. Use --list and --device to pick one.");
                std::process::exit(2);
            }
        }
    };

    if devices.is_empty() {
        eprintln!("No output devices found.");
        std::process::exit(2);
    }

    let peak = Arc::new(AtomicU32::new(0));
    let mut sessions = Vec::new();
    for (i, device) in devices.iter().enumerate() {
        let path = if all { output_for(output, i) } else { output.to_string() };
        match open_session(device, &path, peak.clone()) {
            Ok(s) => {
                println!(
                    "[{}] {}: {}ch {}Hz",
                    i,
                    s.name,
                    s.channels,
                    s.sample_rate
                );
                register_writer(s.writer.clone());
                sessions.push(s);
            }
            Err(e) => {
                println!("[{}] {}: skipped ({})", i, device_name(device), e);
            }
        }
    }

    if sessions.is_empty() {
        eprintln!("Could not open any output device for loopback recording.");
        std::process::exit(1);
    }

    GLOBAL_STOP.store(false, Ordering::Relaxed);
    spawn_stop_listener(&GLOBAL_STOP);

    println!("Recording... (press q or Enter to stop; Ctrl+C / closing the window also saves)");
    let start = Instant::now();
    let mut last_flush = Instant::now();

    // Live meter loop: print level bar while user decides when to stop.
    loop {
        let pct = peak.swap(0, Ordering::Relaxed) as f64 / 100.0;
        let bar = level_bar(pct as f32);
        let secs = start.elapsed().as_secs();
        print!("\r{} {:3}s {:03}% {} | q/Enter=stop", output, secs, pct as u32, bar);

        // Periodically flush recorded data to disk and update the WAV header,
        // so an unexpected termination loses at most ~1s of audio.
        if last_flush.elapsed() >= FLUSH_INTERVAL {
            flush_sessions(&sessions);
            last_flush = Instant::now();
        }

        if GLOBAL_STOP.load(Ordering::Relaxed) {
            break;
        }
        if let Some(secs) = duration {
            if start.elapsed().as_secs_f64() >= secs {
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!();

    let results = finalize_sessions(sessions);
    for (path, name, secs) in &results {
        println!("  {name}: {:.1}s saved -> {path}", secs);
    }
    Ok(())
}

fn level_bar(level: f32) -> String {
    let ticks = (level * 40.0).clamp(0.0, 40.0).round() as usize;
    let mut s = String::with_capacity(40);
    for i in 0..40 {
        if i < ticks {
            s.push('█');
        } else if i == 39 {
            s.push('|');
        } else {
            s.push('░');
        }
    }
    s
}

fn flush_sessions(sessions: &[Session]) {
    for s in sessions {
        if let Ok(mut w) = s.writer.lock() {
            let _ = w.flush();
        }
    }
}

fn finalize_sessions(sessions: Vec<Session>) -> Vec<(String, String, f64)> {
    sessions
        .into_iter()
        .map(|s| {
            let seconds = {
                let mut w = match s.writer.lock() {
                    Ok(w) => w,
                    Err(_) => return (s.path, s.name, 0.0),
                };
                let _ = w.finalize();
                w.data_len as f64 / (s.sample_rate as f64 * s.channels as f64)
            };
            (s.path, s.name, seconds)
        })
        .collect()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();

    if args.iter().any(|a| a == "--list") {
        return list_devices();
    }

    let mut output: Option<String> = None;
    let mut device_sel = None;
    let mut duration: Option<f64> = None;
    let mut all = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--output" | "-o" => {
                i += 1;
                output = Some(args.get(i).ok_or("--output requires a path")?.clone());
            }
            "--device" | "-d" => {
                i += 1;
                device_sel = Some(args.get(i).ok_or("--device requires a name")?.clone());
            }
            "--duration" | "-t" => {
                i += 1;
                duration = Some(args.get(i).ok_or("--duration requires seconds")?.parse::<f64>()?);
            }
            "--all" | "-a" => all = true,
            "--help" | "-h" => {
                println!(
                    "record_rs - record system audio (loopback)\n\n\
                     USAGE:\n  record_rs [OPTIONS]\n\n\
                     OPTIONS:\n  --list                 list available output devices\n  \
                     -a, --all                record ALL output devices (one file each)\n  \
                     -o, --output <path>      output file (default: <timestamp>.wav)\n  \
                     -d, --device <name>      output device to capture (default: system default)\n  \
                     -t, --duration <secs>    stop after N seconds\n  \
                     -h, --help               show this help\n\n\
                     Saves data to disk every second automatically, so an\n\
                     interrupted recording still leaves a playable file.\n\n\
                     Press q or Enter to stop recording early.\n"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument: {other}").into()),
        }
        i += 1;
    }

    // Default to a timestamped filename so recordings don't overwrite each other
    // and it's easy to tell when each was made.
    let output = output.unwrap_or_else(default_output_name);

    let host = cpal::default_host();
    record(&host, &device_sel, &output, duration, all)
}

/// Builds a filename like `recording-20260807-153001.wav` from the current time.
fn default_output_name() -> String {
    format!("recording-{}.wav", timestamp())
}

/// Local wall-clock timestamp `YYYYMMDD-HHMMSS` (no external chrono dependency).
fn timestamp() -> String {
    let now = std::time::SystemTime::now();
    let secs = now
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0) as i64;

    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hh = secs_of_day / 3600;
    let mm = (secs_of_day % 3600) / 60;
    let ss = secs_of_day % 60;

    // Civil-from-days (Howard Hinnant's algorithm) for year/month/day.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = if mo <= 2 { y + 1 } else { y };

    format!("{yr:04}{mo:02}{d:02}-{hh:02}{mm:02}{ss:02}")
}