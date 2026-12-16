//! 文件粉碎：待粉碎列表、安全删除、历史记录与 JSON 持久化。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::WalkDir;

use crate::cleaner::CleanupProgressTracker;
use crate::utils::get_app_data_dir;

/// 单次添加路径时最多展开的文件数
const MAX_FILES_PER_ADD: usize = 5000;

#[derive(Clone, Serialize, Deserialize)]
pub struct ShredderFile {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    /// Unix 时间戳（毫秒）
    pub modified_time: i64,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ShredderHistoryItem {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size: u64,
    /// Unix 时间戳（毫秒）
    pub shredded_time: i64,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct ShredderState {
    pub files: Vec<ShredderFile>,
    pub history: Vec<ShredderHistoryItem>,
}

impl Default for ShredderState {
    fn default() -> Self {
        Self {
            files: Vec::new(),
            history: Vec::new(),
        }
    }
}

/// 读取状态。文件不存在时返回空状态；读取或解析失败时输出错误并返回空状态
/// （函数签名不返回 Result，无法向调用方传递错误）。
pub fn load() -> ShredderState {
    let path = match state_path() {
        Ok(path) => path,
        Err(e) => {
            eprintln!("获取粉碎状态路径失败: {}", e);
            return ShredderState::default();
        }
    };
    if !path.exists() {
        return ShredderState::default();
    }

    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(e) => {
            eprintln!("读取 shredder.json 失败: {}", e);
            return ShredderState::default();
        }
    };
    match serde_json::from_str::<ShredderState>(&content) {
        Ok(state) => state,
        Err(e) => {
            eprintln!("解析 shredder.json 失败: {}", e);
            ShredderState::default()
        }
    }
}

/// 添加待粉碎路径。文件直接加入，目录递归展开为文件列表（不加入目录本身）。
/// 不存在的路径和符号链接会被拒绝。
pub fn add_paths(paths: Vec<String>) -> Result<ShredderState, String> {
    let mut state = load();
    let current_dir = std::env::current_dir().map_err(|e| format!("无法获取当前目录: {}", e))?;
    let mut seen: HashSet<String> = state.files.iter().map(|file| file.path.clone()).collect();

    for raw in paths {
        if state.files.len() >= MAX_FILES_PER_ADD {
            break;
        }

        let path = PathBuf::from(&raw);
        let absolute = if path.is_absolute() {
            path
        } else {
            current_dir.join(path)
        };
        let metadata = std::fs::symlink_metadata(&absolute)
            .map_err(|e| format!("路径不存在或无法访问: {} ({})", raw, e))?;
        if metadata.file_type().is_symlink() {
            return Err(format!("不支持符号链接: {}", raw));
        }

        if metadata.is_dir() {
            for entry in WalkDir::new(&absolute)
                .follow_links(false)
                .into_iter()
                .filter_map(|result| result.ok())
            {
                if state.files.len() >= MAX_FILES_PER_ADD {
                    break;
                }
                if !entry.file_type().is_file() || entry.file_type().is_symlink() {
                    continue;
                }
                if let Some(file) = file_from_path(entry.path()) {
                    if seen.insert(file.path.clone()) {
                        state.files.push(file);
                    }
                }
            }
        } else if metadata.is_file() {
            if let Some(file) = file_from_path(&absolute) {
                if seen.insert(file.path.clone()) {
                    state.files.push(file);
                }
            }
        }
    }

    save_state(&state)?;
    Ok(state)
}

/// 按 id 从待粉碎列表移除（不涉及磁盘上的文件）
pub fn remove_path(id: &str) -> Result<ShredderState, String> {
    let mut state = load();
    let before = state.files.len();
    state.files.retain(|file| file.id != id);
    if state.files.len() == before {
        return Err(format!("未找到待移除的文件: {}", id));
    }
    save_state(&state)?;
    Ok(state)
}

/// 清空粉碎历史
pub fn clear_history() -> Result<ShredderState, String> {
    let mut state = load();
    state.history.clear();
    save_state(&state)?;
    Ok(state)
}

/// 按 id 粉碎文件，返回 (新状态, 成功数, 释放字节数)。
///
/// 使用 `secure_delete_file(path, 3)` 安全覆写，不使用回收站。
/// 成功的文件从 `files` 移入 `history`；失败的文件保留在 `files`，同时写入失败历史。
pub fn shred(
    ids: Vec<String>,
    progress: &CleanupProgressTracker,
) -> Result<(ShredderState, u64, u64), String> {
    let mut state = load();
    progress.reset();
    progress.set_cleaning(true);
    progress.set_total(ids.len() as u64);

    let mut success_count = 0u64;
    let mut released_size = 0u64;

    for id in ids {
        let index = match state.files.iter().position(|file| file.id == id) {
            Some(index) => index,
            None => {
                progress.increment_processed();
                continue;
            }
        };
        let file = state.files[index].clone();
        progress.set_current_file(file.path.clone());

        let result = crate::cleaner::secure_delete_file(Path::new(&file.path), 3);
        let history_item = ShredderHistoryItem {
            id: Uuid::new_v4().to_string(),
            name: file.name.clone(),
            path: file.path.clone(),
            size: file.size,
            shredded_time: now_millis(),
            success: result.is_ok(),
            error: result.as_ref().err().map(|error| error.to_string()),
        };

        match result {
            Ok(()) => {
                state.files.remove(index);
                success_count += 1;
                released_size += file.size;
                progress.add_released_size(file.size);
                state.history.push(history_item);
            }
            Err(_) => {
                state.history.push(history_item);
            }
        }
        progress.increment_processed();
    }

    progress.set_cleaning(false);
    save_state(&state)?;
    Ok((state, success_count, released_size))
}

fn state_path() -> Result<PathBuf, String> {
    let dir = get_app_data_dir().map_err(|e| format!("无法获取应用数据目录: {}", e))?;
    Ok(dir.join("shredder.json"))
}

fn save_state(state: &ShredderState) -> Result<(), String> {
    let path = state_path()?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("无法创建应用数据目录: {}", e))?;
    }
    let content =
        serde_json::to_string_pretty(state).map_err(|e| format!("序列化粉碎状态失败: {}", e))?;
    std::fs::write(&path, content).map_err(|e| format!("写入 shredder.json 失败: {}", e))?;
    Ok(())
}

fn file_from_path(path: &Path) -> Option<ShredderFile> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    let name = path.file_name()?.to_string_lossy().to_string();
    let modified_time = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0);

    Some(ShredderFile {
        id: Uuid::new_v4().to_string(),
        name,
        path: path.to_string_lossy().to_string(),
        size: metadata.len(),
        modified_time,
    })
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
