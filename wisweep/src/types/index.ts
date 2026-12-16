// 文件分类
export type FileCategory =
  | 'system_temp'
  | 'app_cache'
  | 'log'
  | 'build_artifact'
  | 'old_backup'
  | 'large_file'
  | 'download_residue'
  | 'empty_folder'
  | 'system_protected'
  | 'other';

export const CategoryLabels: Record<FileCategory, string> = {
  system_temp: '系统临时文件',
  app_cache: '应用程序缓存',
  log: '日志文件',
  build_artifact: '构建产物',
  old_backup: '旧版备份文件',
  large_file: '大文件',
  download_residue: '下载残留',
  empty_folder: '空文件夹',
  system_protected: '系统保护文件',
  other: '其它',
};

export const CategoryColors: Record<FileCategory, string> = {
  system_temp: '#FF6B6B',
  app_cache: '#4ECDC4',
  log: '#95E1D3',
  build_artifact: '#F38181',
  old_backup: '#AA96DA',
  large_file: '#FCBAD3',
  download_residue: '#A8D8EA',
  empty_folder: '#DFE6E9',
  system_protected: '#636E72',
  other: '#B2BEC3',
};

// 文件信息
export interface FileInfo {
  path: string;
  size: number;
  is_dir: boolean;
  created_time: number | null;
  modified_time: number | null;
  accessed_time: number | null;
  extension: string | null;
  categories: FileCategory[];
  weight: number;
  is_protected: boolean;
  protection_reason: string | null;
  is_in_use: boolean;
  recommendation_reason: string | null;
}

// 空文件夹信息
export interface EmptyFolderInfo {
  path: string;
  depth: number;
  can_merge: boolean;
  empty_children_count: number;
}

// 扫描配置
export interface ScanConfig {
  paths: string[];
  recursive: boolean;
  max_depth: number | null;
  include_hidden: boolean;
  include_system: boolean;
  min_file_size: number;
  exclude_patterns: string[];
  large_file_threshold: number;
  temp_file_age_days: number;
  scan_empty_folders: boolean;
  detect_duplicates: boolean;
}

// 扫描进度
export interface ScanProgress {
  current_path: string;
  scanned_count: number;
  candidate_count: number;
  empty_folder_count: number;
  dir_count: number;
  is_scanning: boolean;
  is_paused: boolean;
}

// 扫描结果
export interface ScanResult {
  scan_id: string;
  paths: string[];
  start_time: number;
  end_time: number | null;
  duration_ms: number;
  total_files: number;
  total_dirs: number;
  candidates: FileInfo[];
  empty_folders: EmptyFolderInfo[];
  category_stats: Record<string, CategoryStats>;
  total_releasable_size: number;
  cleaned_count: number;
  cleaned_size: number;
  config: string;
}

export interface CategoryStats {
  count: number;
  total_size: number;
}

// 磁盘空间信息
export interface DiskSpaceInfo {
  path: string;
  total_space: number;
  used_space: number;
  available_space: number;
}

// 磁盘清理：分析结果类型
export type DiskTargetCategory = 'system' | 'software' | 'large_file';
export type DiskTargetSection = 'recommended' | 'optional';
export type DiskTargetAction = 'directory_contents' | 'exact_files';
export type DiskTargetRisk = 'safe' | 'review';

export interface DiskCleanupTarget {
  id: string;
  name: string;
  category: DiskTargetCategory;
  section: DiskTargetSection;
  icon: string;
  description: string;
  paths: string[];
  action: DiskTargetAction;
  risk: DiskTargetRisk;
  size: number;
  file_count: number;
  recommended: boolean;
}

export interface DiskCleanupAnalysis {
  id: string;
  drive: string;
  drive_root: string;
  disk: DiskSpaceInfo;
  targets: DiskCleanupTarget[];
  total_releasable_size: number;
  recommended_size: number;
  scanned_at: number;
}

// 大文件与重复文件专清
export type FileToolCategory = 'video' | 'music' | 'document' | 'image' | 'archive' | 'installer' | 'other';

export interface ToolFile {
  id: string;
  path: string;
  name: string;
  size: number;
  modified_time: number;
  category: FileToolCategory;
  group_id: string | null;
}

export interface LargeFileAnalysis {
  id: string;
  files: ToolFile[];
  total_size: number;
}

export interface DuplicateGroup {
  id: string;
  files: ToolFile[];
  wasted_size: number;
}

export interface DuplicateAnalysis {
  id: string;
  groups: DuplicateGroup[];
  total_wasted_size: number;
  total_files: number;
}

export interface MoveResult {
  moved_count: number;
  failed_count: number;
  moved_size: number;
  failures: [string, string][];
}

// 微信 / QQ 专清
export type MessengerKind = 'wechat' | 'qq';
export type MessengerCategory = 'chat_video' | 'chat_image' | 'received_file' | 'cache' | 'log' | 'moments' | 'voice';

export interface MessengerFile {
  id: string;
  path: string;
  name: string;
  size: number;
  modified_time: number;
  category: MessengerCategory;
  group: string | null;
}

export interface MessengerAnalysis {
  id: string;
  kind: MessengerKind;
  root: string;
  files: MessengerFile[];
  total_size: number;
}

// 隐私清理
export type PrivacyCategoryId =
  | 'sensitive_files' | 'other_sensitive' | 'finance' | 'shopping' | 'medical'
  | 'adult' | 'passwords' | 'browser_history' | 'file_access' | 'system_traces' | 'usb_traces';

export interface PrivacyItem {
  id: string;
  category: PrivacyCategoryId;
  title: string;
  detail: string;
  path: string;
  size: number;
  modified_time: number;
}

export interface PrivacyAnalysis {
  id: string;
  items: PrivacyItem[];
  total_count: number;
}

// 碎片清理
export interface DriveFragmentInfo {
  drive: string;
  total_bytes: number;
  used_bytes: number;
  fragmented_files: number;
  fragmented_size: number;
  scanned_files: number;
  fragmentation_rate: number;
  heatmap: number[];
  note?: string;
}

export interface FragmentAnalysis {
  id: string;
  drives: DriveFragmentInfo[];
  note?: string;
}

// 文件粉碎
export interface ShredderFile {
  id: string;
  name: string;
  path: string;
  size: number;
  modified_time: number;
}

export interface ShredderHistoryItem {
  id: string;
  name: string;
  path: string;
  size: number;
  shredded_time: number;
  success: boolean;
  error: string | null;
}

export interface ShredderState {
  files: ShredderFile[];
  history: ShredderHistoryItem[];
}

// 清理模式
export type CleanupMode = 'recycle_bin' | 'permanent' | 'secure_wipe';

export const CleanupModeLabels: Record<CleanupMode, string> = {
  recycle_bin: '移至回收站',
  permanent: '永久删除',
  secure_wipe: '安全擦除',
};

export const FileToolCategoryLabels: Record<FileToolCategory, string> = {
  video: '视频',
  music: '音乐',
  document: '文档',
  image: '图片',
  archive: '压缩包',
  installer: '安装包',
  other: '其他',
};

export const MessengerCategoryLabels: Record<MessengerCategory, string> = {
  chat_video: '聊天视频',
  chat_image: '聊天图片',
  received_file: '接收文件',
  cache: '缓存',
  log: '日志',
  moments: '朋友圈',
  voice: '聊天语音',
};

export const PrivacyCategoryLabels: Record<PrivacyCategoryId, string> = {
  sensitive_files: '文件敏感隐私',
  other_sensitive: '其他敏感隐私',
  finance: '财富安全隐私',
  shopping: '网购痕迹',
  medical: '医疗信息隐私',
  adult: '成人敏感隐私',
  passwords: '泄露帐号密码',
  browser_history: '上网浏览历史',
  file_access: '文件访问记录',
  system_traces: '系统使用痕迹',
  usb_traces: 'USB 使用痕迹',
};

// 清理结果
export interface CleanupResult {
  scan_id: string;
  cleanup_time: number;
  mode: CleanupMode;
  success_items: CleanupItem[];
  failed_items: FailedCleanupItem[];
  success_count: number;
  failed_count: number;
  released_size: number;
}

export interface CleanupItem {
  path: string;
  size: number;
  cleanup_time: number;
}

export interface FailedCleanupItem {
  path: string;
  size: number;
  reason: string;
}

// 清理进度
export interface CleanupProgress {
  current_file: string;
  processed_count: number;
  total_count: number;
  released_size: number;
  is_cleaning: boolean;
}

// 分类规则
export interface ClassificationRule {
  id: string;
  name: string;
  pattern_type: 'glob' | 'regex' | 'path_contains';
  patterns: string[];
  category: FileCategory;
  base_weight: number;
  time_threshold_days: number | null;
  time_weight_bonus: number;
  size_threshold: number | null;
  size_weight_bonus: number;
  is_protection: boolean;
  enabled: boolean;
  description: string | null;
}

// 收藏路径
export interface FavoritePath {
  id: number;
  path: string;
  alias: string | null;
  created_at: number;
}
