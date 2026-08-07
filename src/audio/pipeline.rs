//! 录制管线:实时流式编码(文档步骤 3)。
//!
//! 采集回调只做轻活:转 f32 + 更新峰值 + 塞有界通道;编码 worker 线程
//! 消费采样块,经 [`Encoder::push`] 实时写文件。停止时 worker 冲刷残留并封口,
//! 输出即为成品(WAV 或 Opus 均实时产出,不再需要「先 WAV 后转录」)。

use std::sync::{
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant};

use super::config::OutputFormat;
use super::device::RecordResult;

/// 回调到编码 worker 之间的有界队列深度(块)。
const CHANNEL_CAP: usize = 64;

// ---------------------------------------------------------------------------
// 实时会话
// ---------------------------------------------------------------------------

/// 单个设备上的实时录制会话:音频流 + 编码 worker。
pub struct Session {
    stream: cpal::Stream,
    name: String,
    worker: Option<std::thread::JoinHandle<RecordResult>>,
}

/// 在单个设备上打开一个回环输入流,把采样经有界通道喂给编码 worker。
fn open_session(
    device: &cpal::Device,
    output: &str,
    format: OutputFormat,
    peak: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) -> Result<Session, String> {
    use cpal::traits::{DeviceTrait, StreamTrait};
    use super::capture::SampleBlock;
    use super::encode::create_encoder;

    let name = device_name(device);
    let name_err = name.clone();
    let config = device.default_output_config().map_err(|e| e.to_string())?;
    let sample_rate = config.sample_rate();
    let channels = config.channels();
    let sample_format = config.sample_format();
    let stream_config: cpal::StreamConfig = config.config();

    let encoder = create_encoder(format, output, channels, sample_rate)?;
    let (tx, rx) = mpsc::sync_channel::<SampleBlock>(CHANNEL_CAP);

    // 编码 worker:实时消费采样块并写文件;停止时冲刷残留并封口。
    let (s_name, s_rate) = (name.clone(), sample_rate);
    let worker = std::thread::spawn(move || {
        let mut enc = encoder;
        let mut frames: u64 = 0;
        loop {
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(block) => {
                    frames = frames
                        .wrapping_add((block.samples.len() / block.channels as usize) as u64);
                    if let Err(e) = enc.push(&block.samples, block.channels, block.sample_rate) {
                        eprintln!("encode error ({s_name}): {e}");
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        // 停流后仍在通道里的残留块照单全收,再封口。
        while let Ok(block) = rx.recv_timeout(Duration::from_millis(50)) {
            frames = frames.wrapping_add((block.samples.len() / block.channels as usize) as u64);
            if let Err(e) = enc.push(&block.samples, block.channels, block.sample_rate) {
                eprintln!("encode error ({s_name}): {e}");
            }
        }
        if let Err(e) = enc.finish() {
            eprintln!("finish error ({s_name}): {e}");
        }
        let path = enc.path().to_string();
        let mut result = RecordResult {
            name: s_name,
            wav: String::new(),
            opus: String::new(),
            duration: frames as f64 / s_rate as f64,
        };
        match format {
            OutputFormat::Wav => result.wav = path,
            OutputFormat::Opus => result.opus = path,
            OutputFormat::Flac => {}
        }
        result
    });

    // 回调线程只做轻活:转 f32 + 峰值 + 塞通道(满则丢,不阻塞实时线程)。
    let p = peak.clone();
    let err_name = name_err.clone();
    let stream = device
        .build_input_stream_raw(
            stream_config,
            sample_format,
            move |data: &cpal::Data, _: &cpal::InputCallbackInfo| {
                let mut buf: Vec<f32> = Vec::new();
                if let Err(e) = super::capture::data_to_f32(&mut buf, data, sample_format, &p) {
                    eprintln!("convert error ({name_err}): {e}");
                    return;
                }
                let block = SampleBlock {
                    samples: buf,
                    channels,
                    sample_rate,
                };
                let _ = tx.try_send(block); // 满则丢弃(丢帧),不阻塞实时线程
            },
            move |err| eprintln!("stream error ({err_name}): {err}"),
            None,
        )
        .map_err(|e| e.to_string())?;
    stream.play().map_err(|e| e.to_string())?;

    Ok(Session {
        stream,
        name,
        worker: Some(worker),
    })
}

fn device_name(device: &cpal::Device) -> String {
    use cpal::traits::DeviceTrait;
    device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "(unnamed)".into())
}

/// 录制期间阻止系统睡眠(长时间息屏/休眠会中断录音)。
///
/// 通过 `SetThreadExecutionState(ES_SYSTEM_REQUIRED)` 请求系统保持唤醒;
/// 只保系统不休眠,不阻止息屏(显示器关闭不影响录音,也更省电)。
/// 进程退出后该请求自动失效,不会把系统永久锁在唤醒态。
fn keep_system_awake(active: bool) {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, EXECUTION_STATE, SetThreadExecutionState,
    };
    let flags: EXECUTION_STATE = if active { ES_CONTINUOUS | ES_SYSTEM_REQUIRED } else { ES_CONTINUOUS };
    unsafe {
        SetThreadExecutionState(flags);
    }
}

/// 根据默认文件名与设备下标生成输出文件名(`base-{index}.{ext}` 或 `base.{ext}`)。
fn path_for(output_base: &str, index: usize, all: bool, ext: &str) -> String {
    if all {
        format!("{output_base}-{index}.{ext}")
    } else {
        format!("{output_base}.{ext}")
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

/// 启动录制:可为单个选中设备或所有输出设备。`output_base` 为完整路径、
/// 不含扩展名;扩展名按 `format` 自动追加。`keep_awake` 为 true 时录制期间
/// 阻止系统休眠。
pub fn start_recording(
    all: bool,
    selected: Option<usize>,
    output_base: &str,
    format: OutputFormat,
    keep_awake: bool,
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
    let stop = Arc::new(AtomicBool::new(false));
    let mut sessions = Vec::new();
    for (i, device) in devices.iter().enumerate() {
        let ext = match format {
            OutputFormat::Wav => "wav",
            OutputFormat::Opus => "opus",
            OutputFormat::Flac => "flac",
        };
        let path = path_for(output_base, i, all, ext);
        match open_session(device, &path, format, peak.clone(), stop.clone()) {
            Ok(s) => sessions.push(s),
            Err(e) => eprintln!("[{i}] {path}: skipped ({e})"),
        }
    }
    if sessions.is_empty() {
        return Err("could not open any loopback stream".into());
    }

    // 按设置决定是否在录制期间阻止系统休眠(避免长时录音被休眠中断)。
    if keep_awake {
        keep_system_awake(true);
    }

    Ok(Arc::new(RecordingState {
        peak,
        started: Instant::now(),
        stop,
        sessions: Arc::new(Mutex::new(Some(sessions))),
    }))
}

/// 停止录音:置停止标志 → 停流(回调随之结束,通道断开)→ join 各 worker
/// (worker 收完残留并封口)→ 返回结果。WAV / Opus 均为成品,无需再转录。
pub fn stop_and_finalize(app: &RecordingState) -> Vec<RecordResult> {
    app.stop.store(true, Ordering::Relaxed);
    let mut guard = match app.sessions.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let sessions = guard.take().unwrap_or_default();
    drop(guard);

    // 录音结束,恢复系统默认睡眠策略。
    keep_system_awake(false);

    sessions
        .into_iter()
        .map(|mut s| {
            drop(s.stream); // 停流,回调随之结束,tx 断开
            match s.worker.take() {
                Some(w) => w.join().unwrap_or_else(|_| RecordResult {
                    name: s.name,
                    wav: String::new(),
                    opus: String::new(),
                    duration: 0.0,
                }),
                None => RecordResult {
                    name: s.name,
                    wav: String::new(),
                    opus: String::new(),
                    duration: 0.0,
                },
            }
        })
        .collect()
}
