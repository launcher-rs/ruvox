//! 录制管线。
//!
//! 当前实现(0.2.0)为文档「方案 A」:录制仍实时写 WAV(崩溃安全),
//! 停止后**异步**转录为 Opus,UI 无需等待。后续按文档再演进到实时流式编码
//! (`Encoder::push` 管线化),因此这里预留了 [`encode`] 模块的抽象。

use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant};

use super::device::RecordResult;

const FLUSH_INTERVAL: Duration = Duration::from_secs(1);

// ---------------------------------------------------------------------------
// WAV 写入会话(沿用现有 proven 逻辑)
// ---------------------------------------------------------------------------

/// 单个设备上的录音会话:包含音频流及其驱动的 WAV 写入器。
pub struct Session {
    #[allow(dead_code)] // 录音期间需保持流存活
    pub stream: cpal::Stream,
    pub name: String,
    pub writer: Arc<Mutex<super::encode::wav::WavWriter>>,
    pub channels: u16,
    pub sample_rate: u32,
    pub path: String,
}

/// 在单个设备上打开一个回环输入流,并写入 WAV。
fn open_session(
    device: &cpal::Device,
    output: &str,
    peak: Arc<AtomicU32>,
) -> Result<Session, String> {
    use cpal::traits::{DeviceTrait, StreamTrait};
    use super::encode::wav::WavWriter;

    let name = device_name(device);
    let name_err = name.clone();
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let sample_rate = config.sample_rate();
    let channels = config.channels();
    let sample_format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.config();
    let writer = Arc::new(Mutex::new(
        WavWriter::new(output, channels, sample_rate).map_err(|e| e.to_string())?,
    ));

    let w = writer.clone();
    let p = peak.clone();
    let stream = device
        .build_input_stream_raw(
            stream_config,
            sample_format,
            move |data: &cpal::Data, _: &cpal::InputCallbackInfo| {
                let mut wav = match w.lock() {
                    Ok(w) => w,
                    Err(_) => return,
                };
                if let Err(e) = super::capture::write_any_format(&mut wav, data, sample_format, &p) {
                    eprintln!("write error: {e}");
                }
            },
            move |err| eprintln!("stream error ({name_err}): {err}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;

    Ok(Session {
        stream,
        name,
        writer,
        channels,
        sample_rate,
        path: output.to_string(),
    })
}

fn device_name(device: &cpal::Device) -> String {
    use cpal::traits::DeviceTrait;
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".into())
}

/// 根据默认文件名与设备下标生成合理的输出文件名(如 `xxx-0.wav`)。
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

// ---------------------------------------------------------------------------
// 录制状态
// ---------------------------------------------------------------------------

/// 正在进行的录制的共享句柄,可安全跨线程使用。
pub struct RecordingState {
    pub peak: Arc<AtomicU32>,          // 实时电平峰值(0-100)
    pub started: Instant,              // 开始时间
    stop: Arc<AtomicBool>,             // 停止标志
    sessions: Arc<Mutex<Option<Vec<Session>>>>, // 当前会话(停止后置为 None)
    flush_thread: Mutex<Option<std::thread::JoinHandle<()>>>, // 定期刷盘线程
}

impl RecordingState {
    /// 已录制秒数。
    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// 读取累计峰值并清零,使电平表随声音上下摆动。
    pub fn take_peak_percent(&self) -> u32 {
        self.peak.swap(0, Ordering::Relaxed)
    }
}

/// 启动录制:可为单个选中设备或所有输出设备。
pub fn start_recording(
    all: bool,
    selected: Option<usize>,
    output_base: &str,
) -> Result<Arc<RecordingState>, String> {
    use cpal::traits::HostTrait;

    let host = cpal::default_host();
    let devices: Vec<cpal::Device> = if all {
        host.output_devices().map_err(|e| e.to_string())?.collect()
    } else {
        let list: Vec<cpal::Device> = host.output_devices().map_err(|e| e.to_string())?.collect();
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

    // 后台刷盘线程:每 1 秒把数据写入磁盘并修正文件头。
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

fn flush_sessions(sessions: &[Session]) {
    for s in sessions {
        if let Ok(mut w) = s.writer.lock() {
            let _ = w.flush();
        }
    }
}

// --- 控制台控制处理器:Ctrl+C / 关闭窗口时刷新所有数据 ----------------------

static GLOBAL_WRITERS: Mutex<Vec<Arc<Mutex<super::encode::wav::WavWriter>>>> = Mutex::new(Vec::new());

/// 在进程被终止前把所有 WAV 刷到磁盘,避免丢数据。
unsafe extern "system" fn ctrl_handler(ctrl_type: u32) -> windows_sys::core::BOOL {
    if let Ok(writers) = GLOBAL_WRITERS.lock() {
        for w in writers.iter() {
            if let Ok(mut wav) = w.lock() {
                let _ = wav.flush();
            }
        }
    }
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    match ctrl_type {
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT
        | CTRL_SHUTDOWN_EVENT => 1,
        _ => 0,
    }
}

fn register_writer(writer: Arc<Mutex<super::encode::wav::WavWriter>>) {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let _ = windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(ctrl_handler), 1);
    });
    if let Ok(mut writers) = GLOBAL_WRITERS.lock() {
        writers.push(writer);
    }
}

// ---------------------------------------------------------------------------
// 停止 + 异步转录(方案 A)
// ---------------------------------------------------------------------------

/// 停止录音(同步部分,快速):设置停止标志、join 刷盘线程、finalize WAV。
/// 返回立即可用的结果(opus 字段为空)。转录由 [`transcribe_async`] 异步完成。
pub fn stop_and_finalize(app: &RecordingState) -> Vec<RecordResult> {
    app.stop.store(true, Ordering::Relaxed);
    if let Ok(mut ft) = app.flush_thread.lock()
        && let Some(t) = ft.take() {
            let _ = t.join();
        }
    let mut guard = match app.sessions.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let sessions = guard.take().unwrap_or_default();
    let results: Vec<RecordResult> = sessions
        .into_iter()
        .map(|s| {
            let duration = {
                let mut w = match s.writer.lock() {
                    Ok(w) => w,
                    Err(p) => p.into_inner(),
                };
                let _ = w.finalize();
                w.data_len() as f64 / (s.sample_rate as f64 * s.channels as f64)
            };
            RecordResult {
                name: s.name,
                wav: s.path.clone(),
                opus: String::new(), // 转录异步完成
                duration,
            }
        })
        .collect();

    // 释放 ctrl-handler 持有的全局引用。
    if let Ok(mut writers) = GLOBAL_WRITERS.lock() {
        writers.clear();
    }
    results
}

/// 把 WAV 转录为 Opus,原地更新 `results[i].opus`。
pub fn transcribe(results: &mut [RecordResult]) {
    for r in results.iter_mut() {
        if let Ok(opus) = super::encode::opus::transcode_wav_to_opus(&r.wav) {
            r.opus = opus;
        }
    }
}

/// 异步转录:在后台线程转录,完成后把结果放进返回的接收端。
/// UI 侧轮询该接收端即可,无需阻塞。
pub fn transcribe_async(results: Vec<RecordResult>) -> mpsc::Receiver<Vec<RecordResult>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut r = results;
        transcribe(&mut r);
        let _ = tx.send(r);
    });
    rx
}
