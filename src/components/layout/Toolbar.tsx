/**
 * @file src/components/layout/Toolbar.tsx
 * @description 顶部工具栏（v3 — 批量操作模式 + 文字版「选择」按钮）
 *
 * v3 变更（UI 改进）：
 *   「选择」按钮改为文字按钮，降低使用难度（用户能直接看到文字"选择"）。
 *   原来是图标按钮（check-square icon），改为含文字的小型按钮，
 *   风格与「导入」按钮一致但更轻量（次要操作样式）。
 *
 * v2 变更（批量操作）：
 *   - 新增「选择」按钮，点击进入 isSelectionMode
 *   - isSelectionMode=true 时：中间内容区替换为 BatchActionBar（蓝色调）
 *   - Toolbar 背景在选择模式下切换为 accent 色
 *   - 选择模式下「导入」按钮隐藏
 */

import { usePreviewController } from '@/features/library/preview/PreviewController'
import { useRef, useEffect, useState, useCallback, memo } from 'react'
import { motion, AnimatePresence } from 'framer-motion'
import { SearchBox } from '@/components/common/SearchBox'
import { Icon } from '@/components/common/Icon'
import { Button } from '@/components/ui/Button'
import { IconButton } from '@/components/ui/IconButton'
import { Popover, MenuItem } from '@/components/ui/Popover'
import { BatchActionBar } from '@/components/grid/BatchActionBar'
import {
  useLayoutStore,
  selectMode,
  selectSortBy,
  selectSortAsc,
} from '@/stores/layoutStore'
import { useUiStore, selectCurrentView } from '@/stores/uiStore'
import { useSelectionStore, selectIsSelectionMode } from '@/stores/selectionStore'
import { api } from '@/services/tauriIpc'
import { useQueryClient } from '@tanstack/react-query'
import { toast } from '@/stores/uiStore'
import type { PhotoSortField } from '@/types/ipc'

// ─────────────────────────────────────────────────────────
//  排序配置
// ─────────────────────────────────────────────────────────

const SORT_OPTIONS: { field: PhotoSortField; label: string }[] = [
  { field: 'created_at',  label: '拍摄时间' },
  { field: 'imported_at', label: '导入时间' },
  { field: 'file_name',   label: '文件名称' },
  { field: 'file_size',   label: '文件大小' },
]

// ─────────────────────────────────────────────────────────
//  LayoutToggle
// ─────────────────────────────────────────────────────────

const LayoutToggle = memo(function LayoutToggle() {
  const mode    = useLayoutStore(selectMode)
  const setMode = useLayoutStore((s) => s.setMode)

  return (
    <div style={{
      display: 'flex', alignItems: 'center',
      backgroundColor: 'var(--la-bg-overlay)',
      borderRadius: 'var(--la-radius-md)', padding: '2px', gap: '1px',
    }}>
      <IconButton
        icon="grid"
        active={mode === 'grid'}
        aria-label="网格布局"
        aria-pressed={mode === 'grid'}
        title="网格布局（Ctrl+1）"
        onClick={() => setMode('grid')}
      />
      <IconButton
        icon="waterfall"
        active={mode === 'waterfall'}
        aria-label="瀑布流布局"
        aria-pressed={mode === 'waterfall'}
        title="瀑布流布局（Ctrl+2）"
        onClick={() => setMode('waterfall')}
      />
    </div>
  )
})

// ─────────────────────────────────────────────────────────
//  SortDropdown
// ─────────────────────────────────────────────────────────

const SortDropdown = memo(function SortDropdown() {
  const sortBy  = useLayoutStore(selectSortBy)
  const sortAsc = useLayoutStore(selectSortAsc)
  const setSort = useLayoutStore((s) => s.setSort)
  const [open, setOpen] = useState(false)
  const ref = useRef<HTMLDivElement>(null)

  useEffect(() => {
    if (!open) return
    const handler = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) setOpen(false)
    }
    document.addEventListener('pointerdown', handler)
    return () => document.removeEventListener('pointerdown', handler)
  }, [open])

  const currentLabel = SORT_OPTIONS.find((o) => o.field === sortBy)?.label ?? '拍摄时间'

  return (
    <div ref={ref} style={{ position: 'relative', flexShrink: 0 }}>
      <Button
        variant="ghost"
        size="md"
        onClick={() => setOpen((v) => !v)}
        aria-label="排序方式"
        aria-haspopup="listbox"
        aria-expanded={open}
        style={{
          gap: '6px',
          padding: '0 10px',
          backgroundColor: open ? 'var(--la-bg-active)' : 'transparent',
          border: `1px solid ${open ? 'var(--la-border-strong)' : 'transparent'}`,
        }}
      >
        <span style={{ fontSize: 'var(--la-text-xs)', color: 'var(--la-text-secondary)', fontWeight: 'var(--la-weight-medium)' }}>{sortAsc ? '↑' : '↓'}</span>
        <span>{currentLabel}</span>
        <Icon name="chevron-down" size={13} style={{ transition: 'transform 150ms ease', transform: open ? 'rotate(180deg)' : 'rotate(0deg)' }} />
      </Button>

      <Popover open={open} role="listbox">
        <div style={{ display: 'flex', gap: '4px', padding: '4px 8px 6px', borderBottom: '1px solid var(--la-divider)' }}>
          {(['asc', 'desc'] as const).map((dir) => {
            const isActive = (dir === 'asc') === sortAsc
            return (
              <button key={dir} onClick={() => setSort(sortBy, dir === 'asc')}
                style={{
                  flex: 1, height: '26px', borderRadius: 'var(--la-radius-sm)',
                  fontSize: 'var(--la-text-xs)',
                  fontWeight: 'var(--la-weight-medium)',
                  backgroundColor: isActive ? 'var(--la-accent-subtle)' : 'var(--la-bg-overlay)',
                  color: isActive ? 'var(--la-accent-text)' : 'var(--la-text-secondary)',
                  border: `1px solid ${isActive ? 'var(--la-accent)' : 'transparent'}`,
                  cursor: 'default', transition: 'background-color 100ms ease',
                }}
              >
                {dir === 'asc' ? '↑ 从早到晚' : '↓ 从晚到早'}
              </button>
            )
          })}
        </div>
        {SORT_OPTIONS.map((opt) => (
          <MenuItem
            key={opt.field}
            selected={opt.field === sortBy}
            onClick={() => { setSort(opt.field, sortAsc); setOpen(false) }}
          >
            {opt.label}
          </MenuItem>
        ))}
      </Popover>
    </div>
  )
})

// ─────────────────────────────────────────────────────────
//  ImportButton
// ─────────────────────────────────────────────────────────

const ImportButton = memo(function ImportButton() {
  const queryClient = useQueryClient()
  const [loading, setLoading] = useState(false)

  const handleImport = useCallback(async () => {
    if (loading) return
    setLoading(true)
    try {
      const picked = await api.folders.pick()
      if (!picked) return
      await api.folders.add(picked.path, picked.grant)
      queryClient.invalidateQueries({ queryKey: ['folders'] })
      toast.success('已开始扫描文件夹')
    } catch {
      toast.error('添加文件夹失败')
    } finally {
      setLoading(false)
    }
  }, [loading, queryClient])

  return (
    <Button
      variant="primary"
      size="md"
      icon="import"
      loading={loading}
      onClick={handleImport}
      aria-label="添加照片文件夹"
      title="添加照片文件夹"
      style={{ fontWeight: 'var(--la-weight-semibold)' }}
    >
      导入
    </Button>
  )
})

// ─────────────────────────────────────────────────────────
//  ToolbarDivider
// ─────────────────────────────────────────────────────────

function ToolbarDivider({ inSelectionMode }: { inSelectionMode?: boolean }) {
  return (
    <div style={{
      width: '1px', height: '18px', flexShrink: 0,
      backgroundColor: inSelectionMode ? 'rgba(255,255,255,0.35)' : 'var(--la-border-strong)',
    }} />
  )
}

// ─────────────────────────────────────────────────────────
//  Toolbar — 主组件
// ─────────────────────────────────────────────────────────

interface ToolbarProps {
  allIds?:     string[]
  totalCount?: number
}

export function Toolbar({ allIds = [], totalCount = 0 }: ToolbarProps) {
  const currentView     = useUiStore(selectCurrentView)
  const setMode         = useLayoutStore((s) => s.setMode)
  const stepDensity     = useLayoutStore((s) => s.stepDensity)
  const isSelectionMode = useSelectionStore(selectIsSelectionMode)
  const enterSelection  = useSelectionStore((s) => s.enterSelectionMode)

  const isTrashView  = currentView.type === 'trash'
  const isAlbumView  = currentView.type === 'album'
  const isSearchView = currentView.type === 'search'
  const showImport   = !isTrashView && !isSearchView && !isSelectionMode
  const showSort     = !isAlbumView && !isTrashView && !isSelectionMode
  const showSearch   = !isSelectionMode
  const showSelectBtn = !isTrashView && !isSelectionMode

  useEffect(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.key === '1') { e.preventDefault(); setMode('grid') }
      if (e.ctrlKey && e.key === '2') { e.preventDefault(); setMode('waterfall') }
    }
    const onWheel = (e: WheelEvent) => {
      if (!e.ctrlKey) return
      // 预览里 Ctrl+滚轮是缩放图片；模态框里也不该改网格密度。
      if (usePreviewController.getState().isOpen) return
      if (document.querySelector('[role="dialog"][aria-modal="true"]')) return
      e.preventDefault()
      stepDensity(e.deltaY > 0 ? -1 : 1)
    }
    window.addEventListener('keydown', onKeyDown)
    window.addEventListener('wheel', onWheel, { passive: false })
    return () => {
      window.removeEventListener('keydown', onKeyDown)
      window.removeEventListener('wheel', onWheel)
    }
  }, [setMode, stepDensity])

  return (
    <header
      style={{
        display: 'flex', alignItems: 'center', gap: '8px',
        padding: '0 14px', height: 'var(--la-toolbar-h)', flexShrink: 0,
        backgroundColor: isSelectionMode ? 'var(--la-accent-fill)' : 'var(--la-bg-toolbar)',
        borderBottom: '1px solid var(--la-border)',
        transition: 'background-color 200ms ease',
      }}
    >
      {/* 搜索框（选择模式下隐藏）*/}
      <AnimatePresence initial={false}>
        {showSearch && (
          <motion.div key="search"
            initial={{ opacity: 0, width: 0 }} animate={{ opacity: 1, width: 'auto' }} exit={{ opacity: 0, width: 0 }}
            transition={{ duration: 0.18 }} style={{ overflow: 'hidden', flexShrink: 0 }}
          >
            <SearchBox />
          </motion.div>
        )}
      </AnimatePresence>

      {/* 批量操作栏 */}
      <AnimatePresence initial={false}>
        {isSelectionMode && <BatchActionBar allIds={allIds} totalCount={totalCount} />}
      </AnimatePresence>

      {!isSelectionMode && <div style={{ flex: 1 }} />}

      {/* 排序 */}
      <AnimatePresence initial={false}>
        {showSort && (
          <motion.div key="sort"
            initial={{ opacity: 0, x: 8 }} animate={{ opacity: 1, x: 0 }} exit={{ opacity: 0, x: 8 }}
            transition={{ duration: 0.15 }} style={{ display: 'flex', alignItems: 'center' }}
          >
            <SortDropdown />
          </motion.div>
        )}
      </AnimatePresence>

      {/* 布局切换 */}
      <AnimatePresence initial={false}>
        {!isSelectionMode && (
          <motion.div key="layout-toggle"
            initial={{ opacity: 0 }} animate={{ opacity: 1 }} exit={{ opacity: 0 }}
            transition={{ duration: 0.15 }} style={{ display: 'flex', alignItems: 'center', gap: '8px' }}
          >
            <ToolbarDivider />
            <LayoutToggle />
          </motion.div>
        )}
      </AnimatePresence>

      {/* 「选择」按钮 — 文字版（v3 UI 改进：降低使用难度）*/}
      <AnimatePresence initial={false}>
        {showSelectBtn && (
          <motion.div key="select-btn"
            initial={{ opacity: 0, x: 8 }} animate={{ opacity: 1, x: 0 }} exit={{ opacity: 0, x: 8 }}
            transition={{ duration: 0.15 }}
          >
            <Button
              variant="secondary"
              size="md"
              icon="check-square"
              onClick={enterSelection}
              disabled={totalCount === 0}
              title={totalCount === 0 ? '当前视图没有照片' : '进入选择模式，多选照片'}
              aria-label="选择照片"
              style={{ borderColor: 'var(--la-border-strong)' }}
            >
              选择
            </Button>
          </motion.div>
        )}
      </AnimatePresence>

      {/* 导入按钮 */}
      <AnimatePresence initial={false}>
        {showImport && (
          <motion.div key="import"
            initial={{ opacity: 0, x: 8 }} animate={{ opacity: 1, x: 0 }} exit={{ opacity: 0, x: 8 }}
            transition={{ duration: 0.15 }}
          >
            <ImportButton />
          </motion.div>
        )}
      </AnimatePresence>
    </header>
  )
}
