//! 录制历史持久化:写入/读取 `%APPDATA%\ruvox\history.json`。
//!
//! 每条记录含文件名、路径、格式、时长、大小、日期等,供 UI 列表展示
//! 与点击打开对应文件。

use std::io::{BufReader, Read};
use std::path::Path;

use super::device::HistoryEntry;

const HISTORY_FILE: &str = "history.json";
const MAX_ENTRIES: usize = 200;

/// 历史配置文件完整路径(位于应用配置目录)。
fn history_path() -> Option<std::path::PathBuf> {
    super::config_dir()
        .ok()
        .map(|dir| Path::new(&dir).join(HISTORY_FILE).to_owned())
}

/// 判断一个已落盘录音是否包含可解码的有效音频。
///
/// 静音录制产生的 Opus 只有 OpusHead/OpusTags（约 96 字节）或全 1 字节 DTX 包，
/// 内置播放器与系统播放器都会判定为损坏；加载历史与点击播放前先做轻量校验，
/// 避免把这类文件展示给用户。逐页读取、找到第一个有效音频包即返回，不会全量载入大文件。
pub fn is_playable_recording(path: &str) -> bool {
    let Ok(file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    let lower = path.to_lowercase();
    let mut reader = BufReader::new(file);
    if lower.ends_with(".wav") {
        if meta.len() <= 44 {
            return false;
        }
        let mut head = [0_u8; 12];
        return reader.read_exact(&mut head).is_ok()
            && &head[0..4] == b"RIFF"
            && &head[8..12] == b"WAVE";
    }
    if !lower.ends_with(".opus") || meta.len() <= 27 {
        return false;
    }
    loop {
        let mut header = [0_u8; 27];
        if reader.read_exact(&mut header).is_err() {
            return false;
        }
        if &header[0..4] != b"OggS" {
            return false;
        }
        let nsegs = header[26] as usize;
        let mut segs = vec![0_u8; nsegs];
        if reader.read_exact(&mut segs).is_err() {
            return false;
        }
        let body_len: usize = segs.iter().map(|&s| s as usize).sum();
        let mut body = vec![0_u8; body_len];
        if reader.read_exact(&mut body).is_err() {
            return false;
        }
        // 跳过 BOS 页（OpusHead）与 OpusTags 元数据页，其余段表描述音频包。
        if header[5] & 0x02 == 0 {
            let mut offset = 0_usize;
            let mut packet_len = 0_usize;
            for &seg in &segs {
                packet_len += seg as usize;
                if seg < 255 {
                    let is_tags = body
                        .get(offset..offset.saturating_add(packet_len.min(8)))
                        .is_some_and(|p| p.starts_with(b"OpusTags"));
                    // Opus DTX 包固定 1 字节，不能算有效声音。
                    if packet_len > 1 && !is_tags {
                        return true;
                    }
                    offset += packet_len;
                    packet_len = 0;
                }
            }
        }
    }
}

/// 读取历史记录;文件不存在或解析失败时返回空列表。
/// 顺带过滤掉文件已丢失、截断或损坏（无有效音频）的条目，并回写清理后的列表。
pub fn load_history() -> Vec<HistoryEntry> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(entries) = serde_json::from_str::<Vec<HistoryEntry>>(&text) else {
        return Vec::new();
    };
    let total = entries.len();
    let valid: Vec<HistoryEntry> = entries
        .into_iter()
        .filter(|e| is_playable_recording(&e.path))
        .collect();
    if valid.len() != total {
        let _ = save_history(&valid);
    }
    valid
}

/// 覆盖写回历史记录(JSON,pretty)。
pub fn save_history(entries: &[HistoryEntry]) -> Result<(), String> {
    let path = history_path().ok_or("无法定位配置目录")?;
    let text = serde_json::to_string_pretty(entries).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| e.to_string())
}

/// 保留最近 `MAX_ENTRIES` 条,防止配置文件无限膨胀。
pub fn cap_entries(mut entries: Vec<HistoryEntry>) -> Vec<HistoryEntry> {
    if entries.len() > MAX_ENTRIES {
        entries.truncate(MAX_ENTRIES);
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造单页 Ogg（一页一个包），用于组装最小 Opus 文件。
    fn ogg_page(header_type: u8, seq: u32, payload: &[u8]) -> Vec<u8> {
        let mut page = Vec::with_capacity(27 + payload.len());
        page.extend_from_slice(b"OggS");
        page.push(0);
        page.push(header_type);
        page.extend_from_slice(&[0; 8]); // granule
        page.extend_from_slice(&1_u32.to_le_bytes()); // serial
        page.extend_from_slice(&seq.to_le_bytes()); // seq
        page.extend_from_slice(&[0; 4]); // crc
        page.push(1); // nsegs
        page.push(payload.len() as u8);
        page.extend_from_slice(payload);
        page
    }

    /// 构造最小 Ogg-Opus 文件：BOS 头页 + OpusTags 页 + 一个音频包页。
    fn ogg_with_packet(packet: Option<&[u8]>) -> Vec<u8> {
        let mut out = ogg_page(0x02, 0, b"OpusHead___________");
        out.extend(ogg_page(0x00, 1, b"OpusTags_____________"));
        if let Some(packet) = packet {
            out.extend(ogg_page(0x00, 2, packet));
        }
        out
    }

    /// 只有容器头 / OpusTags、全 DTX 包、以及截断文件都应判为不可播放。
    #[test]
    fn rejects_empty_dtx_and_broken_opus() {
        let dir = std::env::temp_dir().join(format!("ruvox_history_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let head_only = dir.join("head_only.opus");
        let dtx = dir.join("dtx.opus");
        let sound = dir.join("sound.opus");
        let broken = dir.join("broken.opus");
        std::fs::write(&head_only, ogg_with_packet(None)).unwrap();
        std::fs::write(&dtx, ogg_with_packet(Some(&[0x03]))).unwrap();
        std::fs::write(&sound, ogg_with_packet(Some(&[0x03, 0x11, 0x22]))).unwrap();
        std::fs::write(&broken, b"OggSshort").unwrap();
        assert!(!is_playable_recording(&head_only.to_string_lossy()));
        assert!(!is_playable_recording(&dtx.to_string_lossy()));
        assert!(is_playable_recording(&sound.to_string_lossy()));
        assert!(!is_playable_recording(&broken.to_string_lossy()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
