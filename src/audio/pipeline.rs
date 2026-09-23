//! 录制管线:实时流式编码(文档步骤 3)。
//!
//! 采集回调只做轻活:转 f32 + 更新峰值 + 塞有界通道;编码 worker 线程
//! 消费采样块,经 [`Encoder::push`] 实时写文件。停止时 worker 冲刷残留并封口,
//! 输出即为成品(WAV 或 Opus 均实时产出,不再需要「先 WAV 后转录」)。

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use super::config::OutputFormat;
use super::device::{DeviceKind, RecordResult};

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

/// 在单个设备上打开一个输入流,把采样经有界通道喂给编码 worker。
///
/// 输出设备以输入流形式打开即为回环捕获(cpal WASAPI 后端透明支持);
/// 输入设备(麦克风)则为直接采集。两类设备必须用各自方向的默认配置,
/// 用错会直接失败(如对麦克风取 `default_output_config` 会报不支持输出)。
fn open_session(
    device: &cpal::Device,
    kind: DeviceKind,
    display_name: &str,
    output: &str,
    format: OutputFormat,
    peak: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
) -> Result<Session, String> {
    use super::capture::SampleBlock;
    use super::encode::create_encoder;
    use cpal::traits::{DeviceTrait, StreamTrait};

    let name = display_name.to_string();
    let name_err = name.clone();
    // 按设备方向取默认配置:输出用输出配置(回环),输入用输入配置(直采)。
    let (sample_rate, channels, sample_format, stream_config) = match kind {
        DeviceKind::Output => {
            let config = device.default_output_config().map_err(|e| e.to_string())?;
            (
                config.sample_rate(),
                config.channels(),
                config.sample_format(),
                config.config(),
            )
        }
        DeviceKind::Input => {
            let config = device.default_input_config().map_err(|e| e.to_string())?;
            (
                config.sample_rate(),
                config.channels(),
                config.sample_format(),
                config.config(),
            )
        }
    };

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
                    frames =
                        frames.wrapping_add((block.samples.len() / block.channels as usize) as u64);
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

/// 根据会话目录、设备序号与展示名生成输出文件完整路径。
///
/// 形如 `{session}/00-output-Realtek(R)-Audio.wav`:序号保证排序与重名安全,
/// 类型与设备片段均为纯 ASCII(中文只出现在界面与历史里,文件名里没有),
/// 同一会话的分轨天然归档在一起。
fn path_for_session(
    session_dir: &str,
    index: usize,
    kind: DeviceKind,
    display_name: &str,
    ext: &str,
) -> String {
    let token = super::device::ascii_token(display_name);
    format!(
        "{session_dir}\\{index:02}-{}-{token}.{ext}",
        kind.file_tag()
    )
}

// ---------------------------------------------------------------------------
// 录制状态
// ---------------------------------------------------------------------------

/// 正在进行的录制的共享句柄,可安全跨线程使用。
pub struct RecordingState {
    pub peak: Arc<AtomicU32>,                   // 实时电平峰值(0-100)
    pub started: Instant,                       // 开始时间
    stop: Arc<AtomicBool>,                      // 停止标志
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

/// 启动录制:可为单个选中设备或所有设备(输出回环 + 输入直采)。
/// `session_dir` 为本次录制的会话目录(调用方按时间戳命名,形如
/// `recordings/recording-20260924-120101/`);各设备分轨与混音成品都落在里面,
/// 扩展名按 `format` 自动追加。
///
/// `selected` 为 [`super::device::list_devices`] 统一列表(输出在前、输入在后)
/// 中的下标,与界面单选顺序一致;`all` 为 true 时忽略 `selected`,录制全部设备。
pub fn start_recording(
    all: bool,
    selected: Option<usize>,
    session_dir: &str,
    format: OutputFormat,
) -> Result<Arc<RecordingState>, String> {
    use cpal::traits::HostTrait;

    // 会话目录先建好,后面编码器直接落文件;建不出就趁早报错,不开流。
    std::fs::create_dir_all(session_dir).map_err(|e| format!("无法创建会话目录: {e}"))?;

    // 统一设备列表(输出在前、输入在后),附带 cpal 句柄与展示名。
    // 输出/输入需分别经 output_devices()/input_devices() 枚举,两份句柄不可混用。
    let host = cpal::default_host();
    let mut targets: Vec<(cpal::Device, DeviceKind, String)> = Vec::new();
    for device in host.output_devices().map_err(|e| e.to_string())? {
        let name = DeviceKind::Output.with_name(&device_name(&device));
        targets.push((device, DeviceKind::Output, name));
    }
    for device in host.input_devices().map_err(|e| e.to_string())? {
        let name = DeviceKind::Input.with_name(&device_name(&device));
        targets.push((device, DeviceKind::Input, name));
    }
    if targets.is_empty() {
        return Err("无可用音频设备".into());
    }
    // 非全录时按统一列表下标取单个设备;下标越界说明设备插拔导致列表变化。
    let picked: Vec<(cpal::Device, DeviceKind, String)> = if all {
        targets
    } else {
        match selected {
            Some(sel) => targets.into_iter().nth(sel).into_iter().collect(),
            // 未指定下标时沿用旧行为:录制默认输出设备(系统声音)。
            None => host
                .default_output_device()
                .map(|d| {
                    let name = DeviceKind::Output.with_name(&device_name(&d));
                    (d, DeviceKind::Output, name)
                })
                .into_iter()
                .collect(),
        }
    };
    if picked.is_empty() {
        return Err("所选设备不可用(可能已被拔出),请重新选择".into());
    }

    let peak = Arc::new(AtomicU32::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let mut sessions = Vec::new();
    for (i, (device, kind, name)) in picked.iter().enumerate() {
        let ext = match format {
            OutputFormat::Wav => "wav",
            OutputFormat::Opus => "opus",
            OutputFormat::Flac => "flac",
        };
        let path = path_for_session(session_dir, i, *kind, name, ext);
        // 单个设备打不开只跳过该设备(常见于被独占的麦克风),不阻断其它设备。
        match open_session(
            device,
            *kind,
            name,
            &path,
            format,
            peak.clone(),
            stop.clone(),
        ) {
            Ok(s) => sessions.push(s),
            Err(e) => eprintln!("[{i}] {path} ({name}): skipped ({e})"),
        }
    }
    if sessions.is_empty() {
        return Err("无法打开任何音频流(输出回环/输入均失败)".into());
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
