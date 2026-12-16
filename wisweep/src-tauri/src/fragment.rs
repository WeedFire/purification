//! 磁盘碎片分析与整理。
//!
//! Windows 下通过 `FSCTL_GET_RETRIEVAL_POINTERS` 读取文件 extent 分布，
//! 统计大文件碎片情况并生成 16x8 热力图；整理委托给系统 `defrag.exe`。

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[cfg(windows)]
use walkdir::WalkDir;

const MAX_SCAN_FILES_PER_DRIVE: usize = 300;
const LARGE_FILE_THRESHOLD: u64 = 4 * 1024 * 1024;
const HEATMAP_WIDTH: usize = 16;
const HEATMAP_HEIGHT: usize = 8;
const HEATMAP_CELLS: usize = HEATMAP_WIDTH * HEATMAP_HEIGHT;

#[cfg(windows)]
const MAX_EXTENT_RETRIES: usize = 4;
#[cfg(windows)]
const FSCTL_GET_RETRIEVAL_POINTERS: u32 = 0x0009002C;
#[cfg(windows)]
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
#[cfg(windows)]
const ERROR_MORE_DATA: i32 = 234;

/// 单个固定盘的碎片统计
#[derive(Clone, Serialize, Deserialize)]
pub struct DriveFragmentInfo {
    pub drive: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub fragmented_files: u64,
    pub fragmented_size: u64,
    pub scanned_files: u64,
    /// 碎片文件占已扫描文件的比例，取值 0.0 ~ 1.0
    pub fragmentation_rate: f64,
    /// 16x8 = 128 个格子，值 0-4 表示被碎片文件覆盖的强度，未覆盖为 0
    pub heatmap: Vec<u8>,
}

/// 全盘碎片分析结果
#[derive(Clone, Serialize, Deserialize)]
pub struct FragmentAnalysis {
    pub id: String,
    pub drives: Vec<DriveFragmentInfo>,
    /// 平台限制或扫描说明；Windows 下通常为空
    #[serde(default)]
    pub note: String,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Clone, Copy)]
struct RetrievalExtent {
    next_vcn: i64,
    lcn: i64,
}

/// Win32 `RETRIEVAL_POINTERS_BUFFER`，`extents` 为 1 元素数组（可变长度缓冲区头部）
#[cfg(windows)]
#[repr(C)]
struct RetrievalPointersBuffer {
    extent_count: u32,
    starting_vcn: i64,
    extents: [RetrievalExtent; 1],
}

#[cfg(windows)]
struct FileExtent {
    lcn: i64,
    length_clusters: u64,
}

/// 分析所有固定盘的碎片情况。
///
/// 非 Windows 平台返回空 `drives`，并通过 `note` 说明原因。
pub fn analyze() -> FragmentAnalysis {
    let mut analysis = FragmentAnalysis {
        id: Uuid::new_v4().to_string(),
        drives: Vec::new(),
        note: String::new(),
    };

    #[cfg(not(windows))]
    {
        analysis.note = "碎片分析仅支持 Windows 平台".to_string();
    }

    #[cfg(windows)]
    {
        for drive in enumerate_fixed_drives() {
            if let Some(info) = analyze_drive(&drive) {
                analysis.drives.push(info);
            }
        }
    }

    analysis
}

/// 调用系统碎片整理工具整理指定盘符，返回捕获的 stdout/stderr。
///
/// 进程启动失败或退出码非 0 时返回错误，不伪造成功结果。
pub fn defrag_drive(drive: &str) -> Result<String, String> {
    let trimmed = drive.trim().trim_end_matches('\\');
    let bytes = trimmed.as_bytes();
    if bytes.len() != 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return Err(format!("无效的盘符（应为 C: 或 C:\\）: {}", drive));
    }
    let normalized = format!("{}:", trimmed.to_ascii_uppercase());

    let output = std::process::Command::new("defrag.exe")
        .arg(&normalized)
        .arg("/O")
        .arg("/V")
        .output()
        .map_err(|e| format!("无法启动 defrag.exe: {}", e))?;

    let mut captured = String::new();
    captured.push_str(&String::from_utf8_lossy(&output.stdout));
    if !output.stderr.is_empty() {
        if !captured.is_empty() && !captured.ends_with('\n') {
            captured.push('\n');
        }
        captured.push_str(&String::from_utf8_lossy(&output.stderr));
    }

    if !output.status.success() {
        return Err(format!(
            "defrag.exe 执行失败（退出码 {:?}）:\n{}",
            output.status.code(),
            captured
        ));
    }

    Ok(captured)
}

/// 枚举 C-Z 中已存在且可用的固定盘
#[cfg(windows)]
fn enumerate_fixed_drives() -> Vec<String> {
    use winapi::shared::minwindef::DWORD;
    use winapi::um::fileapi::{GetDriveTypeW, GetLogicalDrives};
    use winapi::um::winbase::DRIVE_FIXED;

    let mut drives = Vec::new();
    let mask: DWORD = unsafe { GetLogicalDrives() };

    for index in 2u32..=25u32 {
        if mask & (1u32 << index) == 0 {
            continue;
        }
        let letter = (b'A' + index as u8) as char;
        let root = format!("{}:\\", letter);
        let root_wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();
        if unsafe { GetDriveTypeW(root_wide.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        if !std::path::Path::new(&root).exists() {
            continue;
        }
        drives.push(root);
    }

    drives
}

#[cfg(windows)]
fn analyze_drive(root: &str) -> Option<DriveFragmentInfo> {
    use winapi::shared::ntdef::ULARGE_INTEGER;
    use winapi::um::fileapi::{GetDiskFreeSpaceExW, GetDiskFreeSpaceW};

    let root_wide: Vec<u16> = root.encode_utf16().chain(std::iter::once(0)).collect();

    // GetDiskFreeSpaceW 同时提供 cluster 大小、总 cluster 数和空闲 cluster 数，
    // 供 LCN -> 热力图格子映射使用。
    let mut sectors_per_cluster: u32 = 0;
    let mut bytes_per_sector: u32 = 0;
    let mut free_clusters: u32 = 0;
    let mut total_clusters: u32 = 0;
    let cluster_info_ok = unsafe {
        GetDiskFreeSpaceW(
            root_wide.as_ptr(),
            &mut sectors_per_cluster,
            &mut bytes_per_sector,
            &mut free_clusters,
            &mut total_clusters,
        )
    } != 0;
    let cluster_bytes = if cluster_info_ok {
        sectors_per_cluster as u64 * bytes_per_sector as u64
    } else {
        0
    };

    // 64 位容量用 GetDiskFreeSpaceExW，避免大容量盘上 32 位字段溢出
    let mut free_bytes: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let mut total_bytes_raw: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let mut available_bytes: ULARGE_INTEGER = unsafe { std::mem::zeroed() };
    let (total_bytes, used_bytes) = if unsafe {
        GetDiskFreeSpaceExW(
            root_wide.as_ptr(),
            &mut free_bytes,
            &mut total_bytes_raw,
            &mut available_bytes,
        )
    } != 0
    {
        let total = unsafe { *total_bytes_raw.QuadPart() };
        let free = unsafe { *free_bytes.QuadPart() };
        (total, total.saturating_sub(free))
    } else if cluster_info_ok && cluster_bytes > 0 {
        let total = total_clusters as u64 * cluster_bytes;
        let free = free_clusters as u64 * cluster_bytes;
        (total, total.saturating_sub(free))
    } else {
        return None;
    };

    let total_clusters_u64 = if total_clusters > 0 {
        total_clusters as u64
    } else if cluster_bytes > 0 {
        total_bytes / cluster_bytes
    } else {
        0
    };

    let mut heatmap = vec![0u8; HEATMAP_CELLS];
    let mut scanned_files = 0u64;
    let mut fragmented_files = 0u64;
    let mut fragmented_size = 0u64;

    for entry in WalkDir::new(root)
        .follow_links(false)
        .max_depth(12)
        .into_iter()
        .filter_map(|result| result.ok())
    {
        if scanned_files >= MAX_SCAN_FILES_PER_DRIVE as u64 {
            break;
        }
        if !entry.file_type().is_file() {
            continue;
        }
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(_) => continue,
        };
        if metadata.len() < LARGE_FILE_THRESHOLD {
            continue;
        }
        scanned_files += 1;

        let extents = match read_file_extents(entry.path()) {
            Some(extents) if !extents.is_empty() => extents,
            // FSCTL 失败（权限、非 NTFS、文件被锁等）时跳过，不伪造数据
            _ => continue,
        };
        if extents.len() <= 1 {
            continue;
        }

        fragmented_files += 1;
        fragmented_size += metadata.len();
        if cluster_info_ok && total_clusters_u64 > 0 {
            paint_heatmap(&mut heatmap, &extents, total_clusters_u64);
        }
    }

    let fragmentation_rate = if scanned_files == 0 {
        0.0
    } else {
        fragmented_files as f64 / scanned_files as f64
    };

    Some(DriveFragmentInfo {
        drive: root.to_string(),
        total_bytes,
        used_bytes,
        fragmented_files,
        fragmented_size,
        scanned_files,
        fragmentation_rate,
        heatmap,
    })
}

#[cfg(windows)]
fn read_file_extents(path: &std::path::Path) -> Option<Vec<FileExtent>> {
    use std::os::windows::ffi::OsStrExt;
    use std::ptr;
    use winapi::um::fileapi::{CreateFileW, OPEN_EXISTING};
    use winapi::um::handleapi::{CloseHandle, INVALID_HANDLE_VALUE};
    use winapi::um::winnt::{
        FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GENERIC_READ,
        HANDLE,
    };

    let path_wide: Vec<u16> = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle: HANDLE = unsafe {
        CreateFileW(
            path_wide.as_ptr(),
            GENERIC_READ,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }

    let extents = read_extents_from_handle(handle);
    unsafe {
        CloseHandle(handle);
    }
    extents
}

#[cfg(windows)]
fn read_extents_from_handle(handle: winapi::um::winnt::HANDLE) -> Option<Vec<FileExtent>> {
    use std::ptr;
    use winapi::shared::minwindef::{DWORD, LPVOID};
    use winapi::um::errhandlingapi::GetLastError;
    use winapi::um::ioapiset::DeviceIoControl;

    // FSCTL_GET_RETRIEVAL_POINTERS 的输入是起始 VCN（LARGE_INTEGER），此处从 0 开始
    let mut starting_vcn_input: u64 = 0u64;
    let mut capacity: usize = 16;

    for _ in 0..MAX_EXTENT_RETRIES {
        let buffer_len = std::mem::size_of::<RetrievalPointersBuffer>()
            + (capacity - 1) * std::mem::size_of::<RetrievalExtent>();
        let mut buffer = vec![0u8; buffer_len];
        let pointers = buffer.as_mut_ptr() as *mut RetrievalPointersBuffer;
        let mut bytes_returned: DWORD = 0;

        let succeeded = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_GET_RETRIEVAL_POINTERS,
                &mut starting_vcn_input as *mut u64 as LPVOID,
                std::mem::size_of::<u64>() as DWORD,
                pointers as LPVOID,
                buffer_len as DWORD,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };

        if succeeded != 0 {
            let extent_count = unsafe { (*pointers).extent_count } as usize;
            if extent_count == 0 {
                return None;
            }
            let mut result = Vec::with_capacity(extent_count);
            let mut vcn = unsafe { (*pointers).starting_vcn };
            for index in 0..extent_count {
                let extent = unsafe { *(*pointers).extents.as_ptr().add(index) };
                let length = extent.next_vcn.saturating_sub(vcn);
                // LCN 为 -1 表示稀疏/未分配区域，跳过
                if extent.lcn >= 0 && length > 0 {
                    result.push(FileExtent {
                        lcn: extent.lcn,
                        length_clusters: length as u64,
                    });
                }
                vcn = extent.next_vcn;
            }
            return Some(result);
        }

        let error = unsafe { GetLastError() } as i32;
        if error != ERROR_INSUFFICIENT_BUFFER && error != ERROR_MORE_DATA {
            return None;
        }

        // 缓冲区不足时，API 会在 extent_count 中写入所需数量
        let required = unsafe { (*pointers).extent_count } as usize;
        capacity = if required > capacity {
            required
        } else {
            capacity.saturating_mul(2)
        };
    }

    None
}

#[cfg(windows)]
fn paint_heatmap(heatmap: &mut [u8], extents: &[FileExtent], total_clusters: u64) {
    for extent in extents {
        let start = ((extent.lcn as u128 * HEATMAP_CELLS as u128) / total_clusters as u128) as usize;
        let end_lcn = (extent.lcn as u64).saturating_add(extent.length_clusters);
        let end = ((end_lcn as u128 * HEATMAP_CELLS as u128) / total_clusters as u128) as usize;
        let last = end.min(HEATMAP_CELLS - 1);
        if start > last {
            continue;
        }
        for cell in &mut heatmap[start..=last] {
            *cell = (*cell).saturating_add(1).min(4);
        }
    }
}
