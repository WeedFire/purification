//! 大文件专清与重复文件专清的后端逻辑。
//!
//! 分析阶段真实扫描传入的路径（未传入时默认扫描用户常用目录），
//! 清理/移动阶段只处理调用方显式传入的文件，不触碰目录。

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::{DirEntry, WalkDir};

use crate::cleaner::{move_to_recycle_bin, secure_delete_file, CleanupProgressTracker};
use crate::models::{CleanupItem, CleanupMode, CleanupResult, FailedCleanupItem};

const LARGE_FILE_THRESHOLD: u64 = 100 * 1024 * 1024; // 100 MB
const DUPLICATE_MIN_SIZE: u64 = 10 * 1024 * 1024; // 10 MB
const MAX_WALK_DEPTH: usize = 10;
const MAX_SCAN_FILES: usize = 50_000;
const MAX_LARGE_FILES: usize = 500;
const MAX_DUPLICATE_FILES: usize = 5_000;
const MAX_DUPLICATE_GROUPS: usize = 200;
const SAMPLE_SIZE: usize = 64 * 1024;
const COPY_BUFFER_SIZE: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileToolCategory {
    Video,
    Music,
    Document,
    Image,
    Archive,
    Installer,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolFile {
    pub id: String,
    pub path: String,
    pub name: String,
    pub size: u64,
    pub modified_time: i64,
    pub category: FileToolCategory,
    pub group_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LargeFileAnalysis {
    pub id: String,
    pub files: Vec<ToolFile>,
    pub total_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateGroup {
    pub id: String,
    pub files: Vec<ToolFile>,
    pub wasted_size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DuplicateAnalysis {
    pub id: String,
    pub groups: Vec<DuplicateGroup>,
    pub total_wasted_size: u64,
    pub total_files: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MoveResult {
    pub moved_count: u64,
    pub failed_count: u64,
    pub moved_size: u64,
    pub failures: Vec<(String, String)>,
}

/// 分析大文件：真实扫描 `paths`，只返回 >=100MB 的文件，按大小降序。
/// `paths` 为空时扫描用户目录下的 Downloads/Desktop/Documents/Pictures/Videos/Music。
pub fn analyze_large_files(paths: Vec<String>) -> Result<LargeFileAnalysis, String> {
    let mut files = Vec::new();

    for path in collect_files(paths) {
        let Ok(metadata) = fs::metadata(&path) else { continue };
        if !metadata.is_file() || metadata.len() < LARGE_FILE_THRESHOLD {
            continue;
        }
        let size = metadata.len();
        files.push(build_tool_file(&path, &metadata, size, None));
    }

    files.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    files.truncate(MAX_LARGE_FILES);

    let total_size = files
        .iter()
        .fold(0u64, |acc, f| acc.saturating_add(f.size));

    Ok(LargeFileAnalysis {
        id: Uuid::new_v4().to_string(),
        files,
        total_size,
    })
}

/// 分析重复文件：先按大小分组（>=10MB），再用 blake3 采样 + 全文件校验确认。
/// 每组至少 2 个文件，按 wasted_size 降序，组 id 由内容哈希生成因而稳定。
/// 智能勾选由前端处理，这里只返回分组数据。
pub fn analyze_duplicates(paths: Vec<String>) -> Result<DuplicateAnalysis, String> {
    // 1) 按大小分组。
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for path in collect_files(paths) {
        if let Ok(metadata) = fs::metadata(&path) {
            let size = metadata.len();
            if size >= DUPLICATE_MIN_SIZE {
                by_size.entry(size).or_default().push(path);
            }
        }
    }

    // 只保留至少 2 个文件的大小组，限制参与哈希的文件总量避免开销失控。
    let mut candidates: Vec<(u64, Vec<PathBuf>)> = by_size
        .into_iter()
        .filter(|(_, group)| group.len() >= 2)
        .collect();
    candidates.sort_by(|a, b| b.0.cmp(&a.0));

    let mut remaining = MAX_DUPLICATE_FILES;
    let mut limited: Vec<(u64, Vec<PathBuf>)> = Vec::new();
    for (size, group) in candidates {
        if remaining == 0 {
            break;
        }
        let take = group.len().min(remaining);
        remaining -= take;
        limited.push((size, group.into_iter().take(take).collect()));
    }

    let mut groups: Vec<DuplicateGroup> = Vec::new();

    for (size, sized_group) in limited {
        // 2) 小范围采样（首尾各 64KB），快速排除内容不同的同大小文件。
        let mut by_sample: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for path in sized_group {
            if let Some(sample) = sample_hash(&path) {
                by_sample.entry(sample).or_default().push(path);
            }
        }

        for sample_group in by_sample.into_values().filter(|v| v.len() >= 2) {
            // 3) 采样一致的文件再做全文件 blake3 校验。
            let mut by_full: HashMap<String, Vec<PathBuf>> = HashMap::new();
            for path in sample_group {
                if let Some(full) = hash_file(&path) {
                    by_full.entry(full).or_default().push(path);
                }
            }

            for (full_hash, dup_paths) in by_full.into_iter().filter(|(_, v)| v.len() >= 2) {
                let group_id = format!("dup-{}", full_hash);
                let mut tool_files = Vec::new();
                for path in dup_paths {
                    if let Ok(metadata) = fs::metadata(&path) {
                        tool_files.push(build_tool_file(
                            &path,
                            &metadata,
                            size,
                            Some(group_id.clone()),
                        ));
                    }
                }
                if tool_files.len() < 2 {
                    continue;
                }
                let wasted_size = size.saturating_mul((tool_files.len() - 1) as u64);
                groups.push(DuplicateGroup {
                    id: group_id,
                    files: tool_files,
                    wasted_size,
                });
            }
        }
    }

    groups.sort_by(|a, b| {
        b.wasted_size
            .cmp(&a.wasted_size)
            .then_with(|| a.id.cmp(&b.id))
    });
    groups.truncate(MAX_DUPLICATE_GROUPS);

    let total_files = groups
        .iter()
        .fold(0u64, |acc, g| acc.saturating_add(g.files.len() as u64));
    let total_wasted_size = groups
        .iter()
        .fold(0u64, |acc, g| acc.saturating_add(g.wasted_size));

    Ok(DuplicateAnalysis {
        id: Uuid::new_v4().to_string(),
        groups,
        total_wasted_size,
        total_files,
    })
}

/// 删除调用方显式传入的文件（只删文件，不删目录）。
/// 调用方负责保证 `files` 来自对应的分析结果；这里按传入的文件逐个处理。
pub fn delete_tool_files(
    files: &[ToolFile],
    mode: CleanupMode,
    progress: &CleanupProgressTracker,
) -> CleanupResult {
    progress.reset();
    progress.set_cleaning(true);
    progress.set_total(files.len() as u64);

    let mut result = CleanupResult::new(Uuid::new_v4(), mode);

    for file in files {
        progress.set_current_file(file.name.clone());
        let path = PathBuf::from(&file.path);

        if let Err(reason) = validate_exact_file(&path) {
            result.failed_items.push(FailedCleanupItem {
                path,
                size: file.size,
                reason,
            });
            result.failed_count += 1;
            progress.increment_processed();
            continue;
        }

        let outcome = match mode {
            CleanupMode::RecycleBin => move_to_recycle_bin(&path)
                .map_err(|e| format!("移至回收站失败: {}", e)),
            CleanupMode::Permanent => {
                fs::remove_file(&path).map_err(|e| format!("删除文件失败: {}", e))
            }
            CleanupMode::SecureWipe => secure_delete_file(&path, 3)
                .map_err(|e| format!("安全擦除失败: {}", e)),
        };

        match outcome {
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
            Err(reason) => {
                result.failed_items.push(FailedCleanupItem {
                    path,
                    size: file.size,
                    reason,
                });
                result.failed_count += 1;
            }
        }
        progress.increment_processed();
    }

    progress.set_cleaning(false);
    result
}

/// 移动调用方显式传入的文件到 `target_dir`，支持跨盘（复制 -> 校验 -> 删除源文件）。
/// 目标文件名冲突时追加时间戳；目标目录不能是任一源文件所在目录或其子目录。
pub fn move_tool_files(
    files: &[ToolFile],
    target_dir: &str,
    progress: &CleanupProgressTracker,
) -> Result<MoveResult, String> {
    progress.reset();
    progress.set_cleaning(true);
    progress.set_total(files.len() as u64);

    let outcome = (|| -> Result<MoveResult, String> {
        if target_dir.trim().is_empty() {
            return Err("目标目录不能为空".to_string());
        }
        let target = PathBuf::from(target_dir);
        if target.exists() && !target.is_dir() {
            return Err("目标路径不是目录".to_string());
        }
        if !target.exists() {
            fs::create_dir_all(&target)
                .map_err(|e| format!("创建目标目录失败: {}", e))?;
        }
        let target_key = canonical_key(&target);

        let mut result = MoveResult::default();

        for file in files {
            progress.set_current_file(file.name.clone());
            let source = PathBuf::from(&file.path);

            if let Err(reason) = validate_exact_file(&source) {
                result.failed_count += 1;
                result.failures.push((file.path.clone(), reason));
                progress.increment_processed();
                continue;
            }

            // 禁止移动到源文件所在目录或其子目录。
            if let Some(parent) = source.parent() {
                let parent_key = canonical_key(parent);
                if target_key == parent_key || is_within_key(&target_key, &parent_key) {
                    result.failed_count += 1;
                    result.failures.push((
                        file.path.clone(),
                        "目标目录不能是源文件所在目录或其子目录".to_string(),
                    ));
                    progress.increment_processed();
                    continue;
                }
            }

            let file_name = source
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| file.name.clone());
            let dest = unique_target_path(&target, &file_name);

            match copy_verified(&source, &dest) {
                Ok(()) => {
                    if let Err(e) = fs::remove_file(&source) {
                        // 源文件未能删除则回滚复制，保持原状。
                        let _ = fs::remove_file(&dest);
                        result.failed_count += 1;
                        result.failures.push((
                            file.path.clone(),
                            format!("复制成功但删除源文件失败: {}", e),
                        ));
                    } else {
                        result.moved_count += 1;
                        result.moved_size = result.moved_size.saturating_add(file.size);
                        progress.add_released_size(file.size);
                    }
                }
                Err(reason) => {
                    let _ = fs::remove_file(&dest);
                    result.failed_count += 1;
                    result.failures.push((file.path.clone(), reason));
                }
            }
            progress.increment_processed();
        }

        Ok(result)
    })();

    progress.set_cleaning(false);
    outcome
}

// ---------- 扫描 ----------

/// 未指定路径时默认扫描的用户目录。
fn default_scan_paths() -> Vec<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let Some(home) = home else { return Vec::new() };

    ["Downloads", "Desktop", "Documents", "Pictures", "Videos", "Music"]
        .iter()
        .map(|name| home.join(name))
        .filter(|p| p.exists())
        .collect()
}

fn is_skippable_entry(entry: &DirEntry) -> bool {
    if entry.file_type().is_symlink() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    name.starts_with('.') || name.eq_ignore_ascii_case("node_modules")
}

/// 收集待分析的文件路径：限制深度与数量，去除重复路径，不跟随符号链接。
fn collect_files(paths: Vec<String>) -> Vec<PathBuf> {
    let roots: Vec<PathBuf> = if paths.is_empty() {
        default_scan_paths()
    } else {
        paths.into_iter().map(PathBuf::from).collect()
    };

    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut scanned = 0usize;

    for root in roots {
        if scanned >= MAX_SCAN_FILES {
            break;
        }
        if root.is_file() {
            if seen.insert(path_key(&root)) {
                files.push(root);
                scanned += 1;
            }
            continue;
        }
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root)
            .follow_links(false)
            .max_depth(MAX_WALK_DEPTH)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
            .flatten()
        {
            if scanned >= MAX_SCAN_FILES {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            let path = entry.into_path();
            if seen.insert(path_key(&path)) {
                files.push(path);
                scanned += 1;
            }
        }
    }
    files
}

fn build_tool_file(
    path: &Path,
    metadata: &fs::Metadata,
    size: u64,
    group_id: Option<String>,
) -> ToolFile {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string_lossy().to_string());
    ToolFile {
        id: stable_file_id(path),
        path: path.to_string_lossy().to_string(),
        name,
        size,
        modified_time: modified_millis(metadata),
        category: categorize(path),
        group_id,
    }
}

/// 文件 id 由路径生成，跨次分析保持稳定。
fn stable_file_id(path: &Path) -> String {
    let key = path_key(path);
    let digest = blake3::hash(key.as_bytes());
    format!("file-{}", &digest.to_hex().to_string()[..16])
}

fn modified_millis(metadata: &fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn categorize(path: &Path) -> FileToolCategory {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    let video = [
        "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "mpg", "mpeg", "ts", "rmvb",
        "rm", "3gp", "vob",
    ];
    let music = [
        "mp3", "wav", "flac", "aac", "m4a", "ogg", "wma", "aiff", "opus", "mid",
    ];
    let document = [
        "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "rtf", "csv", "epub", "md",
        "odt", "ods", "odp",
    ];
    let image = [
        "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "svg", "heic", "psd", "raw",
        "ico",
    ];
    let archive = ["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "iso", "tgz", "zst"];
    let installer = ["exe", "msi", "apk", "dmg", "pkg", "deb", "rpm", "appx", "msix"];

    if video.contains(&ext.as_str()) {
        FileToolCategory::Video
    } else if music.contains(&ext.as_str()) {
        FileToolCategory::Music
    } else if document.contains(&ext.as_str()) {
        FileToolCategory::Document
    } else if image.contains(&ext.as_str()) {
        FileToolCategory::Image
    } else if archive.contains(&ext.as_str()) {
        FileToolCategory::Archive
    } else if installer.contains(&ext.as_str()) {
        FileToolCategory::Installer
    } else {
        FileToolCategory::Other
    }
}

// ---------- 哈希 ----------

/// 小范围采样哈希：首尾各 SAMPLE_SIZE 字节，用于快速排除内容不同的文件。
fn sample_hash(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; SAMPLE_SIZE];

    let head = file.read(&mut buf).ok()?;
    hasher.update(&buf[..head]);

    let len = file.metadata().ok()?.len();
    if len > SAMPLE_SIZE as u64 {
        file.seek(SeekFrom::End(-(SAMPLE_SIZE as i64))).ok()?;
        let tail = file.read(&mut buf).ok()?;
        hasher.update(&buf[..tail]);
    }

    Some(hasher.finalize().to_hex().to_string())
}

/// 全文件 blake3 哈希。
fn hash_file(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = [0u8; SAMPLE_SIZE];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Some(hasher.finalize().to_hex().to_string())
}

// ---------- 删除 / 移动辅助 ----------

/// 只接受真实存在、非符号链接的普通文件，拒绝目录与链接。
fn validate_exact_file(path: &Path) -> Result<fs::Metadata, String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|_| "文件不存在或无法访问".to_string())?;
    if metadata.file_type().is_symlink() {
        return Err("跳过符号链接".to_string());
    }
    if !metadata.is_file() {
        return Err("目标不是文件".to_string());
    }
    Ok(metadata)
}

/// 复制文件并在复制过程中计算源哈希，完成后重新读取目标文件校验大小与哈希。
fn copy_verified(source: &Path, dest: &Path) -> Result<(), String> {
    let mut src = File::open(source).map_err(|e| format!("打开源文件失败: {}", e))?;
    let mut dst = File::create(dest).map_err(|e| format!("创建目标文件失败: {}", e))?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; COPY_BUFFER_SIZE];

    loop {
        let n = src.read(&mut buf).map_err(|e| format!("读取源文件失败: {}", e))?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])
            .map_err(|e| format!("写入目标文件失败: {}", e))?;
        hasher.update(&buf[..n]);
    }
    dst.flush()
        .map_err(|e| format!("刷新目标文件失败: {}", e))?;
    drop(dst);

    let expected_size = fs::metadata(source)
        .map_err(|e| format!("读取源文件信息失败: {}", e))?
        .len();
    let actual_size = fs::metadata(dest)
        .map_err(|e| format!("读取目标文件信息失败: {}", e))?
        .len();
    if expected_size != actual_size {
        return Err("复制校验失败：文件大小不一致".to_string());
    }

    let copied_hash =
        hash_file(dest).ok_or_else(|| "复制校验失败：无法读取目标文件".to_string())?;
    if copied_hash != hasher.finalize().to_hex().to_string() {
        return Err("复制校验失败：文件哈希不一致".to_string());
    }
    Ok(())
}

/// 目标文件名冲突时追加时间戳（必要时再加序号）生成唯一路径。
fn unique_target_path(target_dir: &Path, name: &str) -> PathBuf {
    let candidate = target_dir.join(name);
    if !candidate.exists() {
        return candidate;
    }

    let (stem, ext) = match name.rfind('.') {
        Some(0) => (name, ""), // 例如 .gitignore
        Some(idx) => (&name[..idx], &name[idx..]),
        None => (name, ""),
    };
    let timestamp = Utc::now().format("%Y%m%d_%H%M%S%3f").to_string();

    let mut candidate = target_dir.join(format!("{}_{}{}", stem, timestamp, ext));
    let mut counter = 1u32;
    while candidate.exists() {
        candidate = target_dir.join(format!("{}_{}_{}{}", stem, timestamp, counter, ext));
        counter += 1;
    }
    candidate
}

// ---------- 路径工具 ----------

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

fn canonical_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| normalize_path(path));
    path_key(&resolved)
}

fn is_within_key(path: &str, root: &str) -> bool {
    if path == root {
        return true;
    }
    let sep = if cfg!(windows) { '\\' } else { '/' };
    path.starts_with(&format!("{}{}", root.trim_end_matches(sep), sep))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categorize_by_extension() {
        assert!(matches!(
            categorize(Path::new("movie.MP4")),
            FileToolCategory::Video
        ));
        assert!(matches!(
            categorize(Path::new("song.mp3")),
            FileToolCategory::Music
        ));
        assert!(matches!(
            categorize(Path::new("doc.pdf")),
            FileToolCategory::Document
        ));
        assert!(matches!(
            categorize(Path::new("pic.png")),
            FileToolCategory::Image
        ));
        assert!(matches!(
            categorize(Path::new("pack.zip")),
            FileToolCategory::Archive
        ));
        assert!(matches!(
            categorize(Path::new("setup.exe")),
            FileToolCategory::Installer
        ));
        assert!(matches!(
            categorize(Path::new("notes.unknown")),
            FileToolCategory::Other
        ));
    }

    #[test]
    fn path_key_normalizes_case_and_separators() {
        let key = path_key(Path::new("C:/Users/Test/./Downloads/File.MP4"));
        assert!(key.contains("downloads"));
        assert_eq!(key, key.to_lowercase());
        assert!(!key.contains("./") && !key.contains(".\\"));
    }

    #[test]
    fn within_key_detects_containment() {
        let sep = if cfg!(windows) { "\\" } else { "/" };
        let root = format!("c:{}users{}test{}downloads", sep, sep, sep);
        let child = format!("{}{}sub", root, sep);
        let sibling = format!("c:{}users{}test{}documents", sep, sep, sep);
        assert!(is_within_key(&child, &root));
        assert!(is_within_key(&root, &root));
        assert!(!is_within_key(&sibling, &root));
    }
}
