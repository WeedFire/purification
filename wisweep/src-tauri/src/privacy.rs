//! 本地隐私痕迹清理后端。
//!
//! 只扫描本机真实存在的文件痕迹：浏览器 History / Cache、Windows 最近访问快捷方式、
//! 系统临时目录、缩略图缓存；以及基于文件名的敏感文件疑似匹配。
//! 不做文件内容识别，也不生成任何假条目 / 假数量。

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::{DirEntry, WalkDir};

use crate::cleaner::{
    is_file_locked, move_to_recycle_bin, secure_delete_file, CleanupProgressTracker,
};
use crate::models::{CleanupItem, CleanupMode, CleanupResult, FailedCleanupItem};

/// 每类最多保留的条目数，防止单个类别撑爆界面。
const MAX_ITEMS_PER_CATEGORY: usize = 200;
const MAX_WALK_DEPTH: usize = 6;

/// 隐私类别标识，与前端类型使用相同的 snake_case 键名。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyCategoryId {
    SensitiveFiles,
    OtherSensitive,
    Finance,
    Shopping,
    Medical,
    Adult,
    Passwords,
    BrowserHistory,
    FileAccess,
    SystemTraces,
    UsbTraces,
}

/// 单个隐私痕迹条目，路径必须指向真实存在的文件。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyItem {
    pub id: String,
    pub category: PrivacyCategoryId,
    pub title: String,
    pub detail: String,
    pub path: String,
    pub size: u64,
    /// Unix 时间戳（毫秒）。
    pub modified_time: i64,
}

/// 分析结果。分类统计由前端基于 `items` 自行计算。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivacyAnalysis {
    pub id: String,
    pub items: Vec<PrivacyItem>,
    pub total_count: u64,
}

/// 扫描本机真实隐私痕迹。
pub fn analyze() -> Result<PrivacyAnalysis, String> {
    let mut items = Vec::new();
    let mut collector = Collector::default();

    scan_sensitive_keywords(&mut items, &mut collector);
    scan_browser_traces(&mut items, &mut collector);
    scan_recent_files(&mut items, &mut collector);
    scan_system_traces(&mut items, &mut collector);
    // UsbTraces：Windows 的 USB 使用痕迹主要保存在注册表中，没有可直接、安全删除的
    // 用户态文件。为避免伪造条目，此处不生成任何 USB 痕迹项。

    items.sort_by(|a, b| {
        category_rank(a.category)
            .cmp(&category_rank(b.category))
            .then_with(|| b.modified_time.cmp(&a.modified_time))
            .then_with(|| a.path.cmp(&b.path))
    });

    Ok(PrivacyAnalysis {
        id: Uuid::new_v4().to_string(),
        total_count: items.len() as u64,
        items,
    })
}

/// 仅清理调用方明确列出的文件。
///
/// 每个文件都会重新校验：真实文件、非符号链接、位于允许的用户态目录内。
/// 被浏览器占用的 History 等文件会如实记入失败列表。
pub fn cleanup(
    files: &[PrivacyItem],
    mode: CleanupMode,
    progress: &CleanupProgressTracker,
) -> CleanupResult {
    progress.reset();
    progress.set_cleaning(true);
    progress.set_total(files.len() as u64);

    let mut result = CleanupResult::new(Uuid::new_v4(), mode);
    let allowed_roots = allowed_privacy_roots();

    for file in files {
        progress.set_current_file(file.path.clone());
        let path = PathBuf::from(&file.path);

        if !is_safe_privacy_file(&path, &allowed_roots) {
            result.failed_items.push(FailedCleanupItem {
                path,
                size: file.size,
                reason: "文件不存在、是符号链接，或不位于允许清理的用户数据目录内".to_string(),
            });
            result.failed_count += 1;
            progress.increment_processed();
            continue;
        }

        if is_file_locked(&path) {
            let reason = if file.category == PrivacyCategoryId::BrowserHistory {
                "文件正在被使用（浏览器历史文件可能被浏览器占用，请关闭浏览器后重试）"
                    .to_string()
            } else {
                "文件正在被使用".to_string()
            };
            result.failed_items.push(FailedCleanupItem {
                path,
                size: file.size,
                reason,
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

/// 负责每类数量上限与路径去重。
#[derive(Default)]
struct Collector {
    counts: HashMap<PrivacyCategoryId, usize>,
    seen: HashSet<String>,
}

impl Collector {
    fn is_full(&self, category: PrivacyCategoryId) -> bool {
        self.counts
            .get(&category)
            .copied()
            .unwrap_or(0)
            >= MAX_ITEMS_PER_CATEGORY
    }

    fn push(
        &mut self,
        items: &mut Vec<PrivacyItem>,
        category: PrivacyCategoryId,
        title: &str,
        detail: &str,
        path: &Path,
        size: u64,
        modified_time: i64,
    ) {
        if self.is_full(category) || !self.seen.insert(path_key(path)) {
            return;
        }
        *self.counts.entry(category).or_default() += 1;
        items.push(PrivacyItem {
            id: Uuid::new_v4().to_string(),
            category,
            title: title.to_string(),
            detail: detail.to_string(),
            path: path.to_string_lossy().to_string(),
            size,
            modified_time,
        });
    }
}

/// 敏感类别：仅按文件名关键词匹配，明确标注为“文件名疑似”，不读取文件内容。
fn scan_sensitive_keywords(items: &mut Vec<PrivacyItem>, collector: &mut Collector) {
    let patterns: &[(PrivacyCategoryId, &[&str])] = &[
        (
            PrivacyCategoryId::SensitiveFiles,
            &["身份证", "idcard", "passport", "护照", "社保", "户口"],
        ),
        (
            PrivacyCategoryId::Finance,
            &["账单", "银行卡", "银行", "工资", "流水", "财务", "发票", "bank", "salary", "invoice"],
        ),
        (
            PrivacyCategoryId::Passwords,
            &["密码", "口令", "账号", "password", "passwd", "credential", "密钥", "login"],
        ),
        (
            PrivacyCategoryId::Medical,
            &["病历", "体检", "处方", "就诊", "医疗", "medical", "prescription", "health"],
        ),
        (
            PrivacyCategoryId::Shopping,
            &["淘宝", "京东", "拼多多", "购物", "订单", "taobao", "jd", "pdd", "order"],
        ),
        (
            PrivacyCategoryId::Adult,
            &["成人", "adult"],
        ),
        (
            PrivacyCategoryId::OtherSensitive,
            &["隐私", "私密", "private", "secret", "confidential"],
        ),
    ];

    let Some(home) = home_dir() else {
        return;
    };
    let search_roots: Vec<PathBuf> = ["Documents", "Desktop", "Downloads"]
        .iter()
        .map(|name| home.join(name))
        .filter(|path| path.is_dir())
        .collect();

    for root in search_roots {
        for entry in WalkDir::new(root)
            .max_depth(MAX_WALK_DEPTH)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| is_walkable(entry))
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }

            let file_name = entry
                .file_name()
                .to_string_lossy()
                .to_lowercase()
                .to_string();
            let Some((category, keyword)) = patterns.iter().find_map(|(category, keywords)| {
                keywords
                    .iter()
                    .find(|keyword| file_name.contains(**keyword))
                    .map(|keyword| (*category, *keyword))
            }) else {
                continue;
            };
            if collector.is_full(category) {
                continue;
            }

            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let original_name = entry.file_name().to_string_lossy().to_string();
            let title = format!("文件名疑似：{}", original_name);
            let detail = format!(
                "文件名包含关键词「{}」；仅按文件名匹配，未读取或识别文件内容，请人工确认后再清理。",
                keyword
            );
            collector.push(
                items,
                category,
                &title,
                &detail,
                entry.path(),
                metadata.len(),
                modified_time_millis(metadata.modified()),
            );
        }
    }
}

/// 浏览器历史数据库与缓存文件。
fn scan_browser_traces(items: &mut Vec<PrivacyItem>, collector: &mut Collector) {
    let mut cache_candidates: Vec<(PathBuf, String, u64, i64)> = Vec::new();

    for (browser, profile_root, is_firefox) in browser_roots() {
        if !profile_root.is_dir() {
            continue;
        }

        for entry in WalkDir::new(&profile_root)
            .max_depth(MAX_WALK_DEPTH)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| is_walkable(entry))
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() {
                continue;
            }

            let file_name = entry.file_name().to_string_lossy().to_string();
            let lowered = file_name.to_lowercase();
            let is_history = if is_firefox {
                lowered == "places.sqlite"
            } else {
                lowered == "history"
                    || lowered.starts_with("history-")
                    || lowered == "archived history"
            };
            let in_cache_dir = entry.path().parent().map_or(false, |parent| {
                parent.components().any(|component| {
                    component
                        .as_os_str()
                        .to_string_lossy()
                        .to_lowercase()
                        .contains("cache")
                })
            });

            if !is_history && !in_cache_dir {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let size = metadata.len();
            let modified = modified_time_millis(metadata.modified());

            if is_history {
                let title = format!("浏览器历史记录（{}）：{}", browser, file_name);
                let detail = "浏览器历史记录数据库；浏览器运行时可能被占用，删除后历史记录无法恢复。";
                collector.push(
                    items,
                    PrivacyCategoryId::BrowserHistory,
                    &title,
                    detail,
                    entry.path(),
                    size,
                    modified,
                );
            } else if cache_candidates.len() < MAX_ITEMS_PER_CATEGORY * 2 {
                cache_candidates.push((entry.path().to_path_buf(), file_name, size, modified));
            }
        }
    }

    // 先放入历史记录，再用缓存补齐上限，避免缓存挤占历史条目。
    for (path, file_name, size, modified) in cache_candidates {
        if collector.is_full(PrivacyCategoryId::BrowserHistory) {
            break;
        }
        let title = format!("浏览器缓存文件：{}", file_name);
        let detail = "浏览器真实缓存数据文件；删除不影响历史记录、收藏与账号信息。";
        collector.push(
            items,
            PrivacyCategoryId::BrowserHistory,
            &title,
            detail,
            &path,
            size,
            modified,
        );
    }
}

/// Windows Recent 快捷方式 / Unix 最近使用文档清单。
fn scan_recent_files(items: &mut Vec<PrivacyItem>, collector: &mut Collector) {
    #[cfg(windows)]
    {
        if let Some(appdata) = env_path("APPDATA") {
            let recent_root = appdata.join("Microsoft").join("Windows").join("Recent");
            if recent_root.is_dir() {
                for entry in WalkDir::new(recent_root)
                    .max_depth(2)
                    .follow_links(false)
                    .into_iter()
                    .filter_entry(|entry| is_walkable(entry))
                {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(_) => continue,
                    };
                    if !entry.file_type().is_file() {
                        continue;
                    }
                    let is_shortcut = entry
                        .path()
                        .extension()
                        .map(|ext| ext.eq_ignore_ascii_case("lnk"))
                        .unwrap_or(false);
                    if !is_shortcut || collector.is_full(PrivacyCategoryId::FileAccess) {
                        continue;
                    }
                    let metadata = match entry.metadata() {
                        Ok(metadata) => metadata,
                        Err(_) => continue,
                    };
                    let file_name = entry.file_name().to_string_lossy().to_string();
                    let title = format!("最近访问记录：{}", file_name);
                    let detail = "Windows 最近访问文件的快捷方式；删除后不再出现在“最近使用的文件”中。";
                    collector.push(
                        items,
                        PrivacyCategoryId::FileAccess,
                        &title,
                        detail,
                        entry.path(),
                        metadata.len(),
                        modified_time_millis(metadata.modified()),
                    );
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = home_dir() {
            let recent = home.join(".local").join("share").join("recently-used.xbel");
            if recent.is_file() {
                let metadata = match std::fs::metadata(&recent) {
                    Ok(metadata) => metadata,
                    Err(_) => return,
                };
                collector.push(
                    items,
                    PrivacyCategoryId::FileAccess,
                    "最近使用文档清单",
                    "记录最近打开过的文件，删除后清单将重新生成。",
                    &recent,
                    metadata.len(),
                    modified_time_millis(metadata.modified()),
                );
            }
        }
    }
}

/// 系统临时目录与缩略图缓存。
fn scan_system_traces(items: &mut Vec<PrivacyItem>, collector: &mut Collector) {
    let temp_root = std::env::temp_dir();
    if temp_root.is_dir() {
        for entry in WalkDir::new(&temp_root)
            .max_depth(2)
            .follow_links(false)
            .into_iter()
            .filter_entry(|entry| is_walkable(entry))
        {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => continue,
            };
            if !entry.file_type().is_file() || collector.is_full(PrivacyCategoryId::SystemTraces) {
                continue;
            }
            let extension = entry
                .path()
                .extension()
                .map(|ext| ext.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if !matches!(extension.as_str(), "tmp" | "temp" | "log" | "etl" | "dmp") {
                continue;
            }
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(_) => continue,
            };
            let file_name = entry.file_name().to_string_lossy().to_string();
            let title = format!("系统临时文件：{}", file_name);
            collector.push(
                items,
                PrivacyCategoryId::SystemTraces,
                &title,
                "系统或应用遗留的临时文件。",
                entry.path(),
                metadata.len(),
                modified_time_millis(metadata.modified()),
            );
        }
    }

    #[cfg(windows)]
    {
        if let Some(local) = env_path("LOCALAPPDATA") {
            let explorer = local.join("Microsoft").join("Windows").join("Explorer");
            if let Ok(read_dir) = std::fs::read_dir(&explorer) {
                for entry in read_dir.flatten() {
                    let name = entry.file_name().to_string_lossy().to_lowercase();
                    if !name.starts_with("thumbcache_") || !name.ends_with(".db") {
                        continue;
                    }
                    let path = entry.path();
                    let Ok(metadata) = entry.metadata() else {
                        continue;
                    };
                    let file_name = entry.file_name().to_string_lossy().to_string();
                    let title = format!("缩略图缓存：{}", file_name);
                    collector.push(
                        items,
                        PrivacyCategoryId::SystemTraces,
                        &title,
                        "Windows 缩略图缓存数据库，删除后缩略图会重新生成。",
                        &path,
                        metadata.len(),
                        modified_time_millis(metadata.modified()),
                    );
                }
            }
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = home_dir() {
            let thumb_root = home.join(".cache").join("thumbnails");
            if thumb_root.is_dir() {
                for entry in WalkDir::new(&thumb_root)
                    .max_depth(2)
                    .follow_links(false)
                    .into_iter()
                    .filter_entry(|entry| is_walkable(entry))
                {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(_) => continue,
                    };
                    if !entry.file_type().is_file()
                        || collector.is_full(PrivacyCategoryId::SystemTraces)
                    {
                        continue;
                    }
                    let metadata = match entry.metadata() {
                        Ok(metadata) => metadata,
                        Err(_) => continue,
                    };
                    let file_name = entry.file_name().to_string_lossy().to_string();
                    let title = format!("缩略图缓存：{}", file_name);
                    collector.push(
                        items,
                        PrivacyCategoryId::SystemTraces,
                        &title,
                        "本机缩略图缓存，删除后会按需重新生成。",
                        entry.path(),
                        metadata.len(),
                        modified_time_millis(metadata.modified()),
                    );
                }
            }
        }
    }
}

/// 浏览器配置根目录：(浏览器名, 配置根目录, 是否为 Firefox)。
fn browser_roots() -> Vec<(String, PathBuf, bool)> {
    let mut roots = Vec::new();

    #[cfg(windows)]
    {
        if let Some(local) = env_path("LOCALAPPDATA") {
            roots.push((
                "Chrome".to_string(),
                local.join("Google").join("Chrome").join("User Data"),
                false,
            ));
            roots.push((
                "Edge".to_string(),
                local.join("Microsoft").join("Edge").join("User Data"),
                false,
            ));
            roots.push((
                "Brave".to_string(),
                local
                    .join("BraveSoftware")
                    .join("Brave-Browser")
                    .join("User Data"),
                false,
            ));
        }
        if let Some(appdata) = env_path("APPDATA") {
            roots.push((
                "Firefox".to_string(),
                appdata.join("Mozilla").join("Firefox").join("Profiles"),
                true,
            ));
        }
    }

    #[cfg(not(windows))]
    {
        if let Some(home) = home_dir() {
            roots.push((
                "Chrome".to_string(),
                home.join(".config").join("google-chrome"),
                false,
            ));
            roots.push((
                "Edge".to_string(),
                home.join(".config").join("microsoft-edge"),
                false,
            ));
            roots.push((
                "Brave".to_string(),
                home.join(".config").join("BraveSoftware").join("Brave-Browser"),
                false,
            ));
            roots.push((
                "Firefox".to_string(),
                home.join(".mozilla").join("firefox"),
                true,
            ));
        }
    }

    roots
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
}

fn home_dir() -> Option<PathBuf> {
    env_path("USERPROFILE").or_else(|| env_path("HOME"))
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

fn category_rank(category: PrivacyCategoryId) -> u8 {
    match category {
        PrivacyCategoryId::SensitiveFiles => 0,
        PrivacyCategoryId::OtherSensitive => 1,
        PrivacyCategoryId::Finance => 2,
        PrivacyCategoryId::Shopping => 3,
        PrivacyCategoryId::Medical => 4,
        PrivacyCategoryId::Adult => 5,
        PrivacyCategoryId::Passwords => 6,
        PrivacyCategoryId::BrowserHistory => 7,
        PrivacyCategoryId::FileAccess => 8,
        PrivacyCategoryId::SystemTraces => 9,
        PrivacyCategoryId::UsbTraces => 10,
    }
}

fn modified_time_millis(time: std::io::Result<SystemTime>) -> i64 {
    time.ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// 清理时允许的用户态根目录集合。
fn allowed_privacy_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(home) = home_dir() {
        roots.push(home.clone());
        roots.push(home.join("AppData"));
        roots.push(home.join(".config"));
        roots.push(home.join(".cache"));
        roots.push(home.join(".local"));
        roots.push(home.join(".mozilla"));
    }
    if let Some(local) = env_path("LOCALAPPDATA") {
        roots.push(local);
    }
    if let Some(appdata) = env_path("APPDATA") {
        roots.push(appdata);
    }
    roots.push(std::env::temp_dir());
    roots
}

/// 二次安全校验：真实文件、非符号链接、不在系统目录、位于允许的用户态根目录内。
fn is_safe_privacy_file(path: &Path, allowed_roots: &[PathBuf]) -> bool {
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
