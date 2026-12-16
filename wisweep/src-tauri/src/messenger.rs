//! 微信 / QQ 专清后端。
//!
//! 只做真实目录扫描与真实文件清理：
//! - 扫描用户目录下常见的微信、QQ 数据根目录；
//! - 按目录名与扩展名把文件归入视频、图片、接收文件、缓存、日志、朋友圈、语音；
//! - 聊天视频 / 图片按修改时间生成 `YYYY年M月` 分组；
//! - 清理时仅删除明确列出的文件，并做存在性、符号链接与根目录范围校验。

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::{Datelike, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::{DirEntry, WalkDir};

use crate::cleaner::{
    is_file_locked, move_to_recycle_bin, secure_delete_file, CleanupProgressTracker,
};
use crate::models::{CleanupItem, CleanupMode, CleanupResult, FailedCleanupItem};

/// 每类最多保留的文件数，避免海量小文件导致界面卡死。
const MAX_FILES_PER_CATEGORY: usize = 500;
/// 目录遍历深度上限。
const MAX_WALK_DEPTH: usize = 12;

/// 聊天软件类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessengerKind {
    Wechat,
    Qq,
}

/// 可清理的聊天文件分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessengerCategory {
    ChatVideo,
    ChatImage,
    ReceivedFile,
    Cache,
    Log,
    Moments,
    Voice,
}

/// 单个可清理文件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessengerFile {
    pub id: String,
    pub path: String,
    pub name: String,
    pub size: u64,
    /// Unix 时间戳（毫秒）。
    pub modified_time: i64,
    pub category: MessengerCategory,
    /// 仅聊天视频 / 图片有值，格式 `YYYY年M月`。
    pub group: Option<String>,
}

/// 分析结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MessengerAnalysis {
    pub id: String,
    pub kind: MessengerKind,
    /// 实际存在的扫描根目录；一个都不存在时为空字符串。
    pub root: String,
    pub files: Vec<MessengerFile>,
    pub total_size: u64,
}

/// 扫描指定聊天软件的真实数据目录。
///
/// 目录不存在时返回 `root` 为空、`files` 为空的分析结果，不生成任何假数据。
pub fn analyze(kind: MessengerKind) -> Result<MessengerAnalysis, String> {
    let roots: Vec<PathBuf> = messenger_roots(kind)
        .into_iter()
        .filter(|path| path.is_dir())
        .collect();

    if roots.is_empty() {
        return Ok(MessengerAnalysis {
            id: Uuid::new_v4().to_string(),
            kind,
            root: String::new(),
            files: Vec::new(),
            total_size: 0,
        });
    }

    let root = roots
        .first()
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_default();

    let mut buckets: HashMap<MessengerCategory, Vec<MessengerFile>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut total_size = 0u64;

    for scan_root in &roots {
        let walker = WalkDir::new(scan_root)
            .max_depth(MAX_WALK_DEPTH)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| is_walkable(entry));

        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }

            let path = entry.path();
            let key = path_key(path);
            if !seen.insert(key) {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let modified_time = modified_time_millis(metadata.modified());
            let Some((category, group)) = classify_file(path, modified_time) else {
                continue;
            };

            let bucket = buckets.entry(category).or_default();
            if bucket.len() >= MAX_FILES_PER_CATEGORY {
                continue;
            }

            let name = path
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_default();
            let size = metadata.len();
            total_size = total_size.saturating_add(size);
            bucket.push(MessengerFile {
                id: Uuid::new_v4().to_string(),
                path: path.to_string_lossy().to_string(),
                name,
                size,
                modified_time,
                category,
                group,
            });
        }
    }

    let mut files: Vec<MessengerFile> = buckets.into_values().flatten().collect();
    files.sort_by(|a, b| {
        (a.category as u8)
            .cmp(&(b.category as u8))
            .then_with(|| b.modified_time.cmp(&a.modified_time))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(MessengerAnalysis {
        id: Uuid::new_v4().to_string(),
        kind,
        root,
        files,
        total_size,
    })
}

/// 仅清理调用方明确列出的文件。
///
/// 每个文件都会重新校验：必须是真实文件、非符号链接、位于微信 / QQ 分析根目录内。
pub fn cleanup(
    files: &[MessengerFile],
    mode: CleanupMode,
    progress: &CleanupProgressTracker,
) -> CleanupResult {
    progress.reset();
    progress.set_cleaning(true);
    progress.set_total(files.len() as u64);

    let mut result = CleanupResult::new(Uuid::new_v4(), mode);
    let allowed_roots = all_messenger_roots();

    for file in files {
        progress.set_current_file(file.path.clone());
        let path = PathBuf::from(&file.path);

        if !is_safe_messenger_file(&path, &allowed_roots) {
            result.failed_items.push(FailedCleanupItem {
                path,
                size: file.size,
                reason: "文件不存在、是符号链接，或不位于微信/QQ分析目录范围内".to_string(),
            });
            result.failed_count += 1;
            progress.increment_processed();
            continue;
        }

        if is_file_locked(&path) {
            result.failed_items.push(FailedCleanupItem {
                path,
                size: file.size,
                reason: "文件正在被使用".to_string(),
            });
            result.failed_count += 1;
            progress.increment_processed();
            continue;
        }

        let delete_result = match mode {
            CleanupMode::RecycleBin => move_to_recycle_bin(&path),
            CleanupMode::Permanent => {
                std::fs::remove_file(&path).map_err(|e| anyhow::anyhow!("删除文件失败: {}", e))
            }
            CleanupMode::SecureWipe => secure_delete_file(&path, 3),
        };

        match delete_result {
            Ok(()) => {
                result.success_items.push(CleanupItem {
                    path,
                    size: file.size,
                    cleanup_time: Utc::now().timestamp_millis(),
                });
                result.success_count += 1;
                result.released_size = result.released_size.saturating_add(file.size);
                progress.add_released_size(file.size);
            }
            Err(error) => {
                result.failed_items.push(FailedCleanupItem {
                    path,
                    size: file.size,
                    reason: error.to_string(),
                });
                result.failed_count += 1;
            }
        }

        progress.increment_processed();
    }

    progress.set_cleaning(false);
    result
}

/// 用户主目录：Windows 优先 USERPROFILE，Unix 使用 HOME。
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

/// 常见微信 / QQ 数据根目录（Windows 与 Unix 下的对应位置）。
fn messenger_roots(kind: MessengerKind) -> Vec<PathBuf> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };

    match kind {
        MessengerKind::Wechat => vec![
            home.join("Documents").join("WeChat Files"),
            home.join("AppData").join("Roaming").join("Tencent").join("WeChat"),
            home.join(".config").join("Tencent").join("WeChat"),
        ],
        MessengerKind::Qq => vec![
            home.join("Documents").join("Tencent Files"),
            home.join("AppData").join("Roaming").join("Tencent").join("QQ"),
            home.join(".config").join("Tencent").join("QQ"),
        ],
    }
}

/// 清理时用于校验的允许根目录（微信 + QQ 的全部候选位置）。
fn all_messenger_roots() -> Vec<PathBuf> {
    let mut roots = messenger_roots(MessengerKind::Wechat);
    roots.extend(messenger_roots(MessengerKind::Qq));
    roots
}

fn is_walkable(entry: &DirEntry) -> bool {
    if entry.depth() == 0 {
        return true;
    }
    if entry.file_type().is_symlink() {
        return false;
    }
    !entry.file_name().to_string_lossy().starts_with('.')
}

/// 按目录名优先、扩展名兜底进行分类，并生成聊天图片 / 视频的月份分组。
fn classify_file(path: &Path, modified_time: i64) -> Option<(MessengerCategory, Option<String>)> {
    let extension = path
        .extension()
        .map(|ext| ext.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    // 数据库 / 配置 / 可执行文件属于程序运行数据，不纳入可清理列表。
    if matches!(
        extension.as_str(),
        "db" | "sqlite" | "sqlite3" | "ini" | "exe" | "dll" | "sys"
    ) {
        return None;
    }

    let directories: Vec<String> = path
        .parent()
        .into_iter()
        .flat_map(|parent| parent.components())
        .filter_map(|component| match component {
            Component::Normal(value) => Some(value.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();

    let category = classify_by_directory(&directories)
        .or_else(|| classify_by_extension(&extension))?;

    let group = match category {
        MessengerCategory::ChatVideo | MessengerCategory::ChatImage => {
            Some(month_group(modified_time))
        }
        _ => None,
    };

    Some((category, group))
}

fn classify_by_directory(directories: &[String]) -> Option<MessengerCategory> {
    let matches = |keywords: &[&str]| -> bool {
        directories
            .iter()
            .any(|dir| keywords.iter().any(|keyword| dir.contains(*keyword)))
    };

    // 缓存 / 日志 / 朋友圈优先，避免其中的图片、视频被误归为聊天媒体。
    if matches(&["moment", "朋友圈", "sns"]) {
        return Some(MessengerCategory::Moments);
    }
    if matches(&["log", "日志"]) {
        return Some(MessengerCategory::Log);
    }
    if matches(&["cache", "缓存"]) {
        return Some(MessengerCategory::Cache);
    }
    if matches(&["recv", "received", "download", "接收"]) {
        return Some(MessengerCategory::ReceivedFile);
    }
    if matches(&["voice", "audio", "语音"]) {
        return Some(MessengerCategory::Voice);
    }
    if matches(&["video", "视频", "movie"]) {
        return Some(MessengerCategory::ChatVideo);
    }
    if matches(&["image", "img", "photo", "图片"]) {
        return Some(MessengerCategory::ChatImage);
    }
    None
}

fn classify_by_extension(extension: &str) -> Option<MessengerCategory> {
    match extension {
        "mp4" | "avi" | "mov" | "mkv" | "wmv" | "flv" | "webm" | "3gp" | "m4v" => {
            Some(MessengerCategory::ChatVideo)
        }
        "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "heic" => {
            Some(MessengerCategory::ChatImage)
        }
        "amr" | "silk" | "mp3" | "wav" | "aac" | "m4a" | "ogg" | "wma" => {
            Some(MessengerCategory::Voice)
        }
        "log" | "etl" | "dmp" => Some(MessengerCategory::Log),
        "pdf" | "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "txt" | "csv" | "zip"
        | "rar" | "7z" => Some(MessengerCategory::ReceivedFile),
        _ => None,
    }
}

/// 生成 `YYYY年M月` 分组标签。
fn month_group(modified_time_millis: i64) -> String {
    let seconds = modified_time_millis.div_euclid(1000);
    match Utc.timestamp_opt(seconds, 0).single() {
        Some(date) => format!("{}年{}月", date.year(), date.month()),
        None => "未知时间".to_string(),
    }
}

fn modified_time_millis(time: std::io::Result<SystemTime>) -> i64 {
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 二次安全校验：真实文件、非符号链接、不在系统目录、位于某个分析根目录下。
fn is_safe_messenger_file(path: &Path, allowed_roots: &[PathBuf]) -> bool {
    if !path.is_file() {
        return false;
    }
    if std::fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(true)
    {
        return false;
    }
    if is_forbidden_path(path) {
        return false;
    }

    // canonicalize 会解析路径中的符号链接，确保没有经由链接跳出允许范围。
    let Ok(canonical) = path.canonicalize() else {
        return false;
    };
    allowed_roots.iter().any(|root| {
        root.canonicalize()
            .map(|root| is_within(&canonical, &root))
            .unwrap_or(false)
    })
}

fn is_forbidden_path(path: &Path) -> bool {
    let key = path_key(path);
    [
        "\\windows\\system32",
        "\\windows\\winsxs",
        "\\program files\\",
        "\\program files (x86)\\",
        "\\wisweep\\",
        "\\wisweep.db",
    ]
    .iter()
    .any(|part| key.contains(part))
}

fn is_within(path: &Path, root: &Path) -> bool {
    let path_value = path_key(path);
    let root_value = path_key(root);
    if path_value == root_value {
        return true;
    }
    let separator = if cfg!(windows) { '\\' } else { '/' };
    path_value.starts_with(&format!(
        "{}{}",
        root_value.trim_end_matches(separator),
        separator
    ))
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut result = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

fn path_key(path: &Path) -> String {
    let normalized = normalize_path(path);
    #[cfg(windows)]
    {
        normalized.to_string_lossy().replace('/', "\\").to_lowercase()
    }
    #[cfg(not(windows))]
    {
        normalized.to_string_lossy().to_lowercase()
    }
}
