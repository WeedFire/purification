import { useCallback, useEffect, useRef, useState, type MouseEvent as ReactMouseEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { ExternalLink } from 'lucide-react';
import './PathContextMenu.css';

interface PathMenuState {
  x: number;
  y: number;
  paths: string[];
}

function usePathContextMenu() {
  const [menu, setMenu] = useState<PathMenuState | null>(null);

  const openMenu = useCallback((event: ReactMouseEvent, paths: string[]) => {
    event.preventDefault();
    event.stopPropagation();
    if (paths.length === 0) return;
    setMenu({ x: event.clientX, y: event.clientY, paths });
  }, []);

  const closeMenu = useCallback(() => setMenu(null), []);

  const contextMenu = menu ? (
    <PathContextMenu {...menu} onClose={closeMenu} />
  ) : null;

  return { openMenu, contextMenu };
}

function PathContextMenu({ x, y, paths, onClose }: PathMenuState & { onClose: () => void }) {
  const menuRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const handleKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    const handlePointer = (event: PointerEvent) => {
      if (menuRef.current?.contains(event.target as Node)) return;
      onClose();
    };
    const handleScroll = () => onClose();

    document.addEventListener('keydown', handleKey);
    document.addEventListener('pointerdown', handlePointer, true);
    document.addEventListener('scroll', handleScroll, true);
    return () => {
      document.removeEventListener('keydown', handleKey);
      document.removeEventListener('pointerdown', handlePointer, true);
      document.removeEventListener('scroll', handleScroll, true);
    };
  }, [onClose]);

  const openPath = async () => {
    const first = paths.find(path => path.trim());
    if (!first) {
      onClose();
      return;
    }
    try {
      await invoke('open_file_location', { path: first });
    } catch (error) {
      window.alert(`打开路径失败: ${error}`);
    }
    onClose();
  };

  return (
    <div
      ref={menuRef}
      className="path-context-menu"
      style={{
        left: Math.min(x, (window.innerWidth || 1024) - 180),
        top: Math.min(y, (window.innerHeight || 768) - 44),
      }}
      onPointerDown={event => event.stopPropagation()}
      onClick={event => event.stopPropagation()}
      onContextMenu={event => { event.preventDefault(); event.stopPropagation(); }}
    >
      <button type="button" onClick={openPath}>
        <ExternalLink size={14} />
        打开文件路径
        {paths.length > 1 && <small>（第一个路径）</small>}
      </button>
    </div>
  );
}

export { usePathContextMenu, PathContextMenu };
