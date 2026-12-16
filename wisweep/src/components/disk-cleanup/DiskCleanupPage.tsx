import { useEffect, useMemo, useState, type MouseEvent as ReactMouseEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import {
  AlertTriangle,
  CheckSquare,
  Code,
  Copy,
  Eraser,
  FileClock,
  FileText,
  Folder,
  Globe,
  HardDrive,
  Image,
  Info,
  Loader2,
  MessageSquare,
  Package,
  RefreshCw,
  Shield,
  Sparkles,
  Square,
  Trash2,
  type LucideIcon,
} from 'lucide-react';
import { usePathContextMenu } from '../common';
import { useAppStore } from '../../stores';
import type { DiskCleanupTarget, DiskTargetCategory, MoveResult } from '../../types';
import { formatSize } from '../../utils/format';
import './DiskCleanupPage.css';

type ModuleKey =
  | 'all'
  | 'system'
  | 'software'
  | 'large_file'
  | 'wechat'
  | 'qq'
  | 'browser'
  | 'developer'
  | 'duplicates'
  | 'privacy'
  | 'shredder';

interface ModuleItem {
  key: ModuleKey;
  label: string;
  icon: LucideIcon;
  implemented: boolean;
}

const modules: ModuleItem[] = [
  { key: 'all', label: 'C盘瘦身', icon: Sparkles, implemented: true },
  { key: 'system', label: '系统垃圾清理', icon: Trash2, implemented: true },
  { key: 'software', label: '软件垃圾清理', icon: Package, implemented: true },
  { key: 'large_file', label: '大文件清理', icon: HardDrive, implemented: true },
  { key: 'wechat', label: '微信专清', icon: MessageSquare, implemented: true },
  { key: 'qq', label: 'QQ 专清', icon: MessageSquare, implemented: true },
  { key: 'browser', label: '浏览器缓存', icon: Globe, implemented: true },
  { key: 'developer', label: '开发工具缓存', icon: Code, implemented: true },
  { key: 'duplicates', label: '重复文件清理', icon: Copy, implemented: true },
  { key: 'privacy', label: '隐私清理', icon: Shield, implemented: true },
  { key: 'shredder', label: '文件粉碎', icon: Eraser, implemented: true },
];

const targetIcons: Record<string, LucideIcon> = {
  temp: FileClock,
  report: FileText,
  update: RefreshCw,
  prefetch: FileClock,
  crash: AlertTriangle,
  image: Image,
  chrome: Globe,
  edge: Globe,
  brave: Globe,
  firefox: Globe,
  wechat: MessageSquare,
  qq: MessageSquare,
  installer: Package,
  adobe: Package,
  nvidia: Package,
  code: Code,
  package: Package,
  file: FileText,
  wps: Package,
  video: FileText,
  download: Package,
};

const categoryTabs: { key: DiskTargetCategory | 'all'; label: string }[] = [
  { key: 'all', label: '全部' },
  { key: 'system', label: '系统盘清理' },
  { key: 'software', label: '软件搬家' },
  { key: 'large_file', label: '大文件搬家' },
];

function iconFor(target: DiskCleanupTarget): LucideIcon {
  return targetIcons[target.icon] ?? Folder;
}

export function DiskCleanupPage() {
  const {
    diskAnalysis,
    isAnalyzingDisk,
    diskAnalysisError,
    selectedDiskTargets,
    cleanupMode,
    setCleanupMode,
    isCleaning,
    analyzeDiskCleanup,
    toggleDiskTarget,
    selectDiskTargets,
    clearDiskTargetSelection,
    cleanupDiskTargets,
    setActiveTab,
  } = useAppStore();
  const { openMenu, contextMenu } = usePathContextMenu();

  const [module, setModule] = useState<ModuleKey>('all');
  const [category, setCategory] = useState<DiskTargetCategory | 'all'>('all');
  const [moveTarget, setMoveTarget] = useState('');

  useEffect(() => {
    if (!diskAnalysis && !isAnalyzingDisk) {
      analyzeDiskCleanup().catch(() => undefined);
    }
  }, [diskAnalysis, isAnalyzingDisk, analyzeDiskCleanup]);

  const targets = diskAnalysis?.targets ?? [];

  const visibleTargets = useMemo(() => {
    let result = targets;
    if (category !== 'all') {
      result = result.filter(target => target.category === category);
    }
    switch (module) {
      case 'wechat':
        return result.filter(target => target.id === 'wechat-cache');
      case 'qq':
        return result.filter(target => target.id === 'qq-cache');
      case 'browser':
        return result.filter(
          target => ['chrome-cache', 'edge-cache', 'brave-cache', 'firefox-cache'].includes(target.id),
        );
      case 'developer':
        return result.filter(
          target => ['ide-cache', 'developer-package-cache'].includes(target.id),
        );
      default:
        return result;
    }
  }, [targets, category, module]);

  const selectedTargets = useMemo(
    () => targets.filter(target => selectedDiskTargets.has(target.id)),
    [targets, selectedDiskTargets],
  );
  const selectedSize = selectedTargets.reduce((sum, target) => sum + target.size, 0);
  const recommendedTargets = visibleTargets.filter(target => target.section === 'recommended');
  const optionalTargets = visibleTargets.filter(target => target.section === 'optional');
  const usedPercent = diskAnalysis && diskAnalysis.disk.total_space > 0
    ? Math.min(100, (diskAnalysis.disk.used_space / diskAnalysis.disk.total_space) * 100)
    : 0;
  const releasablePercent = diskAnalysis && diskAnalysis.disk.total_space > 0
    ? Math.min(100 - usedPercent, (diskAnalysis.total_releasable_size / diskAnalysis.disk.total_space) * 100)
    : 0;

  const handleModuleClick = (key: ModuleKey) => {
    if (key === 'duplicates' || key === 'privacy' || key === 'shredder') {
      setActiveTab(key);
      return;
    }
    setModule(key);
    if (key === 'system' || key === 'software' || key === 'large_file') {
      setCategory(key);
    } else {
      setCategory('all');
    }
  };

  const runCleanup = async () => {
    if (isCleaning || selectedTargets.length === 0) return;
    const confirmed = window.confirm(
      `确认清理选中的 ${selectedTargets.length} 项（预计释放 ${formatSize(selectedSize)}）？\n清理方式：${cleanupMode === 'recycle_bin' ? '移至回收站' : '永久删除'}`,
    );
    if (!confirmed) return;
    try {
      await cleanupDiskTargets(cleanupMode);
    } catch (error) {
      window.alert(`清理失败: ${error}`);
    }
  };

  const handleOneClickSlim = async () => {
    if (isCleaning || recommendedTargets.length === 0) return;
    const size = recommendedTargets.reduce((sum, target) => sum + target.size, 0);
    const confirmed = window.confirm(
      `一键瘦身后将清理 ${recommendedTargets.length} 项推荐内容（预计释放 ${formatSize(size)}）。是否继续？`,
    );
    if (!confirmed) return;
    selectDiskTargets(recommendedTargets.map(target => target.id));
    try {
      await cleanupDiskTargets(cleanupMode);
    } catch (error) {
      window.alert(`清理失败: ${error}`);
    }
  };

  const handleReanalyze = async () => {
    try {
      await analyzeDiskCleanup(diskAnalysis?.drive);
    } catch (error) {
      window.alert(`分析失败: ${error}`);
    }
  };

  const handleMove = async () => {
    if (!diskAnalysis || selectedTargets.length === 0 || !moveTarget) return;
    if (!window.confirm(`确认将选中的 ${selectedTargets.length} 项搬到 ${moveTarget}？`)) return;
    try {
      const result = await invoke<MoveResult>('move_disk_targets', {
        analysisId: diskAnalysis.id,
        targetIds: selectedTargets.map(target => target.id),
        targetDir: moveTarget,
      });
      if (result.failed_count > 0) {
        window.alert(`${result.failed_count} 项搬迁失败：${result.failures.map(f => f[1]).join('；')}`);
      } else {
        window.alert(`已搬移 ${result.moved_count} 项，共 ${formatSize(result.moved_size)}`);
      }
      await analyzeDiskCleanup(diskAnalysis.drive);
    } catch (error) {
      window.alert(`搬迁失败: ${error}`);
    }
  };

  return (
    <div className="disk-cleanup-page">
      <aside className="cleanup-modules" aria-label="清理模块">
        <div className="modules-title">清理项目</div>
        {modules.map(item => {
          const Icon = item.icon;
          return (
            <button
              key={item.key}
              className={`module-item ${module === item.key ? 'active' : ''} ${item.implemented ? '' : 'disabled'}`}
              onClick={() => item.implemented && handleModuleClick(item.key)}
              disabled={!item.implemented}
              title={item.implemented ? item.label : `${item.label}：当前版本未实现`}
            >
              <Icon size={17} />
              <span>{item.label}</span>
              {!item.implemented && <small>未实现</small>}
            </button>
          );
        })}
        <div className="module-honest-note">
          <Info size={14} />
          <span>未实现的入口不会生成假数据，也不会误删文件。</span>
        </div>
      </aside>

      <section className="cleanup-main">
        <header className="cleanup-hero">
          <div className="hero-info">
            {isAnalyzingDisk && !diskAnalysis ? (
              <>
                <h2><Loader2 size={22} className="spin" /> 正在分析磁盘...</h2>
                <p>正在统计系统缓存、应用缓存和大文件，请稍候</p>
              </>
            ) : diskAnalysisError && !diskAnalysis ? (
              <>
                <h2>磁盘分析失败</h2>
                <p>{diskAnalysisError}</p>
                <button className="btn btn-primary" onClick={handleReanalyze}>
                  <RefreshCw size={16} /> 重试
                </button>
              </>
            ) : diskAnalysis ? (
              <>
                <h2>
                  发现 <strong>{formatSize(diskAnalysis.total_releasable_size)}</strong> 可释放，
                  已勾选 <strong>{formatSize(selectedSize)}</strong>
                </h2>
                <div
                  className="capacity-bar"
                  role="progressbar"
                  aria-label="磁盘占用与可释放空间"
                  aria-valuenow={Math.round(usedPercent)}
                  aria-valuemin={0}
                  aria-valuemax={100}
                >
                  <span className="capacity-used" style={{ width: `${usedPercent}%` }} />
                  <span
                    className="capacity-releasable"
                    style={{ left: `${usedPercent}%`, width: `${releasablePercent}%` }}
                  />
                </div>
                <div className="capacity-stats">
                  <span>{diskAnalysis.drive} 总容量 {formatSize(diskAnalysis.disk.total_space)}</span>
                  <span>已用 {formatSize(diskAnalysis.disk.used_space)}</span>
                  <span>可用 {formatSize(diskAnalysis.disk.available_space)}</span>
                </div>
              </>
            ) : (
              <>
                <h2>磁盘清理</h2>
                <p>尚未分析磁盘</p>
              </>
            )}
          </div>

          <div className="hero-actions">
            <label className="mode-select">
              <span>清理方式</span>
              <select
                value={cleanupMode}
                onChange={event => setCleanupMode(event.target.value as typeof cleanupMode)}
                disabled={isCleaning}
              >
                <option value="recycle_bin">移至回收站</option>
                <option value="permanent">永久删除</option>
              </select>
            </label>
            <button
              className="slim-button"
              onClick={handleOneClickSlim}
              disabled={isCleaning || isAnalyzingDisk || recommendedTargets.length === 0}
            >
              <Sparkles size={18} />
              一键瘦身
            </button>
          </div>
        </header>

        <nav className="cleanup-tabs" aria-label="清理分类">
          {categoryTabs.map(tab => {
            const count = tab.key === 'all'
              ? targets.length
              : targets.filter(target => target.category === tab.key).length;
            return (
              <button
                key={tab.key}
                className={category === tab.key ? 'active' : ''}
                onClick={() => { setCategory(tab.key); setModule(tab.key === 'all' ? 'all' : tab.key); }}
              >
                {tab.label} <span>({count})</span>
              </button>
            );
          })}
        </nav>

        <div className="cleanup-toolbar">
          <div className="toolbar-left">
            <button
              className="btn btn-sm"
              onClick={() => selectDiskTargets(visibleTargets.map(target => target.id))}
              disabled={visibleTargets.length === 0}
            >
              全选当前
            </button>
            <button className="btn btn-sm" onClick={clearDiskTargetSelection} disabled={selectedTargets.length === 0}>
              清空选择
            </button>
            <span className="selection-summary">
              已选 {selectedTargets.length} 项 / {formatSize(selectedSize)} · 右键打开路径
            </span>
          </div>
          <div className="toolbar-right">
            {(category === 'software' || category === 'large_file') && (
              <>
                <input
                  className="toolbar-move-input"
                  value={moveTarget}
                  onChange={event => setMoveTarget(event.target.value)}
                  placeholder="搬家目标文件夹"
                />
                <button className="btn btn-sm" onClick={async () => {
                  const picked = await open({ directory: true, title: '选择搬家目标文件夹' });
                  if (typeof picked === 'string') setMoveTarget(picked);
                }}>
                  选择目标
                </button>
                <button className="btn btn-sm" onClick={handleMove} disabled={!moveTarget || selectedTargets.length === 0 || isCleaning}>
                  搬家选中
                </button>
              </>
            )}
            <button className="btn btn-sm" onClick={handleReanalyze} disabled={isAnalyzingDisk || isCleaning}>
              <RefreshCw size={14} className={isAnalyzingDisk ? 'spin' : ''} />
              重新分析
            </button>
            <button className="btn btn-danger" onClick={runCleanup} disabled={selectedTargets.length === 0 || isCleaning}>
              <Trash2 size={16} />
              清理选中
            </button>
          </div>
        </div>

        {isAnalyzingDisk && diskAnalysis && (
          <div className="analysis-notice"><Loader2 size={14} className="spin" /> 正在更新分析结果...</div>
        )}

        <div className="cleanup-content">
          <TargetSection
            title="推荐清理"
            hint="已验证为缓存或临时数据，默认勾选"
            targets={recommendedTargets}
            selected={selectedDiskTargets}
            onToggle={toggleDiskTarget}
            onOpenMenu={openMenu}
          />
          <TargetSection
            title="请确认清理"
            hint="这些项目可能包含您仍需要的文件，请逐项确认"
            targets={optionalTargets}
            selected={selectedDiskTargets}
            onToggle={toggleDiskTarget}
            onOpenMenu={openMenu}
          />
          {visibleTargets.length === 0 && !isAnalyzingDisk && (
            <div className="no-targets">
              <Folder size={40} />
              <h3>当前分类未发现可清理项目</h3>
              <p>可以切换分类，或点击“重新分析”重新扫描磁盘。</p>
            </div>
          )}
          <div className="unsupported-note">
            <Info size={15} />
            <span>
              未落地：不常用软件卸载与应用使用频率统计需要安装使用记录；隐私清理仅扫描本地痕迹和文件名关键词，
              不读取文件内容，也不提供假入口或假数据。
            </span>
          </div>
        </div>
      </section>
      {contextMenu}
    </div>
  );
}

interface TargetSectionProps {
  title: string;
  hint: string;
  targets: DiskCleanupTarget[];
  selected: Set<string>;
  onToggle: (id: string) => void;
  onOpenMenu: (event: ReactMouseEvent, paths: string[]) => void;
}

function TargetSection({ title, hint, targets, selected, onToggle, onOpenMenu }: TargetSectionProps) {
  if (targets.length === 0) return null;

  return (
    <section className="target-section">
      <div className="section-header">
        <h3>{title}</h3>
        <span>{hint}</span>
        <strong>{targets.length} 项 · {formatSize(targets.reduce((sum, t) => sum + t.size, 0))}</strong>
      </div>
      <div className="target-grid">
        {targets.map(target => {
          const Icon = iconFor(target);
          const isSelected = selected.has(target.id);
          return (
            <button
              key={target.id}
              type="button"
              className={`target-card ${isSelected ? 'selected' : ''} risk-${target.risk}`}
              onClick={() => onToggle(target.id)}
              onContextMenu={event => onOpenMenu(event, target.paths)}
              title={target.paths.join('\n')}
              aria-pressed={isSelected}
            >
              <span className="card-check">
                {isSelected ? <CheckSquare size={16} /> : <Square size={16} />}
              </span>
              <span className={`card-icon category-${target.category}`}>
                <Icon size={26} />
              </span>
              <span className="card-name">{target.name}</span>
              <span className="card-size">{formatSize(target.size)}</span>
              <span className="card-description">{target.description}</span>
              <span className="card-meta">
                {target.file_count} 个文件 · {target.risk === 'safe' ? '安全' : '需确认'}
              </span>
            </button>
          );
        })}
      </div>
    </section>
  );
}
