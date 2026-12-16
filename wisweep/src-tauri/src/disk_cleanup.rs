use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use walkdir::{DirEntry, WalkDir};

use crate::cleaner::{
    is_file_locked, move_to_recycle_bin, secure_delete_file, CleanupProgressTracker,
};
use crate::models::{
    CleanupItem, CleanupMode, CleanupResult, DiskSpaceInfo, FailedCleanupItem,
};

const LARGE_FILE_THRESHOLD: u64 = 100 * 1024 * 1024;
const MAX_WALK_DEPTH: usize = 10;
const MAX_TARGET_PATHS: usize = 200;
const MAX_LARGE_FILES: usize = 40;
const MAX_INSTALLER_LEFTOVERS: usize = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskTargetCategory {
    System,
    Software,
    LargeFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskTargetSection {
    Recommended,
    Optional,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskTargetAction {
    /// 删除目录中的内容，保留目录本身
    DirectoryContents,
    /// 删除列出的文件
    ExactFiles,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiskTargetRisk {
    Safe,
    Review,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskCleanupTarget {
    pub id: String,
    pub name: String,
    pub category: DiskTargetCategory,
    pub section: DiskTargetSection,
    pub icon: String,
    pub description: String,
    pub paths: Vec<String>,
    pub action: DiskTargetAction,
    pub risk: DiskTargetRisk,
    pub size: u64,
    pub file_count: u64,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiskCleanupAnalysis {
    pub id: String,
    pub drive: String,
    pub drive_root: String,
    pub disk: DiskSpaceInfo,
    pub targets: Vec<DiskCleanupTarget>,
    pub total_releasable_size: u64,
    pub recommended_size: u64,
    pub scanned_at: i64,
}

#[derive(Debug, Clone)]
struct TargetSpec {
    id: String,
    name: String,
    category: DiskTargetCategory,
    section: DiskTargetSection,
    icon: String,
    description: String,
    paths: Vec<PathBuf>,
    action: DiskTargetAction,
    risk: DiskTargetRisk,
    recommended: bool,
}

impl TargetSpec {
    fn new(
        id: &str,
        name: &str,
        category: DiskTargetCategory,
        section: DiskTargetSection,
        icon: &str,
        description: &str,
        paths: Vec<PathBuf>,
        action: DiskTargetAction,
        risk: DiskTargetRisk,
        recommended: bool,
    ) -> Self {
        Self {
            id: id.to_string(),
            name: name.to_string(),
            category,
            section,
            icon: icon.to_string(),
            description: description.to_string(),
            paths,
            action,
            risk,
            recommended,
        }
    }
}

/// 分析磁盘上真实存在的可清理目标。不会返回硬编码的容量或虚构条目。
pub fn analyze(drive: Option<&str>) -> Result<DiskCleanupAnalysis, String> {
    let drive_root = resolve_drive_root(drive);
    if !drive_root.exists() {
        return Err(format!("磁盘路径不存在: {}", drive_root.display()));
    }

    let disk = crate::scanner::get_disk_space(&drive_root)
        .ok_or_else(|| "无法获取磁盘空间信息".to_string())?;

    let mut specs = Vec::new();
    collect_system_specs(&drive_root, &mut specs);
    collect_software_specs(&drive_root, &mut specs);
    collect_large_file_specs(&drive_root, &mut specs);

    let mut targets = Vec::new();
    let mut total_size = 0u64;
    let mut recommended_size = 0u64;

    for spec in specs {
        let paths = dedupe_paths(spec.paths);
        if paths.is_empty() {
            continue;
        }
        let (size, file_count) = measure_paths(&paths, spec.action);
        if size == 0 && file_count == 0 {
            continue;
        }
        if spec.recommended {
            recommended_size = recommended_size.saturating_add(size);
        }
        total_size = total_size.saturating_add(size);
        targets.push(DiskCleanupTarget {
            id: spec.id,
            name: spec.name,
            category: spec.category,
            section: spec.section,
            icon: spec.icon,
            description: spec.description,
            paths: paths.iter().map(|p| p.to_string_lossy().to_string()).collect(),
            action: spec.action,
            risk: spec.risk,
            size,
            file_count,
            recommended: spec.recommended,
        });
    }

    // 大文件展示在前，剩余按大小降序，便于用户优先处理占用空间最多的项目。
    targets.sort_by(|a, b| {
        let a_rank = if a.category == DiskTargetCategory::LargeFile { 0 } else { 1 };
        let b_rank = if b.category == DiskTargetCategory::LargeFile { 0 } else { 1 };
        a_rank.cmp(&b_rank).then_with(|| b.size.cmp(&a.size))
    });

    Ok(DiskCleanupAnalysis {
        id: Uuid::new_v4().to_string(),
        drive: drive_root.to_string_lossy().to_string(),
        drive_root: drive_root.to_string_lossy().to_string(),
        disk,
        targets,
        total_releasable_size: total_size,
        recommended_size,
        scanned_at: Utc::now().timestamp_millis(),
    })
}

/// 仅清理分析结果中明确列出的目标，并对路径做二次安全校验。
pub fn cleanup_targets(
    analysis: &DiskCleanupAnalysis,
    target_ids: &[String],
    mode: CleanupMode,
    progress: &CleanupProgressTracker,
) -> CleanupResult {
    progress.reset();
    progress.set_cleaning(true);

    let scan_id = Uuid::parse_str(&analysis.id).unwrap_or_else(|_| Uuid::new_v4());
    let mut result = CleanupResult::new(scan_id, mode);
    let selected: HashSet<&str> = target_ids.iter().map(|s| s.as_str()).collect();
    let drive_root = PathBuf::from(&analysis.drive_root);

    let mut entries: Vec<(PathBuf, u64)> = Vec::new();
    let mut seen = HashSet::new();
    let mut rejected: Vec<(PathBuf, u64, String)> = Vec::new();

    for target in analysis
        .targets
        .iter()
        .filter(|t| selected.contains(t.id.as_str()))
    {
        for path_str in &target.paths {
            let path = PathBuf::from(path_str);
            let safe = match target.action {
                DiskTargetAction::DirectoryContents => is_safe_directory_root(&path, &drive_root),
                DiskTargetAction::ExactFiles => is_safe_exact_file(&path, &drive_root),
            };
            if !safe {
                rejected.push((
                    path,
                    0,
                    "路径不在允许清理的范围内或属于受保护位置".to_string(),
                ));
                continue;
            }

            for item in list_delete_entries(&path, target.action) {
                let key = path_key(&item.0);
                if seen.insert(key) {
                    entries.push(item);
                }
            }
        }
    }

    entries.sort_by(|a, b| path_key(&a.0).cmp(&path_key(&b.0)));
    progress.set_total((entries.len() + rejected.len()) as u64);

    for (path, size, reason) in rejected {
        result.failed_items.push(FailedCleanupItem {
            path,
            size,
            reason,
        });
        result.failed_count += 1;
        progress.increment_processed();
    }

    for (path, size) in entries {
        let path_display = path.to_string_lossy().to_string();
        progress.set_current_file(path_display.clone());

        if path.is_file() && is_file_locked(&path) {
            result.failed_items.push(FailedCleanupItem {
                path,
                size,
                reason: "文件正在被使用".to_string(),
            });
            result.failed_count += 1;
            progress.increment_processed();
            continue;
        }

        match delete_entry(&path, mode) {
            Ok(()) => {
                result.success_items.push(CleanupItem {
                    path,
                    size,
                    cleanup_time: Utc::now().timestamp_millis(),
                });
                result.success_count += 1;
                result.released_size = result.released_size.saturating_add(size);
                progress.add_released_size(size);
            }
            Err(reason) => {
                result.failed_items.push(FailedCleanupItem { path, size, reason });
                result.failed_count += 1;
            }
        }
        progress.increment_processed();
    }

    progress.set_cleaning(false);
    result
}

fn resolve_drive_root(drive: Option<&str>) -> PathBuf {
    if let Some(value) = drive {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }

    #[cfg(windows)]
    {
        let drive_name = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let letter = drive_name.trim_end_matches(':');
        PathBuf::from(format!("{}:\\", letter))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from("/")
    }
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).map(PathBuf::from).filter(|p| !p.as_os_str().is_empty())
}

fn home_dir() -> Option<PathBuf> {
    env_path("USERPROFILE").or_else(|| env_path("HOME"))
}

fn collect_system_specs(drive_root: &Path, specs: &mut Vec<TargetSpec>) {
    let mut temp_paths = Vec::new();
    for name in ["TEMP", "TMP"] {
        if let Some(path) = env_path(name) {
            if is_safe_directory_root(&path, drive_root) {
                temp_paths.push(path);
            }
        }
    }
    #[cfg(windows)]
    {
        let windows = env_path("WINDIR").unwrap_or_else(|| drive_root.join("Windows"));
        let windows_temp = windows.join("Temp");
        if is_safe_directory_root(&windows_temp, drive_root) {
            temp_paths.push(windows_temp);
        }
    }
    if !temp_paths.is_empty() {
        specs.push(TargetSpec::new(
            "system-temp",
            "临时文件",
            DiskTargetCategory::System,
            DiskTargetSection::Recommended,
            "temp",
            "系统与应用程序产生的临时文件，可安全清理",
            temp_paths,
            DiskTargetAction::DirectoryContents,
            DiskTargetRisk::Safe,
            true,
        ));
    }

    #[cfg(windows)]
    {
        let windows = env_path("WINDIR").unwrap_or_else(|| drive_root.join("Windows"));
        let program_data = env_path("ProgramData").unwrap_or_else(|| drive_root.join("ProgramData"));

        let error_reports = vec![
            program_data.join(r"Microsoft\Windows\WER"),
            windows.join("Minidump"),
        ];
        if error_reports.iter().any(|p| p.exists()) {
            specs.push(TargetSpec::new(
                "system-error-reports",
                "系统错误报告",
                DiskTargetCategory::System,
                DiskTargetSection::Recommended,
                "report",
                "Windows 错误报告与小型内存转储文件",
                error_reports,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Safe,
                true,
            ));
        }

        let update_cache = windows.join(r"SoftwareDistribution\Download");
        if update_cache.exists() {
            specs.push(TargetSpec::new(
                "windows-update-cache",
                "系统更新缓存",
                DiskTargetCategory::System,
                DiskTargetSection::Optional,
                "update",
                "Windows 更新下载缓存，清理后系统仍可正常工作",
                vec![update_cache],
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }

        let prefetch = windows.join("Prefetch");
        if prefetch.exists() {
            specs.push(TargetSpec::new(
                "prefetch-cache",
                "预读取缓存",
                DiskTargetCategory::System,
                DiskTargetSection::Optional,
                "prefetch",
                "程序启动预读取记录，清理后首次启动可能变慢",
                vec![prefetch],
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }

        let crash_dumps = home_dir().map(|h| h.join(r"AppData\Local\CrashDumps"));
        if let Some(path) = crash_dumps.filter(|p| p.exists()) {
            specs.push(TargetSpec::new(
                "crash-dumps",
                "应用崩溃转储",
                DiskTargetCategory::System,
                DiskTargetSection::Optional,
                "crash",
                "应用程序崩溃时生成的转储文件",
                vec![path],
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Safe,
                false,
            ));
        }

        let log_roots = vec![windows.join("Logs"), env_path("LOCALAPPDATA").unwrap_or_default()];
        let logs = find_old_files_by_extensions(&log_roots, &["log"], 5, 200, 7);
        if !logs.is_empty() {
            specs.push(TargetSpec::new(
                "system-logs",
                "系统日志文件",
                DiskTargetCategory::System,
                DiskTargetSection::Recommended,
                "report",
                "7 天前产生的系统与应用日志，不影响当前运行",
                logs,
                DiskTargetAction::ExactFiles,
                DiskTargetRisk::Safe,
                true,
            ));
        }
    }

    if let Some(home) = home_dir() {
        let thumb_roots: Vec<PathBuf> = ["Desktop", "Documents", "Downloads", "Pictures"]
            .iter()
            .map(|name| home.join(name))
            .filter(|p| p.exists())
            .collect();
        let thumbs = find_files_by_names(
            &thumb_roots,
            &["thumbs.db", "ehthumbs.db", "desktop.ini"],
            6,
            MAX_TARGET_PATHS,
        );
        if !thumbs.is_empty() {
            specs.push(TargetSpec::new(
                "thumbnail-files",
                "缩略图缓存文件",
                DiskTargetCategory::System,
                DiskTargetSection::Optional,
                "image",
                "资源管理器生成的 Thumbs.db 等缩略图文件",
                thumbs,
                DiskTargetAction::ExactFiles,
                DiskTargetRisk::Safe,
                false,
            ));
        }
    }
}

fn collect_software_specs(drive_root: &Path, specs: &mut Vec<TargetSpec>) {
    let local_app_data = if cfg!(windows) {
        env_path("LOCALAPPDATA")
    } else {
        home_dir().map(|h| h.join(".cache"))
    };
    let app_data = if cfg!(windows) {
        env_path("APPDATA")
    } else {
        home_dir().map(|h| h.join(".config"))
    };
    let program_data = if cfg!(windows) {
        env_path("ProgramData")
    } else {
        None
    };

    let browser_names = ["Cache", "Code Cache", "GPUCache", "Service Worker"];
    if let Some(ref local) = local_app_data {
        let chrome_root = local.join(r"Google\Chrome\User Data");
        let edge_root = local.join(r"Microsoft\Edge\User Data");
        let brave_root = local.join(r"BraveSoftware\Brave-Browser\User Data");
        for (id, name, icon, root) in [
            ("chrome-cache", "Chrome 浏览器缓存", "chrome", &chrome_root),
            ("edge-cache", "Edge 浏览器缓存", "edge", &edge_root),
            ("brave-cache", "Brave 浏览器缓存", "browser", &brave_root),
        ] {
            let paths = find_named_directories(std::slice::from_ref(root), &browser_names, 4, 40);
            if !paths.is_empty() {
                specs.push(TargetSpec::new(
                    id,
                    name,
                    DiskTargetCategory::Software,
                    DiskTargetSection::Recommended,
                    icon,
                    "浏览器缓存、代码缓存与服务工作线程缓存",
                    paths,
                    DiskTargetAction::DirectoryContents,
                    DiskTargetRisk::Safe,
                    true,
                ));
            }
        }
    }

    if let Some(ref app) = app_data {
        let firefox_root = app.join(r"Mozilla\Firefox\Profiles");
        let paths = find_named_directories(std::slice::from_ref(&firefox_root), &["cache2", "offlineCache"], 4, 20);
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "firefox-cache",
                "Firefox 浏览器缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Recommended,
                "firefox",
                "Firefox 配置文件中的缓存数据",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Safe,
                true,
            ));
        }
    }

    let common_cache_names = [
        "cache",
        "cachestorage",
        "codecache",
        "filecache",
        "imagecache",
        "temp",
    ];

    if let Some(ref local) = local_app_data {
        let ie_paths = vec![
            local.join(r"Microsoft\Windows\INetCache"),
            local.join(r"Microsoft\Windows\Temporary Internet Files"),
        ]
        .into_iter()
        .filter(|p| p.exists())
        .collect::<Vec<_>>();
        if !ie_paths.is_empty() {
            specs.push(TargetSpec::new(
                "ie-cache",
                "IE 网络缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Recommended,
                "browser",
                "IE 与系统组件保存的网页缓存",
                ie_paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Safe,
                true,
            ));
        }

        let mut app_specs: Vec<(&str, &str, &str, Vec<PathBuf>)> = Vec::new();
        let mut wps_roots = vec![local.join("Kingsoft"), local.join(r"Kingsoft\Office6")];
        if let Some(ref app) = app_data {
            wps_roots.push(app.join("Kingsoft"));
            wps_roots.push(app.join(r"kingsoft\Office6"));
        }
        app_specs.push((
            "wps-cache",
            "WPS 缓存",
            "wps",
            wps_roots,
        ));

        let mut iqiyi_roots = vec![local.join("IQIYI"), local.join("Qiyi")];
        if let Some(ref app) = app_data {
            iqiyi_roots.push(app.join("IQIYI"));
        }
        app_specs.push((
            "iqiyi-cache",
            "爱奇艺缓存",
            "video",
            iqiyi_roots,
        ));

        let mut thunder_roots = vec![local.join(r"Thunder Network"), local.join("Thunder")];
        if let Some(ref app) = app_data {
            thunder_roots.push(app.join(r"Thunder Network"));
        }
        app_specs.push((
            "thunder-cache",
            "迅雷缓存",
            "download",
            thunder_roots,
        ));

        for (id, name, icon, roots) in app_specs {
            let paths = find_named_directories(&roots, &common_cache_names, 5, 40);
            if !paths.is_empty() {
                specs.push(TargetSpec::new(
                    id,
                    name,
                    DiskTargetCategory::Software,
                    DiskTargetSection::Recommended,
                    icon,
                    "应用程序生成的缓存与临时文件",
                    paths,
                    DiskTargetAction::DirectoryContents,
                    DiskTargetRisk::Review,
                    true,
                ));
            }
        }
    }

    let cache_dir_names = common_cache_names;
    if let Some(home) = home_dir() {
        let wechat_roots = vec![
            home.join(r"Documents\WeChat Files"),
            home.join(r"AppData\Roaming\Tencent\WeChat"),
            home.join(r"AppData\Local\Tencent\WeChat"),
        ];
        let paths = find_named_directories(&wechat_roots, &cache_dir_names, 5, 60);
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "wechat-cache",
                "微信缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Recommended,
                "wechat",
                "微信接收文件与图片产生的缓存，不包含聊天记录数据库",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                true,
            ));
        }

        let qq_roots = vec![
            home.join(r"Documents\Tencent Files"),
            home.join(r"AppData\Roaming\Tencent\QQ"),
            home.join(r"AppData\Local\Tencent\QQ"),
        ];
        let paths = find_named_directories(&qq_roots, &cache_dir_names, 5, 60);
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "qq-cache",
                "QQ 缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Recommended,
                "qq",
                "QQ 图片、文件接收缓存，不包含聊天记录数据库",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                true,
            ));
        }

        let downloads = home.join("Downloads");
        let installers = find_installer_leftovers(&downloads);
        if !installers.is_empty() {
            specs.push(TargetSpec::new(
                "installer-leftovers",
                "安装包残留",
                DiskTargetCategory::Software,
                DiskTargetSection::Optional,
                "installer",
                "下载目录中不再需要的旧安装包，请确认后清理",
                installers,
                DiskTargetAction::ExactFiles,
                DiskTargetRisk::Review,
                false,
            ));
        }
    }

    if let Some(ref local) = local_app_data {
        let mut adobe_roots = vec![local.join("Adobe"), local.join(r"Adobe\Creative Cloud Libraries")];
        if let Some(ref app) = app_data {
            adobe_roots.push(app.join("Adobe"));
        }
        let paths = find_named_directories(&adobe_roots, &cache_dir_names, 4, 40);
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "adobe-cache",
                "Adobe 缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Optional,
                "adobe",
                "Adobe Creative Cloud 与相关应用的缓存目录",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }

        let nvidia_roots = vec![
            local.join(r"NVIDIA Corporation\Downloader"),
            local.join(r"NVIDIA\Downloader"),
        ];
        let paths = nvidia_roots.into_iter().filter(|p| p.exists()).collect::<Vec<_>>();
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "nvidia-downloads",
                "NVIDIA 驱动下载缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Optional,
                "nvidia",
                "显卡驱动下载后残留的安装包",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }

        let ide_roots = vec![
            local.join(r"Microsoft\VSCode"),
            local.join(r"JetBrains"),
        ];
        let paths = find_named_directories(
            &ide_roots,
            &["CachedData", "CachedDataV2", "GPUCache", "caches", "log"],
            5,
            40,
        );
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "ide-cache",
                "开发工具缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Optional,
                "code",
                "VS Code 与 JetBrains IDE 的缓存和日志",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }

        let mut package_roots = vec![
            local.join(r"npm-cache"),
            local.join(r"Yarn\Cache"),
            local.join(r"pnpm-store"),
        ];
        if let Some(home) = home_dir() {
            package_roots.push(home.join(r".cargo\registry\cache"));
            package_roots.push(home.join(r".npm\_cacache"));
            package_roots.push(home.join(r".cache\pip"));
        }
        let paths = package_roots.into_iter().filter(|p| p.exists()).collect::<Vec<_>>();
        if !paths.is_empty() {
            specs.push(TargetSpec::new(
                "developer-package-cache",
                "开发依赖缓存",
                DiskTargetCategory::Software,
                DiskTargetSection::Optional,
                "package",
                "npm、Yarn、pnpm、pip 与 Cargo 的下载缓存",
                paths,
                DiskTargetAction::DirectoryContents,
                DiskTargetRisk::Review,
                false,
            ));
        }
    }

    if let Some(program_data) = program_data {
        let nvidia_downloader = program_data.join(r"NVIDIA Corporation\Downloader");
        if nvidia_downloader.exists() {
            if let Some(existing) = specs.iter_mut().find(|s| s.id == "nvidia-downloads") {
                existing.paths.push(nvidia_downloader);
            } else {
                specs.push(TargetSpec::new(
                    "nvidia-downloads",
                    "NVIDIA 驱动下载缓存",
                    DiskTargetCategory::Software,
                    DiskTargetSection::Optional,
                    "nvidia",
                    "显卡驱动下载后残留的安装包",
                    vec![nvidia_downloader],
                    DiskTargetAction::DirectoryContents,
                    DiskTargetRisk::Review,
                    false,
                ));
            }
        }
    }

    // 避免把系统盘根目录或程序安装目录误当作缓存处理。
    specs.retain(|spec| {
        spec.paths
            .iter()
            .all(|p| is_safe_directory_root(p, drive_root) || is_safe_exact_file(p, drive_root))
    });
}

fn collect_large_file_specs(drive_root: &Path, specs: &mut Vec<TargetSpec>) {
    let Some(home) = home_dir() else { return };
    let roots: Vec<PathBuf> = ["Downloads", "Desktop", "Documents", "Videos"]
        .iter()
        .map(|name| home.join(name))
        .filter(|p| p.exists())
        .collect();
    let files = find_large_files(&roots, LARGE_FILE_THRESHOLD, MAX_LARGE_FILES);

    for (index, (path, _size)) in files.into_iter().enumerate() {
        if !is_safe_exact_file(&path, drive_root) {
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.to_string_lossy().to_string());
        let description = format!("大文件（超过 {}）", format_bytes(LARGE_FILE_THRESHOLD));
        let id = format!("large-file-{}", index + 1);
        specs.push(TargetSpec::new(
            &id,
            &name,
            DiskTargetCategory::LargeFile,
            DiskTargetSection::Optional,
            "file",
            &description,
            vec![path],
            DiskTargetAction::ExactFiles,
            DiskTargetRisk::Review,
            false,
        ));
    }
}

fn dedupe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    for path in paths {
        if !path.exists() {
            continue;
        }
        let key = path_key(&path);
        if seen.insert(key) {
            result.push(normalize_path(&path));
        }
        if result.len() >= MAX_TARGET_PATHS {
            break;
        }
    }
    result
}

fn measure_paths(paths: &[PathBuf], action: DiskTargetAction) -> (u64, u64) {
    let mut total = 0u64;
    let mut count = 0u64;
    for path in paths {
        match action {
            DiskTargetAction::DirectoryContents => {
                let (size, files) = directory_content_size(path);
                total = total.saturating_add(size);
                count = count.saturating_add(files);
            }
            DiskTargetAction::ExactFiles => {
                if let Ok(metadata) = std::fs::metadata(path) {
                    if metadata.is_file() {
                        total = total.saturating_add(metadata.len());
                        count += 1;
                    }
                }
            }
        }
    }
    (total, count)
}

fn directory_content_size(path: &Path) -> (u64, u64) {
    let Ok(entries) = std::fs::read_dir(path) else {
        return (0, 0);
    };
    let mut total = 0u64;
    let mut count = 0u64;
    for entry in entries.flatten() {
        let (size, files) = node_size(&entry.path());
        total = total.saturating_add(size);
        count = count.saturating_add(files);
    }
    (total, count)
}

fn node_size(path: &Path) -> (u64, u64) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return (0, 0);
    };
    if metadata.file_type().is_symlink() {
        return (0, 0);
    }
    if metadata.is_file() {
        return (metadata.len(), 1);
    }
    if !metadata.is_dir() {
        return (0, 0);
    }

    let mut size = 0u64;
    let mut count = 0u64;
    for entry in WalkDir::new(path)
        .follow_links(false)
        .max_depth(MAX_WALK_DEPTH)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !e.file_type().is_symlink())
        .flatten()
    {
        if entry.file_type().is_file() {
            if let Ok(metadata) = entry.metadata() {
                size = size.saturating_add(metadata.len());
                count += 1;
            }
        }
    }
    (size, count)
}

fn find_named_directories(roots: &[PathBuf], names: &[&str], max_depth: usize, limit: usize) -> Vec<PathBuf> {
    let wanted: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let mut found = Vec::new();
    for root in roots {
        if !root.exists() || !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .max_depth(max_depth)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
            .flatten()
        {
            if !entry.file_type().is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if wanted.contains(&name) {
                found.push(entry.into_path());
                if found.len() >= limit {
                    return found;
                }
            }
        }
    }
    found
}

fn find_files_by_names(roots: &[PathBuf], names: &[&str], max_depth: usize, limit: usize) -> Vec<PathBuf> {
    let wanted: HashSet<String> = names.iter().map(|n| n.to_lowercase()).collect();
    let mut found = Vec::new();
    for root in roots {
        if !root.exists() || !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .max_depth(max_depth)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if wanted.contains(&entry.file_name().to_string_lossy().to_lowercase()) {
                found.push(entry.into_path());
                if found.len() >= limit {
                    return found;
                }
            }
        }
    }
    found
}

fn find_large_files(roots: &[PathBuf], threshold: u64, limit: usize) -> Vec<(PathBuf, u64)> {
    let mut found = Vec::new();
    for root in roots {
        for entry in WalkDir::new(root)
            .follow_links(false)
            .max_depth(MAX_WALK_DEPTH)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                if metadata.len() >= threshold {
                    found.push((entry.into_path(), metadata.len()));
                }
            }
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1));
    found.truncate(limit);
    found
}

fn find_installer_leftovers(downloads: &Path) -> Vec<PathBuf> {
    if !downloads.exists() || !downloads.is_dir() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let threshold = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(7 * 24 * 60 * 60);
    for entry in WalkDir::new(downloads)
        .follow_links(false)
        .max_depth(2)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_lowercase();
        let is_installer = name.ends_with(".exe") || name.ends_with(".msi");
        let looks_like_installer = name.starts_with("install") || name.starts_with("setup");
        if !is_installer || !looks_like_installer {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            if let Ok(modified) = metadata.modified() {
                let seconds = modified
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                if seconds <= threshold {
                    found.push(entry.into_path());
                }
            }
        }
        if found.len() >= MAX_INSTALLER_LEFTOVERS {
            break;
        }
    }
    found
}

fn find_old_files_by_extensions(
    roots: &[PathBuf],
    extensions: &[&str],
    max_depth: usize,
    limit: usize,
    age_days: u64,
) -> Vec<PathBuf> {
    let threshold = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(age_days * 24 * 60 * 60);
    let mut found = Vec::new();
    for root in roots {
        if !root.exists() || !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(root)
            .follow_links(false)
            .max_depth(max_depth)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !is_skippable_entry(e))
            .flatten()
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_lowercase();
            if !extensions.iter().any(|ext| name.ends_with(ext)) {
                continue;
            }
            if let Ok(metadata) = entry.metadata() {
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                    .map(|duration| duration.as_secs())
                    .unwrap_or(u64::MAX);
                if modified <= threshold {
                    found.push(entry.into_path());
                    if found.len() >= limit {
                        return found;
                    }
                }
            }
        }
    }
    found
}

fn is_skippable_entry(entry: &DirEntry) -> bool {
    if entry.file_type().is_symlink() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    name.starts_with('.') || name.eq_ignore_ascii_case("node_modules")
}

fn list_delete_entries(path: &Path, action: DiskTargetAction) -> Vec<(PathBuf, u64)> {
    match action {
        DiskTargetAction::DirectoryContents => {
            let Ok(entries) = std::fs::read_dir(path) else {
                return Vec::new();
            };
            entries
                .flatten()
                .map(|entry| {
                    let child = entry.path();
                    let (size, _) = node_size(&child);
                    (child, size)
                })
                .collect()
        }
        DiskTargetAction::ExactFiles => {
            if let Ok(metadata) = std::fs::metadata(path) {
                if metadata.is_file() {
                    vec![(path.to_path_buf(), metadata.len())]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            }
        }
    }
}

fn delete_entry(path: &Path, mode: CleanupMode) -> Result<(), String> {
    let is_dir = path.is_dir();
    match mode {
        CleanupMode::RecycleBin => move_to_recycle_bin(path).map_err(|e| e.to_string()),
        CleanupMode::Permanent | CleanupMode::SecureWipe if is_dir => {
            std::fs::remove_dir_all(path).map_err(|e| format!("删除目录失败: {}", e))
        }
        CleanupMode::Permanent => {
            std::fs::remove_file(path).map_err(|e| format!("删除文件失败: {}", e))
        }
        CleanupMode::SecureWipe => secure_delete_file(path, 3)
            .map_err(|e| format!("安全擦除失败: {}", e)),
    }
}

fn is_safe_directory_root(path: &Path, drive_root: &Path) -> bool {
    if !is_within(path, drive_root) || path_key(path) == path_key(drive_root) {
        return false;
    }
    if is_reparse_point(path) || is_forbidden_path(path) {
        return false;
    }
    if normalize_path(path).components().count() < 3 {
        return false;
    }
    if let Some(home) = home_dir() {
        if path_key(path) == path_key(&home) {
            return false;
        }
        for name in ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music"] {
            if path_key(path) == path_key(&home.join(name)) {
                return false;
            }
        }
    }
    true
}

fn is_safe_exact_file(path: &Path, drive_root: &Path) -> bool {
    if !path.is_file() || is_reparse_point(path) || is_forbidden_path(path) {
        return false;
    }
    if !is_within(path, drive_root) {
        return false;
    }
    if let Some(home) = home_dir() {
        return is_within(path, &home);
    }
    false
}

fn is_forbidden_path(path: &Path) -> bool {
    let key = path_key(path);
    let forbidden = [
        "\\windows\\system32",
        "\\windows\\winsxs",
        "\\program files\\",
        "\\program files (x86)\\",
        "\\wisweep\\",
        "\\wisweep.db",
    ];
    forbidden.iter().any(|part| key.contains(part))
}

fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|metadata| metadata.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_within(path: &Path, root: &Path) -> bool {
    let path_value = path_key(path);
    let root_value = path_key(root);
    if path_value == root_value {
        return true;
    }
    let separator = if cfg!(windows) { '\\' } else { '/' };
    path_value.starts_with(&format!("{}{}", root_value.trim_end_matches(separator), separator))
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

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.1} GB", bytes as f64 / (1024f64 * 1024f64 * 1024f64))
    } else if bytes >= 1024 * 1024 {
        format!("{:.0} MB", bytes as f64 / (1024f64 * 1024f64))
    } else {
        format!("{} B", bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_key_normalizes_and_lowercases() {
        let path = Path::new("C:/Users/Test/./AppData/Local/Temp");
        let key = path_key(path);
        assert!(key.contains("users"));
        assert!(key.contains("temp"));
        assert!(!key.contains("."));
    }

    #[test]
    fn forbidden_paths_are_rejected() {
        assert!(is_forbidden_path(Path::new(r"C:\Windows\System32\drivers")));
        assert!(is_forbidden_path(Path::new(r"C:\Program Files\App")));
        assert!(!is_forbidden_path(Path::new(r"C:\Windows\Temp\cache")));
    }
}
