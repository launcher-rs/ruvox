//! 内置录音回放：基于 `rgpui-audio` 的 cpal 后端在应用内直接播放历史录音。
//!
//! 以往点击「播放」会唤起系统默认播放器；这里改用 rgpui 家族音频运行时，
//! 通过 `ruzora-audio` 解码本应用产出的 Ogg-Opus / WAV，再由 cpal 输出到声卡。
//! 输出后端按需创建（首次播放才占用声卡），同一时刻只保留一条语音，
//! 播放结束或切换文件时及时卸载资源、回收解码状态。

use std::path::Path;

use rgpui_audio::{AudioBackend, AudioSourceId, CpalRuzoraBackend, PlaybackParams, VoiceId};

/// 内置播放器的当前状态。
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum PlaybackState {
    /// 未在播放。
    #[default]
    Idle,
    /// 正在播放。
    Playing,
    /// 已暂停（可通过 `toggle_pause` 继续）。
    Paused,
}

/// 应用内单轨播放器，供界面按钮与定时器共享。
pub struct BuiltInPlayer {
    /// 懒初始化的真实输出后端；为 None 时表示尚未打开声卡。
    backend: Option<CpalRuzoraBackend>,
    /// 当前注册的资源键（规范化后的文件路径）。
    source: Option<AudioSourceId>,
    /// 当前语音句柄。
    voice: Option<VoiceId>,
    /// 调用方传入的原始文件路径（供界面与历史记录逐字比对高亮）。
    path: Option<String>,
    /// 是否处于暂停态。
    paused: bool,
}

impl Default for BuiltInPlayer {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltInPlayer {
    /// 创建空播放器，不打开任何音频设备。
    pub fn new() -> Self {
        Self {
            backend: None,
            source: None,
            voice: None,
            path: None,
            paused: false,
        }
    }

    /// 确保输出后端已初始化；失败时返回可读原因，由上层决定是否回退系统播放器。
    fn ensure_backend(&mut self) -> Result<&mut CpalRuzoraBackend, String> {
        if self.backend.is_none() {
            // 首次播放才打开默认输出设备，避免应用启动即占用声卡、影响回环录制枚举。
            let backend =
                CpalRuzoraBackend::new().map_err(|e| format!("内置播放器初始化失败：{e}"))?;
            crate::log::info(&format!(
                "内置播放器已就绪：{} Hz / {} 声道",
                backend.sample_rate(),
                backend.channels()
            ));
            self.backend = Some(backend);
        }
        self.backend
            .as_mut()
            .ok_or_else(|| "内置播放器后端不可用".to_string())
    }

    /// 播放指定本地录音；会先停止上一条语音并释其资源。
    ///
    /// 返回 `Err` 时界面可降级为系统默认播放器打开该文件。
    pub fn play(&mut self, path: &str) -> Result<(), String> {
        // 规范化路径作为资源键，避免同一文件因相对/绝对路径重复注册。
        let canonical = Path::new(path)
            .canonicalize()
            .map_err(|e| format!("录音文件不可访问：{e}"))?
            .to_string_lossy()
            .into_owned();
        self.stop();

        let backend = self.ensure_backend()?;
        let id = AudioSourceId::new(canonical.clone());
        // register_file 会立即打开并解析容器头，损坏或不支持的格式在此就能报错。
        backend
            .register_file(id.clone(), &canonical)
            .map_err(|e| format!("无法解码该录音：{e}"))?;
        let voice = match backend.play(&id, PlaybackParams::default()) {
            Ok(voice) => voice,
            Err(e) => {
                let _ = backend.force_unregister(&id);
                return Err(format!("内置播放失败：{e}"));
            }
        };
        self.source = Some(id);
        self.voice = Some(voice);
        self.path = Some(path.to_string());
        self.paused = false;
        crate::log::info(&format!("内置播放开始：{path}"));
        Ok(())
    }

    /// 停止当前语音并卸载资源；没有活跃语音时是安全 no-op。
    pub fn stop(&mut self) {
        if let Some(backend) = self.backend.as_mut() {
            if let Some(voice) = self.voice.take() {
                backend.stop(voice);
                // 排空自然结束事件，避免 rgpui-audio 内部队列长期累积。
                let _ = backend.take_finished();
            }
            if let Some(source) = self.source.take() {
                let _ = backend.force_unregister(&source);
            }
        }
        self.path = None;
        self.paused = false;
    }

    /// 切换暂停 / 继续；返回切换后的状态。
    pub fn toggle_pause(&mut self) -> PlaybackState {
        if let (Some(backend), Some(voice)) = (self.backend.as_ref(), self.voice) {
            self.paused = !self.paused;
            backend.set_voice_paused(voice, self.paused);
        }
        self.state()
    }

    /// 定时轮询：语音自然结束后清理状态，让界面恢复「播放」按钮。
    pub fn tick(&mut self) {
        let Some(backend) = self.backend.as_mut() else {
            return;
        };
        let _ = backend.take_finished();
        if let Some(voice) = self.voice
            && backend.voice_is_finished(voice)
        {
            crate::log::info("内置播放结束");
            self.stop();
        }
    }

    /// 当前播放状态。
    pub fn state(&self) -> PlaybackState {
        if self.voice.is_none() {
            PlaybackState::Idle
        } else if self.paused {
            PlaybackState::Paused
        } else {
            PlaybackState::Playing
        }
    }

    /// 当前正在播放（或暂停）的文件路径。
    pub fn active_path(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// 是否有活跃语音（供定时器决定是否刷新进度）。
    pub fn is_active(&self) -> bool {
        self.voice.is_some()
    }

    /// 当前播放位置（秒）；语音已结束时返回 `None`。
    pub fn position(&self) -> Option<f64> {
        match (self.backend.as_ref(), self.voice) {
            (Some(backend), Some(voice)) => backend.voice_position(voice),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 空播放器应处于 Idle，停止与轮询都是安全 no-op。
    #[test]
    fn empty_player_is_safe_noop() {
        let mut player = BuiltInPlayer::new();
        assert_eq!(player.state(), PlaybackState::Idle);
        assert_eq!(player.active_path(), None);
        assert_eq!(player.position(), None);
        player.tick();
        player.stop();
        assert_eq!(player.toggle_pause(), PlaybackState::Idle);
    }
}
