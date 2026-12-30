//! 录制管线:实时流式编码(文档步骤 3)。
//!
//! 采集回调只做轻活:转 f32 + 更新峰值 + 塞有界通道;编码 worker 线程
//! 消费采样块,经 [`Encoder::push`] 实时写文件。停止时 worker 冲刷残留并封口,
//! 输出即为成品(WAV 或 Opus 均实时产出,不再需要「先 WAV 后转录」)。

use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

use super::config::OutputFormat;
use super::device::{DeviceKind, RecordResult};

/// 回调到编码 worker 之间的有界队列深度(块)。
const CHANNEL_CAP: usize = 64;

/// 实时声波条使用的频段数量。
pub const SPECTRUM_BANDS: usize = 24;

/// 判定「有声音」的瞬时幅度阈值（约 -46 dBFS）。
/// WASAPI 回环静音时采样精确为 0，该阈值可滤掉极微弱底噪而不误杀轻声语音或音乐。
const AUDIBLE_THRESHOLD: f32 = 0.005;

/// 判定一条分轨值得保存的最短可闻时长（秒）。
/// 低于此值说明这次录制期间系统几乎没有播放声音，产生的 Opus 只有容器头或空 DTX 包，
/// 播放器无法解码，直接丢弃比留下损坏文件更合理。
const MIN_AUDIBLE_SECS: f64 = 0.05;

// ---------------------------------------------------------------------------
// 实时会话
// ---------------------------------------------------------------------------

/// 单个设备上的实时录制会话:音频流 + 编码 worker。
pub struct Session {
    stream: cpal::Stream,
    name: String,
    worker: Option<std::thread::JoinHandle<RecordResult>>,
}

impl Session {
    /// 停止单路音频流并等待编码 worker 封口,返回该设备的分轨结果。
    fn finish(mut self) -> RecordResult {
        drop(self.stream); // 停流后回调结束、通道断开,worker 收完残留即封口
        match self.worker.take() {
            Some(w) => w.join().unwrap_or_else(|_| RecordResult {
                name: self.name,
                wav: String::new(),
                opus: String::new(),
                duration: 0.0,
                audible_secs: 0.0,
            }),
            None => RecordResult {
                name: self.name,
                wav: String::new(),
                opus: String::new(),
                duration: 0.0,
                audible_secs: 0.0,
            },
        }
    }
}

/// 多路会话共享的实时状态(电平峰值、声波条频谱、停止标志)。
///
/// 派生 Clone 只为复制 Arc 句柄,录制中动态补开新设备时与已有路共享同一份状态。
#[derive(Clone)]
struct SharedState {
    peak: Arc<AtomicU32>,
    spectrum: Arc<Vec<AtomicU32>>,
    stop: Arc<AtomicBool>,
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
    shared: &SharedState,
) -> Result<Session, String> {
    use super::capture::SampleBlock;
    use super::encode::create_encoder;
    use cpal::traits::{DeviceTrait, StreamTrait};

    let peak = shared.peak.clone();
    let spectrum = shared.spectrum.clone();
    let stop = shared.stop.clone();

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
    let spectrum_worker = spectrum.clone();
    let worker = std::thread::spawn(move || {
        let mut enc = encoder;
        let mut frames: u64 = 0;
        let mut audible_frames: u64 = 0;
        loop {
            match rx.recv_timeout(Duration::from_millis(1)) {
                Ok(block) => {
                    let block_frames = (block.samples.len() / block.channels as usize) as u64;
                    frames = frames.wrapping_add(block_frames);
                    // 统计真正有声音的采样块：纯静音回放只产生 DTX/空包，不能作为有效录音保存。
                    if block_has_audible_sound(&block.samples) {
                        audible_frames = audible_frames.wrapping_add(block_frames);
                    }
                    // 声波条频谱在 worker 线程计算，避免加重实时采集回调负担。
                    update_spectrum(
                        &block.samples,
                        block.channels.into(),
                        block.sample_rate,
                        &spectrum_worker,
                    );
                    if let Err(e) = enc.push(&block.samples, block.channels, block.sample_rate) {
                        crate::log::error(&format!("编码写入失败（{s_name}）：{e}"));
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
            let block_frames = (block.samples.len() / block.channels as usize) as u64;
            frames = frames.wrapping_add(block_frames);
            if block_has_audible_sound(&block.samples) {
                audible_frames = audible_frames.wrapping_add(block_frames);
            }
            if let Err(e) = enc.push(&block.samples, block.channels, block.sample_rate) {
                crate::log::error(&format!("编码写入失败（{s_name}）：{e}"));
            }
        }
        if let Err(e) = enc.finish() {
            crate::log::error(&format!("编码器封口失败（{s_name}）：{e}"));
        }
        let path = enc.path().to_string();
        let mut result = RecordResult {
            name: s_name,
            wav: String::new(),
            opus: String::new(),
            duration: frames as f64 / s_rate as f64,
            audible_secs: audible_frames as f64 / s_rate as f64,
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
                    crate::log::error(&format!("采样转换失败（{name_err}）：{e}"));
                    return;
                }
                let block = SampleBlock {
                    samples: buf,
                    channels,
                    sample_rate,
                };
                let _ = tx.try_send(block); // 满则丢弃(丢帧),不阻塞实时线程
            },
            move |err| crate::log::error(&format!("音频流异常（{err_name}）：{err}")),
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
    pub peak: Arc<AtomicU32>,                   // 窗口内瞬时峰值(0-100)
    display_peak: AtomicU32,                    // 包络平滑后的显示峰值(0-100)
    pub spectrum: Arc<Vec<AtomicU32>>,          // 实时声波条频段能量(SPECTRUM_BANDS 个, 0-100)
    pub started: Instant,                       // 开始时间
    stop: Arc<AtomicBool>,                      // 停止标志
    sessions: Arc<Mutex<Option<Vec<Session>>>>, // 当前会话(停止后置为 None)
    // 以下字段供录制中播放设备热插拔时动态补开 / 收尾分轨。
    shared: SharedState,
    session_dir: String,
    format: OutputFormat,
    next_index: AtomicUsize,
    finished: Mutex<Vec<RecordResult>>,
    sync_outputs: bool,
}

impl RecordingState {
    /// 已录制秒数。
    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    /// 读取平滑后的电平峰值(0-100),供界面文字与电平条显示。
    ///
    /// 采集回调累计的是 100ms 窗口内的瞬时最大值,直接显示会每秒抖动十次
    /// (常在一两位数间反复横跳);这里用快起慢落包络 + 5% 分档让读数稳定。
    pub fn take_peak_percent(&self) -> u32 {
        let instant = self.peak.swap(0, Ordering::Relaxed);
        // 高位存包络、低位存当前显示档位,一起参与死区判断。
        let packed = self.display_peak.load(Ordering::Relaxed);
        let next = smooth_peak((packed >> 8, packed & 0xff), instant);
        self.display_peak
            .store((next.0 << 8) | next.1, Ordering::Relaxed);
        next.1
    }

    /// 读取当前各频段能量(0-100),供界面绘制实时声波条。
    pub fn spectrum_levels(&self) -> Vec<u32> {
        self.spectrum
            .iter()
            .map(|slot| slot.load(Ordering::Relaxed).min(100))
            .collect()
    }

    /// 同步当前活跃的输出设备:新插入的播放设备自动补开回环流,
    /// 已拔出的设备立刻停流并封口其分轨,避免切换耳机/扬声器时漏录。
    ///
    /// 仅对 [`start_recording_all_outputs`] 创建的会话生效;返回本次新增的路数。
    /// 全程持有会话锁,与 `stop_and_finalize` 互斥,保证提前封口的分轨不丢失。
    pub fn sync_output_devices(&self) -> usize {
        if !self.sync_outputs {
            return 0;
        }
        use cpal::traits::HostTrait;
        // cpal 只枚举 DEVICE_STATE_ACTIVE 的播放端点,未插入的耳机不会出现在列表里。
        let Ok(devices) = cpal::default_host().output_devices() else {
            return 0;
        };
        let mut targets: HashMap<String, cpal::Device> = HashMap::new();
        for device in devices {
            let name = DeviceKind::Output.with_name(&device_name(&device));
            targets.insert(name, device);
        }

        let mut guard = match self.sessions.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        let Some(list) = guard.as_mut() else {
            return 0;
        };

        // 先处理已消失的设备:停流 + join worker,结果留待停止时一并汇总。
        let mut vanished = Vec::new();
        let mut kept = Vec::new();
        for s in list.drain(..) {
            if targets.contains_key(&s.name) {
                kept.push(s);
            } else {
                vanished.push(s);
            }
        }
        *list = kept;
        for s in vanished {
            crate::log::info(&format!("播放设备已移除，分轨封口：{}", s.name));
            let result = s.finish();
            if let Ok(mut finished) = self.finished.lock() {
                finished.push(result);
            }
        }

        // 再为新出现的设备补开回环流,沿用同一个峰值/频谱/停止标志。
        let existing: HashSet<String> = list.iter().map(|s| s.name.clone()).collect();
        let ext = match self.format {
            OutputFormat::Wav => "wav",
            OutputFormat::Opus => "opus",
            OutputFormat::Flac => "flac",
        };
        let mut added = 0;
        for (name, device) in targets {
            if existing.contains(&name) {
                continue;
            }
            let index = self.next_index.fetch_add(1, Ordering::Relaxed);
            let path = path_for_session(&self.session_dir, index, DeviceKind::Output, &name, ext);
            match open_session(
                &device,
                DeviceKind::Output,
                &name,
                &path,
                self.format,
                &self.shared,
            ) {
                Ok(s) => {
                    crate::log::info(&format!("播放设备已接入，自动补开回环：{name}"));
                    list.push(s);
                    added += 1;
                }
                Err(e) => crate::log::warn(&format!("补开回环失败（{name}）：{e}")),
            }
        }
        added
    }
}

/// 计算电平显示值:返回 `(包络值, 分档后的显示值)`。
///
/// 采集窗口只有 100ms,瞬时峰值跳动很快;快起慢落包络 + 5% 分档 + 死区
/// 能避免数字在一位数与两位数之间反复横跳,同时保留音量变化的直观反馈。
fn smooth_peak((prev_env, prev_display): (u32, u32), instant: u32) -> (u32, u32) {
    let prev = prev_env as f32;
    let instant = instant as f32;
    // 声音变大时较快跟上,变小时缓慢回落,接近真实 VU 表的观感。
    let smoothed = if instant >= prev {
        0.40 * prev + 0.60 * instant
    } else {
        0.94 * prev + 0.06 * instant
    };
    let envelope = smoothed.round() as u32;
    // 距当前档位不足 3.5% 时保持原档位,防止包络在 5% 分档边界抖动。
    let display = if smoothed < 5.0 {
        envelope
    } else if (smoothed - prev_display as f32).abs() < 3.5 && prev_display > 0 {
        prev_display
    } else {
        ((smoothed / 5.0).round() as u32 * 5).min(100)
    };
    (envelope, display)
}

/// 用 Goertzel 算法估计对数分布频段的能量并做时间平滑,写入共享频谱。
///
/// 只取最多 1024 帧单声道混合样本,复杂度为 O(频段数 × 帧数),在编码 worker
/// 中执行,不阻塞实时采集回调；多设备录制时各路取较大值合并。
fn update_spectrum(samples: &[f32], channels: usize, sample_rate: u32, spectrum: &[AtomicU32]) {
    if channels == 0 || spectrum.is_empty() {
        return;
    }
    const MAX_ANALYSIS_FRAMES: usize = 1024;
    let frames = (samples.len() / channels).min(MAX_ANALYSIS_FRAMES);
    if frames < 64 {
        return;
    }
    let mut mono = [0.0_f32; MAX_ANALYSIS_FRAMES];
    for frame in 0..frames {
        let mut sum = 0.0;
        for ch in 0..channels {
            sum += samples[frame * channels + ch];
        }
        mono[frame] = sum / channels as f32;
    }

    let nyquist = sample_rate as f32 * 0.5;
    let min_freq = 80.0_f32.max(nyquist * 0.01);
    let max_freq = (nyquist * 0.85).min(12000.0);
    let last = spectrum.len() - 1;
    for (band, slot) in spectrum.iter().enumerate() {
        let ratio = band as f32 / last as f32;
        let freq = min_freq * (max_freq / min_freq).powf(ratio);
        let k =
            ((freq * frames as f32 / sample_rate as f32).round() as usize).clamp(1, frames / 2 - 1);
        let coeff = 2.0 * (2.0 * std::f32::consts::PI * k as f32 / frames as f32).cos();
        let mut q1 = 0.0_f32;
        let mut q2 = 0.0_f32;
        for &x in &mono[..frames] {
            let q0 = x + coeff * q1 - q2;
            q2 = q1;
            q1 = q0;
        }
        let power = (q1 * q1 + q2 * q2 - coeff * q1 * q2).max(0.0).sqrt() / frames as f32;
        // 对数压缩兼顾安静与响亮的声音，上升快、回落慢更接近真实电平表观感。
        let level = (power * 12.0).ln_1p().min(1.0) * 100.0;
        let prev = slot.load(Ordering::Relaxed) as f32;
        let smoothed = if level >= prev {
            0.65 * prev + 0.35 * level
        } else {
            0.82 * prev + 0.18 * level
        };
        slot.store(smoothed.round() as u32, Ordering::Relaxed);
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
    // 高级模式由用户显式选择设备,录制期间不自动跟随热插拔。
    launch(picked, session_dir, format, false)
}

/// 启动录制:拾取所有当前活跃的输出设备(系统声音回环),不打开任何输入设备。
///
/// 简洁模式使用此入口:无需用户理解「默认设备」概念,插上耳机或切换到扬声器时
/// 由 [`RecordingState::sync_output_devices`] 自动补开/收尾对应回环流,
/// 全程只录播放声音,不会录进麦克风人声。
pub fn start_recording_all_outputs(
    session_dir: &str,
    format: OutputFormat,
) -> Result<Arc<RecordingState>, String> {
    use cpal::traits::HostTrait;

    let mut targets: Vec<(cpal::Device, DeviceKind, String)> = Vec::new();
    for device in cpal::default_host()
        .output_devices()
        .map_err(|e| e.to_string())?
    {
        let name = DeviceKind::Output.with_name(&device_name(&device));
        targets.push((device, DeviceKind::Output, name));
    }
    if targets.is_empty() {
        return Err("无可用播放设备".into());
    }
    launch(targets, session_dir, format, true)
}

/// 启动录制:拾取所有当前活跃的输入设备(麦克风等外部声音),不打开输出回环。
///
/// 高级模式「所有输入设备」预设使用此入口;单个设备打不开时跳过,不阻断其它设备。
pub fn start_recording_all_inputs(
    session_dir: &str,
    format: OutputFormat,
) -> Result<Arc<RecordingState>, String> {
    use cpal::traits::HostTrait;

    let mut targets: Vec<(cpal::Device, DeviceKind, String)> = Vec::new();
    for device in cpal::default_host()
        .input_devices()
        .map_err(|e| e.to_string())?
    {
        let name = DeviceKind::Input.with_name(&device_name(&device));
        targets.push((device, DeviceKind::Input, name));
    }
    if targets.is_empty() {
        return Err("无可用输入设备".into());
    }
    launch(targets, session_dir, format, false)
}

/// 打开一组目标设备的回环/直采流并组装录制状态。
fn launch(
    picked: Vec<(cpal::Device, DeviceKind, String)>,
    session_dir: &str,
    format: OutputFormat,
    sync_outputs: bool,
) -> Result<Arc<RecordingState>, String> {
    // 会话目录先建好,后面编码器直接落文件;建不出就趁早报错,不开流。
    std::fs::create_dir_all(session_dir).map_err(|e| format!("无法创建会话目录: {e}"))?;

    let shared = SharedState {
        peak: Arc::new(AtomicU32::new(0)),
        spectrum: Arc::new(
            (0..SPECTRUM_BANDS)
                .map(|_| AtomicU32::new(0))
                .collect::<Vec<_>>(),
        ),
        stop: Arc::new(AtomicBool::new(false)),
    };
    let ext = match format {
        OutputFormat::Wav => "wav",
        OutputFormat::Opus => "opus",
        OutputFormat::Flac => "flac",
    };
    let mut sessions = Vec::new();
    for (i, (device, kind, name)) in picked.iter().enumerate() {
        let path = path_for_session(session_dir, i, *kind, name, ext);
        // 单个设备打不开只跳过该设备(常见于被独占的麦克风),不阻断其它设备。
        match open_session(device, *kind, name, &path, format, &shared) {
            Ok(s) => sessions.push(s),
            Err(e) => crate::log::warn(&format!("跳过设备 [{i}] {name}（{path}）：{e}")),
        }
    }
    if sessions.is_empty() {
        return Err("无法打开任何音频流(输出回环/输入均失败)".into());
    }
    let next_index = sessions.len();
    crate::log::info(&format!(
        "已打开 {} 路音频流，会话目录 {session_dir}",
        sessions.len()
    ));

    Ok(Arc::new(RecordingState {
        peak: shared.peak.clone(),
        display_peak: AtomicU32::new(0),
        spectrum: shared.spectrum.clone(),
        started: Instant::now(),
        stop: shared.stop.clone(),
        sessions: Arc::new(Mutex::new(Some(sessions))),
        shared,
        session_dir: session_dir.to_string(),
        format,
        next_index: AtomicUsize::new(next_index),
        finished: Mutex::new(Vec::new()),
        sync_outputs,
    }))
}

/// 采样块中是否存在超过可闻阈值的样本。
fn block_has_audible_sound(samples: &[f32]) -> bool {
    samples.iter().any(|&s| s.abs() >= AUDIBLE_THRESHOLD)
}

/// 判定一条分轨是否包含足够的有效声音，可供混音与历史写入前过滤。
pub fn has_audible_sound(result: &RecordResult) -> bool {
    result.audible_secs >= MIN_AUDIBLE_SECS
}

/// 删除全程静音的分轨文件：这类 Opus 只有容器头或 1 字节 DTX 包，
/// 播放器无法解码，留着只会让用户点开损坏文件。
fn discard_silent_track(result: &RecordResult) {
    let path = if !result.opus.is_empty() {
        &result.opus
    } else {
        &result.wav
    };
    if path.is_empty() {
        return;
    }
    match std::fs::remove_file(path) {
        Ok(()) => crate::log::info(&format!("丢弃静音分轨：{}", result.name)),
        Err(e) => crate::log::warn(&format!("删除静音分轨失败（{path}）：{e}")),
    }
}

/// 停止录音:置停止标志 → 停流(回调随之结束,通道断开)→ join 各 worker
/// (worker 收完残留并封口)→ 过滤静音分轨 → 汇总有效结果返回。
/// WAV / Opus 均为成品,无需再转录。
pub fn stop_and_finalize(app: &RecordingState) -> Vec<RecordResult> {
    app.stop.store(true, Ordering::Relaxed);
    let mut guard = match app.sessions.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let sessions = guard.take().unwrap_or_default();
    drop(guard);

    // 录制中因播放设备拔出而提前封口的分轨也一并交给上层写历史/混音。
    let mut results = match app.finished.lock() {
        Ok(mut g) => std::mem::take(&mut *g),
        Err(p) => std::mem::take(&mut *p.into_inner()),
    };
    results.extend(sessions.into_iter().map(|s| s.finish()));

    let total = results.len();
    let kept: Vec<RecordResult> = results
        .into_iter()
        .filter(|r| {
            if has_audible_sound(r) {
                true
            } else {
                discard_silent_track(r);
                false
            }
        })
        .collect();
    if kept.len() != total {
        crate::log::info(&format!("已忽略 {} 路静音分轨", total - kept.len()));
    }
    // 全程无声音时把空的会话目录也收掉，避免留下空文件夹。
    if kept.is_empty()
        && let Ok(mut entries) = std::fs::read_dir(&app.session_dir)
        && entries.next().is_none()
    {
        let _ = std::fs::remove_dir(&app.session_dir);
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 纯静音与极微弱底噪都不算有效声音；有明确采样时才认作可保存录音。
    #[test]
    fn silent_samples_are_not_audible() {
        assert!(!block_has_audible_sound(&[0.0; 480]));
        assert!(!block_has_audible_sound(&vec![0.0001; 480]));
        assert!(block_has_audible_sound(&[0.0, 0.02, 0.0]));
        let silent = RecordResult {
            name: "静音设备".into(),
            wav: String::new(),
            opus: String::new(),
            duration: 10.0,
            audible_secs: 0.0,
        };
        let audible = RecordResult {
            audible_secs: 0.2,
            ..silent.clone()
        };
        assert!(!has_audible_sound(&silent));
        assert!(has_audible_sound(&audible));
    }

    /// 交替的 6% / 14% 瞬时峰值经平滑后应保持在同一档位,不再频繁切换位数。
    #[test]
    fn peak_smoothing_avoids_digit_flicker() {
        let mut state = (0_u32, 0_u32);
        let mut displays = Vec::new();
        for i in 0..20 {
            let instant = if i % 2 == 0 { 6 } else { 14 };
            state = smooth_peak(state, instant);
            displays.push(state.1);
        }
        // 允许起始爬升阶段换 1~2 次档,稳定后不应再反复横跳。
        let steady = &displays[10..];
        assert!(
            steady.windows(2).all(|w| w[0] == w[1]),
            "实际显示序列：{displays:?}"
        );
        let (_, after_loud) = smooth_peak((10, 10), 80);
        assert!(after_loud >= 40, "真实音量抬升时应跟上：{after_loud}");
    }

    /// 手动联调：验证简洁模式只打开输出设备回环、不打开任何输入设备，
    /// 且无设备插拔时同步保持幂等。需要本机存在可用播放设备。
    #[test]
    #[ignore = "需要本机音频设备，仅在手动联调时运行"]
    fn all_outputs_excludes_inputs() {
        let dir = std::env::temp_dir().join(format!("ruvox_test_outputs_{}", std::process::id()));
        let dir_str = dir.to_string_lossy().into_owned();
        let state = start_recording_all_outputs(&dir_str, OutputFormat::Opus)
            .expect("应能打开至少一路输出回环");
        assert_eq!(state.sync_output_devices(), 0, "无设备插拔时不应新增路数");
        let results = stop_and_finalize(&state);
        assert!(!results.is_empty(), "应至少有一路分轨");
        for r in &results {
            assert!(r.name.starts_with("输出 ·"), "不应包含输入设备：{}", r.name);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
