//! 音频采集与编码对外 API。
//!
//! 按架构文档拆分为若干子模块,此处只做转发,保持对外接口稳定:
//!
//! - `device`:设备枚举
//! - `config`:录制配置
//! - `capture`:可插拔采集源
//! - `encode`:可插拔编码器(含 Opus 后端选择)
//! - `pipeline`:实时录制管线 / 录制状态
//! - `mix`:多设备分轨混音(停止后合成单文件)
//! - `resample`:重采样
//! - `history`:录制历史持久化
//! - `player`:内置录音回放（rgpui-audio）

pub mod capture;
pub mod config;
pub mod device;
pub mod encode;
pub mod history;
pub mod mix;
pub mod pipeline;
pub mod player;
pub mod resample;

pub use config::{CaptureSource, OutputFormat, Settings, load_settings, save_settings};
pub use device::{
    DeviceInfo, HistoryEntry, RecordResult, config_dir, list_devices, recordings_dir,
};
pub use history::{load_history, save_history};
pub use mix::mix_session;
pub use pipeline::{
    RecordingState, start_recording, start_recording_all_inputs, start_recording_all_outputs,
    stop_and_finalize,
};
pub use player::{BuiltInPlayer, PlaybackState};
