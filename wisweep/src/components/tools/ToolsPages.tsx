import { useCallback, useEffect, useMemo, useState, type ReactNode } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open } from '@tauri-apps/plugin-dialog';
import {
  CheckSquare,
  FileText,
  FolderOpen,
  HardDrive,
  Image,
  Info,
  Play,
  RefreshCw,
  Shield,
  Square,
  Trash2,
  Video,
} from 'lucide-react';
import { usePathContextMenu } from '../common';
import { useAppStore } from '../../stores';
import {
  FileToolCategoryLabels,
  MessengerCategoryLabels,
  PrivacyCategoryLabels,
  type CleanupMode,
  type CleanupResult,
  type DuplicateAnalysis,
  type FileToolCategory,
  type FragmentAnalysis,
  type LargeFileAnalysis,
  type MessengerAnalysis,
  type MessengerCategory,
  type MessengerKind,
  type MoveResult,
  type PrivacyAnalysis,
  type PrivacyCategoryId,
  type ShredderState,
} from '../../types';
import { formatDate, formatSize } from '../../utils/format';
import './ToolsPages.css';

const toMillis = (timestamp: number) => (timestamp > 1_000_000_000_000 ? timestamp : timestamp * 1000);

function modeLabel(mode: CleanupMode) {
  return mode === 'recycle_bin' ? '移至回收站' : '永久删除';
}

async function confirmAndDelete(
  label: string,
  mode: CleanupMode,
  files: { path: string }[],
  invokeName: string,
  payload: Record<string, unknown>,
): Promise<CleanupResult | null> {
  if (files.length === 0) return null;
  if (!window.confirm(`确认清理 ${files.length} 项（${label}）？方式：${modeLabel(mode)}`)) return null;
  return invoke<CleanupResult>(invokeName, payload);
}

function PageHeader({ title, subtitle, action }: { title: string; subtitle: string; action?: ReactNode }) {
  return (
    <header className="tool-header">
      <div>
        <h2>{title}</h2>
        <p>{subtitle}</p>
      </div>
      {action}
    </header>
  );
}

function EmptyHint({ text }: { text: string }) {
  return <div className="tool-empty"><FolderOpen size={36} /><span>{text}</span></div>;
}

// ─── 大文件专清 ───

export function LargeFilesPage() {
  const { cleanupMode } = useAppStore();
  const { openMenu, contextMenu } = usePathContextMenu();
  const [analysis, setAnalysis] = useState<LargeFileAnalysis | null>(null);
  const [pathsText, setPathsText] = useState('');
  const [category, setCategory] = useState<'all' | FileToolCategory>('all');
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [moveTarget, setMoveTarget] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const analyze = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const paths = pathsText.split(';').map(p => p.trim()).filter(Boolean);
      const result = await invoke<LargeFileAnalysis>('analyze_large_files', { paths });
      setAnalysis(result);
      setSelected(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, [pathsText]);

  useEffect(() => { void analyze(); }, []);

  const files = useMemo(() => {
    const list = analysis?.files ?? [];
    const filtered = category === 'all' ? list : list.filter(f => f.category === category);
    return [...filtered].sort((a, b) => b.size - a.size);
  }, [analysis, category]);

  const selectedFiles = files.filter(f => selected.has(f.id));
  const selectedSize = selectedFiles.reduce((sum, f) => sum + f.size, 0);

  const handleDelete = async () => {
    const result = await confirmAndDelete(`${selectedFiles.length} 个大文件`, cleanupMode, selectedFiles, 'delete_tool_files', {
      files: selectedFiles,
      mode: cleanupMode,
    });
    if (!result) return;
    const deleted = new Set(result.success_items.map(i => i.path));
    setAnalysis(prev => prev ? { ...prev, files: prev.files.filter(f => !deleted.has(f.path)) } : prev);
    setSelected(new Set());
  };

  const handleMove = async () => {
    if (selectedFiles.length === 0 || !moveTarget) return;
    if (!window.confirm(`确认将 ${selectedFiles.length} 个文件搬到 ${moveTarget}？`)) return;
    setBusy(true);
    try {
      const result = await invoke<MoveResult>('move_tool_files', { files: selectedFiles, targetDir: moveTarget });
      const failed = new Set(result.failures.map(([path]) => path));
      const moved = new Set(selectedFiles.filter(f => !failed.has(f.path)).map(f => f.path));
      setAnalysis(prev => prev ? { ...prev, files: prev.files.filter(f => !moved.has(f.path)) } : prev);
      setSelected(new Set());
      if (result.failed_count > 0) setError(`${result.failed_count} 个文件搬移失败：${result.failures.map(f => f[1]).join('；')}`);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="tool-page">
      <PageHeader
        title={analysis ? `发现 ${analysis.files.length} 个大文件，共 ${formatSize(analysis.total_size)}` : '大文件专清'}
        subtitle="扫描真实文件，按类型筛选；可清理或搬到其它磁盘"
        action={<button className="tool-primary" onClick={handleDelete} disabled={selectedFiles.length === 0 || busy}><Trash2 size={16} />一键清理</button>}
      />
      <div className="tool-bar">
        <input
          className="tool-input"
          value={pathsText}
          onChange={e => setPathsText(e.target.value)}
          placeholder="扫描路径（分号分隔，留空则扫描用户目录）"
        />
        <button className="tool-btn" onClick={analyze} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} />分析</button>
        <input className="tool-input" value={moveTarget} onChange={e => setMoveTarget(e.target.value)} placeholder="目标文件夹（搬家）" />
        <button className="tool-btn" onClick={async () => {
          const picked = await open({ directory: true, title: '选择搬家目标文件夹' });
          if (typeof picked === 'string') setMoveTarget(picked);
        }}><FolderOpen size={14} />选择</button>
        <button className="tool-btn" onClick={handleMove} disabled={!moveTarget || selectedFiles.length === 0 || busy}><Play size={14} />搬家选中</button>
      </div>
      <div className="tool-tabs">
        <button className={category === 'all' ? 'active' : ''} onClick={() => setCategory('all')}>全部 ({analysis?.files.length ?? 0})</button>
        {(Object.keys(FileToolCategoryLabels) as FileToolCategory[]).map(key => (
          <button key={key} className={category === key ? 'active' : ''} onClick={() => setCategory(key)}>
            {FileToolCategoryLabels[key]} ({analysis?.files.filter(f => f.category === key).length ?? 0})
          </button>
        ))}
      </div>
      {error && <div className="tool-error">{error}</div>}
      <div className="tool-table-wrap">
        <div className="tool-table-head">
          <span />
          <span>文件名称</span>
          <span>文件大小 <span className="sort-arrow">▼</span></span>
          <span>修改时间</span>
          <span>类型</span>
        </div>
        {files.length === 0 ? <EmptyHint text={busy ? '正在分析文件...' : '当前条件下没有大文件'} /> : files.map(file => (
          <div key={file.id} className={`tool-row ${selected.has(file.id) ? 'selected' : ''}`} onClick={() => {
            const next = new Set(selected);
            if (next.has(file.id)) next.delete(file.id); else next.add(file.id);
            setSelected(next);
          }} onContextMenu={event => openMenu(event, [file.path])}>
            <span>{selected.has(file.id) ? <CheckSquare size={16} /> : <Square size={16} />}</span>
            <span className="path-cell" title={file.path}>{file.name}<small>{file.path}</small></span>
            <span className="size-cell">{formatSize(file.size)}</span>
            <span>{formatDate(toMillis(file.modified_time))}</span>
            <span>{FileToolCategoryLabels[file.category]}</span>
          </div>
        ))}
      </div>
      <div className="tool-footer">已选择 {selectedFiles.length} 项，合计 {formatSize(selectedSize)}；右键可打开文件路径</div>
      {contextMenu}
    </div>
  );
}

// ─── 重复文件专清 ───

export function DuplicatesPage() {
  const { cleanupMode } = useAppStore();
  const { openMenu, contextMenu } = usePathContextMenu();
  const [analysis, setAnalysis] = useState<DuplicateAnalysis | null>(null);
  const [pathsText, setPathsText] = useState('');
  const [category, setCategory] = useState<'all' | FileToolCategory>('all');
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const analyze = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const paths = pathsText.split(';').map(p => p.trim()).filter(Boolean);
      const result = await invoke<DuplicateAnalysis>('analyze_duplicates', { paths });
      setAnalysis(result);
      setSelected(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, [pathsText]);

  useEffect(() => { void analyze(); }, []);

  const groups = useMemo(() => {
    const list = analysis?.groups ?? [];
    if (category === 'all') return list;
    return list.filter(group => group.files.some(f => f.category === category))
      .map(group => ({ ...group, files: group.files.filter(f => f.category === category) }));
  }, [analysis, category]);

  const allFiles = groups.flatMap(g => g.files);
  const selectedFiles = allFiles.filter(f => selected.has(f.id));
  const selectedSize = selectedFiles.reduce((sum, f) => sum + f.size, 0);

  const smartSelect = () => {
    const next = new Set<string>();
    for (const group of groups) {
      const keep = [...group.files].sort((a, b) => b.modified_time - a.modified_time)[0];
      for (const file of group.files) if (file.id !== keep?.id) next.add(file.id);
    }
    setSelected(next);
  };

  const handleDelete = async () => {
    const result = await confirmAndDelete(`${selectedFiles.length} 个重复文件`, cleanupMode, selectedFiles, 'delete_tool_files', {
      files: selectedFiles,
      mode: cleanupMode,
    });
    if (!result) return;
    const deleted = new Set(result.success_items.map(i => i.path));
    setAnalysis(prev => prev ? {
      ...prev,
      groups: prev.groups.map(g => ({ ...g, files: g.files.filter(f => !deleted.has(f.path)) })).filter(g => g.files.length > 1),
    } : prev);
    setSelected(new Set());
  };

  return (
    <div className="tool-page">
      <PageHeader
        title={analysis ? `发现 ${analysis.groups.length} 组重复文件，共 ${formatSize(analysis.total_wasted_size)}` : '重复文件专清'}
        subtitle="先按大小、再按内容哈希确认；每组默认保留最新修改的一份"
        action={<button className="tool-primary" onClick={handleDelete} disabled={selectedFiles.length === 0}><Trash2 size={16} />一键清理</button>}
      />
      <div className="tool-bar">
        <input className="tool-input" value={pathsText} onChange={e => setPathsText(e.target.value)} placeholder="扫描路径（分号分隔，留空则扫描用户目录）" />
        <button className="tool-btn" onClick={analyze} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} />分析</button>
        <button className="tool-btn" onClick={smartSelect} disabled={groups.length === 0}><CheckSquare size={14} />智能勾选</button>
        <button className="tool-btn" onClick={() => setSelected(new Set())}>清空选择</button>
      </div>
      <div className="tool-tabs">
        <button className={category === 'all' ? 'active' : ''} onClick={() => setCategory('all')}>全部 ({analysis?.groups.length ?? 0})</button>
        {(Object.keys(FileToolCategoryLabels) as FileToolCategory[]).map(key => (
          <button key={key} className={category === key ? 'active' : ''} onClick={() => setCategory(key)}>
            {FileToolCategoryLabels[key]}
          </button>
        ))}
      </div>
      {error && <div className="tool-error">{error}</div>}
      <div className="tool-table-wrap">
        {groups.length === 0 ? <EmptyHint text={busy ? '正在计算文件哈希...' : '未发现重复文件'} /> : groups.map((group, index) => (
          <div key={group.id} className={`duplicate-group ${index % 2 === 0 ? 'even' : 'odd'}`}>
            <div className="duplicate-group-head">{group.files[0]?.name} · 重复 {group.files.length} 份 · 可释放 {formatSize(group.wasted_size)}</div>
            {group.files.map(file => (
              <div key={file.id} className={`tool-row ${selected.has(file.id) ? 'selected' : ''}`} onClick={() => {
                const next = new Set(selected);
                if (next.has(file.id)) next.delete(file.id); else next.add(file.id);
                setSelected(next);
              }} onContextMenu={event => openMenu(event, [file.path])}>
                <span>{selected.has(file.id) ? <CheckSquare size={16} /> : <Square size={16} />}</span>
                <span className="path-cell" title={file.path}>{file.name}<small>{file.path}</small></span>
                <span className="size-cell">{formatSize(file.size)}</span>
                <span>{formatDate(toMillis(file.modified_time))}</span>
                <span>{FileToolCategoryLabels[file.category]}</span>
              </div>
            ))}
          </div>
        ))}
      </div>
      <div className="tool-footer">已选择 {selectedFiles.length} 项，合计 {formatSize(selectedSize)}；右键可打开文件路径</div>
      {contextMenu}
    </div>
  );
}

// ─── 微信 / QQ 专清 ───

export function MessengerPage({ kind }: { kind: MessengerKind }) {
  const { cleanupMode } = useAppStore();
  const { openMenu, contextMenu } = usePathContextMenu();
  const [analysis, setAnalysis] = useState<MessengerAnalysis | null>(null);
  const [category, setCategory] = useState<MessengerCategory | 'all'>('all');
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const analyze = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const result = await invoke<MessengerAnalysis>('analyze_messenger', { kind });
      setAnalysis(result);
      setSelected(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, [kind]);

  useEffect(() => { void analyze(); }, [analyze]);

  const categories = useMemo(() => {
    const base: MessengerCategory[] = kind === 'wechat'
      ? ['chat_video', 'chat_image', 'received_file', 'cache', 'log', 'moments']
      : ['chat_video', 'chat_image', 'cache', 'voice', 'received_file'];
    return base;
  }, [kind]);

  const files = useMemo(() => {
    const list = analysis?.files ?? [];
    return category === 'all' ? list : list.filter(f => f.category === category);
  }, [analysis, category]);

  const grouped = useMemo(() => {
    const map = new Map<string, typeof files>();
    for (const file of files) {
      const key = file.group ?? '其他';
      const list = map.get(key) ?? [];
      list.push(file);
      map.set(key, list);
    }
    return Array.from(map.entries());
  }, [files]);

  const selectedFiles = (analysis?.files ?? []).filter(f => selected.has(f.id));
  const selectedSize = selectedFiles.reduce((sum, f) => sum + f.size, 0);

  const handleCleanup = async () => {
    const result = await confirmAndDelete(`${selectedFiles.length} 个${kind === 'wechat' ? '微信' : 'QQ'}文件`, cleanupMode, selectedFiles, 'cleanup_messenger_files', {
      files: selectedFiles,
      mode: cleanupMode,
    });
    if (!result) return;
    const deleted = new Set(result.success_items.map(i => i.path));
    setAnalysis(prev => prev ? { ...prev, files: prev.files.filter(f => !deleted.has(f.path)) } : prev);
    setSelected(new Set());
  };

  return (
    <div className="tool-page">
      <PageHeader
        title={analysis ? `发现 ${formatSize(analysis.total_size)} ${kind === 'wechat' ? '微信' : 'QQ'}文件` : `${kind === 'wechat' ? '微信' : 'QQ'}专清`}
        subtitle={analysis?.root || '正在扫描聊天文件与缓存目录'}
        action={<button className="tool-primary" onClick={handleCleanup} disabled={selectedFiles.length === 0}><Trash2 size={16} />一键清理</button>}
      />
      <div className="tool-bar">
        <button className="tool-btn" onClick={analyze} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} />重新扫描</button>
        <button className="tool-btn" onClick={() => setSelected(new Set())}>清空选择</button>
        <span className="tool-hint">仅扫描本地文件，不触碰聊天数据库</span>
      </div>
      <div className="tool-tabs">
        <button className={category === 'all' ? 'active' : ''} onClick={() => setCategory('all')}>全部 ({analysis?.files.length ?? 0})</button>
        {categories.map(key => (
          <button key={key} className={category === key ? 'active' : ''} onClick={() => setCategory(key)}>
            {MessengerCategoryLabels[key]} ({files.filter(f => f.category === key).length})
          </button>
        ))}
      </div>
      {error && <div className="tool-error">{error}</div>}
      <div className="tool-list">
        {grouped.length === 0 && <EmptyHint text={busy ? '正在扫描...' : '没有发现可清理文件'} />}
        {grouped.map(([groupName, groupFiles]) => (
          <section key={groupName} className="messenger-group">
            <div className="messenger-group-head">
              <button className="tool-check" onClick={() => {
                const next = new Set(selected);
                const allSelected = groupFiles.every(f => next.has(f.id));
                groupFiles.forEach(f => allSelected ? next.delete(f.id) : next.add(f.id));
                setSelected(next);
              }}>{groupFiles.every(f => selected.has(f.id)) ? <CheckSquare size={18} /> : <Square size={18} />}</button>
              <strong>{groupName}</strong>
              <span>{formatSize(groupFiles.reduce((sum, f) => sum + f.size, 0))}</span>
            </div>
            <div className="messenger-thumbs">
              {groupFiles.slice(0, 60).map(file => (
                <button key={file.id} className={`thumb-card ${selected.has(file.id) ? 'selected' : ''}`} title={file.path} onClick={() => {
                  const next = new Set(selected);
                  if (next.has(file.id)) next.delete(file.id); else next.add(file.id);
                  setSelected(next);
                }} onContextMenu={event => openMenu(event, [file.path])}>
                  <span className="thumb-icon">
                    {file.category === 'chat_image' ? <Image size={24} /> : file.category === 'chat_video' ? <Video size={24} /> : <FileText size={24} />}
                  </span>
                  <span className="thumb-name">{file.name}</span>
                  <span className="thumb-size">{formatSize(file.size)}</span>
                </button>
              ))}
              {groupFiles.length > 60 && <div className="thumb-more">另有 {groupFiles.length - 60} 项，已按真实文件统计</div>}
            </div>
          </section>
        ))}
      </div>
      <div className="tool-footer">已选择 {selectedFiles.length} 项，合计 {formatSize(selectedSize)}；右键可打开文件路径</div>
      {contextMenu}
    </div>
  );
}

// ─── 隐私清理 ───

export function PrivacyPage() {
  const { cleanupMode } = useAppStore();
  const { openMenu, contextMenu } = usePathContextMenu();
  const [analysis, setAnalysis] = useState<PrivacyAnalysis | null>(null);
  const [category, setCategory] = useState<'all' | PrivacyCategoryId>('all');
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const analyze = useCallback(async () => {
    setBusy(true);
    setError(null);
    try {
      const result = await invoke<PrivacyAnalysis>('analyze_privacy');
      setAnalysis(result);
      setSelected(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => { void analyze(); }, [analyze]);

  const items = useMemo(() => {
    const list = analysis?.items ?? [];
    return category === 'all' ? list : list.filter(item => item.category === category);
  }, [analysis, category]);

  const selectedItems = (analysis?.items ?? []).filter(i => selected.has(i.id));
  const selectedSize = selectedItems.reduce((sum, i) => sum + i.size, 0);

  const handleCleanup = async () => {
    const result = await confirmAndDelete(`${selectedItems.length} 项隐私痕迹`, cleanupMode, selectedItems, 'cleanup_privacy_items', {
      files: selectedItems,
      mode: cleanupMode,
    });
    if (!result) return;
    const deleted = new Set(result.success_items.map(i => i.path));
    setAnalysis(prev => prev ? { ...prev, items: prev.items.filter(i => !deleted.has(i.path)) } : prev);
    setSelected(new Set());
  };

  return (
    <div className="tool-page">
      <PageHeader
        title={analysis ? `发现 ${analysis.items.length} 项本地隐私痕迹` : '隐私清理'}
        subtitle="基于文件名与本地缓存文件扫描；敏感内容识别未启用，避免误报"
        action={<button className="tool-primary" onClick={handleCleanup} disabled={selectedItems.length === 0}><Trash2 size={16} />一键清理</button>}
      />
      <div className="privacy-layout">
        <aside className="privacy-categories">
          <button className={category === 'all' ? 'active' : ''} onClick={() => setCategory('all')}>
            <Shield size={16} /> 全部 <span>{analysis?.items.length ?? 0}</span>
          </button>
          {(Object.keys(PrivacyCategoryLabels) as PrivacyCategoryId[]).map(key => (
            <button key={key} className={category === key ? 'active' : ''} onClick={() => setCategory(key)}>
              <span>{PrivacyCategoryLabels[key]}</span>
              <small>{analysis?.items.filter(i => i.category === key).length ?? 0}</small>
            </button>
          ))}
        </aside>
        <section className="privacy-detail">
          <div className="tool-bar">
            <button className="tool-btn" onClick={analyze} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} />重新扫描</button>
            <span className="tool-hint">当前分类：{category === 'all' ? '全部' : PrivacyCategoryLabels[category]}</span>
          </div>
          {error && <div className="tool-error">{error}</div>}
          {items.length === 0 ? <EmptyHint text={busy ? '正在扫描...' : '没有发现对应的本地痕迹'} /> : items.map(item => (
            <div key={item.id} className={`privacy-row ${selected.has(item.id) ? 'selected' : ''}`} onClick={() => {
              const next = new Set(selected);
              if (next.has(item.id)) next.delete(item.id); else next.add(item.id);
              setSelected(next);
            }} onContextMenu={event => openMenu(event, [item.path])}>
              <span>{selected.has(item.id) ? <CheckSquare size={16} /> : <Square size={16} />}</span>
              <div>
                <strong>{item.title}</strong>
                <small title={item.path}>{item.detail} · {item.path}</small>
              </div>
              <span>{formatDate(toMillis(item.modified_time))}</span>
            </div>
          ))}
        </section>
      </div>
      <div className="tool-footer">已选择 {selectedItems.length} 项，合计 {formatSize(selectedSize)}；右键可打开文件路径</div>
      {contextMenu}
    </div>
  );
}

// ─── 碎片清理 ───

export function FragmentsPage() {
  const [analysis, setAnalysis] = useState<FragmentAnalysis | null>(null);
  const [activeDrive, setActiveDrive] = useState<string>('');
  const [busy, setBusy] = useState(false);
  const [output, setOutput] = useState<string | null>(null);

  const analyze = useCallback(async () => {
    setBusy(true);
    setOutput(null);
    try {
      const result = await invoke<FragmentAnalysis>('analyze_fragments');
      setAnalysis(result);
      setActiveDrive(result.drives[0]?.drive ?? '');
    } catch (e) {
      setOutput(String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => { void analyze(); }, [analyze]);

  const drive = analysis?.drives.find(d => d.drive === activeDrive);
  const defrag = async () => {
    if (!activeDrive) return;
    if (!window.confirm(`确认调用系统磁盘整理工具整理 ${activeDrive}？此操作可能需要管理员权限并耗时较久。`)) return;
    setBusy(true);
    try {
      const result = await invoke<string>('defrag_drive', { drive: activeDrive });
      setOutput(result || '系统工具未返回输出');
    } catch (e) {
      setOutput(String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="tool-page">
      <PageHeader
        title="碎片清理"
        subtitle="读取文件实际分配区段统计碎片；整理调用系统 defrag 工具"
        action={<button className="tool-primary" onClick={defrag} disabled={!activeDrive || busy}><Play size={16} />一键整理</button>}
      />
      <div className="tool-bar">
        <button className="tool-btn" onClick={analyze} disabled={busy}><RefreshCw size={14} className={busy ? 'spin' : ''} />重新分析</button>
        <span className="tool-hint">统计基于每个磁盘抽样文件，不代表全盘精确碎片率</span>
      </div>
      {analysis?.note && <div className="tool-note"><Info size={14} />{analysis.note}</div>}
      {output && <pre className="tool-output">{output}</pre>}
      <div className="fragment-layout">
        <aside className="drive-list">
          {(analysis?.drives ?? []).map(item => (
            <button key={item.drive} className={activeDrive === item.drive ? 'active' : ''} onClick={() => setActiveDrive(item.drive)}>
              <HardDrive size={18} />
              <div>
                <strong>{item.drive}</strong>
                <small>{formatSize(item.used_bytes)} / {formatSize(item.total_bytes)}</small>
              </div>
              <span className="drive-rate">{(item.fragmentation_rate * 100).toFixed(1)}%</span>
            </button>
          ))}
          {analysis?.drives.length === 0 && <EmptyHint text="没有发现可分析的固定磁盘" />}
        </aside>
        <section className="fragment-detail">
          {drive ? (
            <>
              <div className="fragment-stats">
                <div><span>碎片文件</span><strong>{drive.fragmented_files}</strong></div>
                <div><span>碎片文件总大小</span><strong>{formatSize(drive.fragmented_size)}</strong></div>
                <div><span>抽样文件</span><strong>{drive.scanned_files}</strong></div>
                <div><span>碎片率</span><strong>{(drive.fragmentation_rate * 100).toFixed(2)}%</strong></div>
              </div>
              <div className="heatmap-title">磁盘分配热区（16 × 8）</div>
              <div className="heatmap">
                {drive.heatmap.map((value, index) => <span key={index} className={`heat-${Math.min(4, value)}`} />)}
              </div>
              <div className="heatmap-legend"><span>未覆盖</span><span>低</span><span>中</span><span>高</span></div>
              {drive.note && <div className="tool-note"><Info size={14} />{drive.note}</div>}
            </>
          ) : <EmptyHint text={busy ? '正在读取磁盘区段...' : '请选择磁盘'} />}
        </section>
      </div>
    </div>
  );
}

// ─── 文件粉碎 ───

export function ShredderPage() {
  const { openMenu, contextMenu } = usePathContextMenu();
  const [state, setState] = useState<ShredderState | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = useCallback(async () => {
    setBusy(true);
    try {
      setState(await invoke<ShredderState>('load_shredder'));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  }, []);

  useEffect(() => { void load(); }, [load]);

  const addPaths = async (directory: boolean) => {
    const picked = await open({ directory, multiple: true, title: directory ? '选择要粉碎的文件夹' : '选择要粉碎的文件' });
    if (!picked) return;
    const paths = Array.isArray(picked) ? picked : [picked];
    setBusy(true);
    try {
      setState(await invoke<ShredderState>('add_shredder_paths', { paths }));
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (id: string) => {
    try {
      setState(await invoke<ShredderState>('remove_shredder_path', { id }));
    } catch (e) {
      setError(String(e));
    }
  };

  const shred = async () => {
    const ids = Array.from(selected);
    if (ids.length === 0) return;
    if (!window.confirm(`确认粉碎 ${ids.length} 项？粉碎后无法恢复。`)) return;
    setBusy(true);
    try {
      const result = await invoke<[ShredderState, number, number]>('shred_files', { ids });
      setState(result[0]);
      setSelected(new Set());
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };

  const clearHistory = async () => {
    try {
      setState(await invoke<ShredderState>('clear_shredder_history'));
    } catch (e) {
      setError(String(e));
    }
  };

  return (
    <div className="tool-page">
      <PageHeader
        title="彻底粉碎文件，远离残留"
        subtitle="可粉碎无法删除的文件或文件夹，粉碎后无法恢复"
        action={<button className="tool-primary" onClick={shred} disabled={selected.size === 0 || busy}>一键粉碎</button>}
      />
      <div className="tool-bar">
        <button className="tool-btn" onClick={() => void addPaths(false)}><FileText size={14} />添加文件</button>
        <button className="tool-btn" onClick={() => void addPaths(true)}><FolderOpen size={14} />添加文件夹</button>
        <button className="tool-btn" onClick={load}><RefreshCw size={14} />刷新</button>
      </div>
      {error && <div className="tool-error">{error}</div>}
      <div className="tool-table-wrap">
        <div className="tool-table-head shredder-head">
          <span /><span>文件名称</span><span>原路径</span><span>修改日期</span><span>操作</span>
        </div>
        {(state?.files ?? []).map(file => (
          <div key={file.id} className={`tool-row shredder-row ${selected.has(file.id) ? 'selected' : ''}`} onContextMenu={event => openMenu(event, [file.path])}>
            <span onClick={() => {
              const next = new Set(selected);
              if (next.has(file.id)) next.delete(file.id); else next.add(file.id);
              setSelected(next);
            }}>{selected.has(file.id) ? <CheckSquare size={16} /> : <Square size={16} />}</span>
            <span>{file.name}</span>
            <span className="path-cell"><small>{file.path}</small></span>
            <span>{formatDate(toMillis(file.modified_time))}</span>
            <button className="link-btn" onClick={() => void remove(file.id)}>移除</button>
          </div>
        ))}
        {(state?.files.length ?? 0) === 0 && <EmptyHint text="尚未添加待粉碎文件" />}
      </div>
      <div className="shredder-history">
        <div className="history-head"><strong>粉碎历史</strong><button className="link-btn" onClick={clearHistory}>清空历史</button></div>
        {(state?.history ?? []).slice(0, 50).map(item => (
          <div key={item.id} className={`history-row ${item.success ? '' : 'failed'}`}>
            <span>{item.name}</span><span>{item.path}</span>
            <span>{formatDate(toMillis(item.shredded_time))}</span>
            <span>{item.success ? '成功' : item.error}</span>
          </div>
        ))}
        {(state?.history.length ?? 0) === 0 && <div className="history-empty">暂无粉碎历史</div>}
      </div>
      <div className="tool-footer">已选择 {selected.size} 项 · 待粉碎 {state?.files.length ?? 0} 项；右键可打开文件路径</div>
      {contextMenu}
    </div>
  );
}
