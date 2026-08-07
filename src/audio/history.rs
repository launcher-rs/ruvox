//! 录制历史持久化:写入/读取 `%APPDATA%\record_rs\history.json`。
//!
//! 每条记录含文件名、路径、格式、时长、大小、日期等,供 UI 列表展示
//! 与点击打开对应文件。

use std::path::Path;

use super::device::HistoryEntry;

const HISTORY_FILE: &str = "history.json";
const MAX_ENTRIES: usize = 200;

/// 历史配置文件完整路径(位于应用配置目录)。
fn history_path() -> Option<std::path::PathBuf> {
    super::config_dir().ok().map(|dir| {
        Path::new(&dir)
            .join(HISTORY_FILE)
            .to_owned()
    })
}

/// 读取历史记录;文件不存在或解析失败时返回空列表。
pub fn load_history() -> Vec<HistoryEntry> {
    let Some(path) = history_path() else {
        return Vec::new();
    };
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Vec::new(),
    }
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
