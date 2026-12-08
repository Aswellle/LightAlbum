/**
 * @file src/components/settings/sections/GeneralSection.tsx
 * @description 通用设置分区
 *
 * 包含：
 *   - 默认排序字段 + 升降序
 *   - 预览行为（单击/双击进入大图、自动隐藏 UI）
 *   - 删除行为（移入回收站前是否确认）
 *
 * 主题、网格布局等外观项统一放在「外观」分区。
 */

import { memo, useCallback } from 'react'
import {
  SettingSection,
  SettingRow,
  SegmentedControl,
  SettingSelect,
  ToggleSwitch,
} from '../SettingsUI'
import { useUiStore } from '@/stores/uiStore'
import { useLayoutStore } from '@/stores/layoutStore'
import type { AppSettings, PhotoSortField } from '@/types/ipc'

// ─────────────────────────────────────────────────────────
//  类型
// ─────────────────────────────────────────────────────────

interface GeneralSectionProps {
  settings: AppSettings
  onChange: (partial: Partial<AppSettings>) => void
}

// ─────────────────────────────────────────────────────────
//  排序选项
// ─────────────────────────────────────────────────────────

const SORT_OPTIONS: { value: PhotoSortField; label: string }[] = [
  { value: 'created_at',  label: '拍摄时间（默认）' },
  { value: 'imported_at', label: '导入时间'         },
  { value: 'file_name',   label: '文件名称'         },
  { value: 'file_size',   label: '文件大小'         },
]

const SORT_DIR_OPTIONS: Array<{ value: 'desc' | 'asc'; label: string }> = [
  { value: 'desc', label: '从新到旧 ↓' },
  { value: 'asc',  label: '从旧到新 ↑' },
]

// ─────────────────────────────────────────────────────────
//  GeneralSection
// ─────────────────────────────────────────────────────────

export const GeneralSection = memo(function GeneralSection({
  settings,
  onChange,
}: GeneralSectionProps) {
  const setSort    = useLayoutStore((s) => s.setSort)
  const setPreviewOnDoubleClick = useUiStore((s) => s.setPreviewOnDoubleClick)
  const setAutoHidePreviewUi    = useUiStore((s) => s.setAutoHidePreviewUi)
  const setConfirmBeforeDelete  = useUiStore((s) => s.setConfirmBeforeDelete)

  // 预览行为：即时写 uiStore（网格/预览立刻按新偏好工作），同时保存
  const handlePreviewOnDoubleClickChange = useCallback((v: boolean) => {
    setPreviewOnDoubleClick(v)
    onChange({ previewOnDoubleClick: v })
  }, [setPreviewOnDoubleClick, onChange])

  const handleAutoHidePreviewUiChange = useCallback((v: boolean) => {
    setAutoHidePreviewUi(v)
    onChange({ autoHidePreviewUi: v })
  }, [setAutoHidePreviewUi, onChange])

  const handleConfirmBeforeDeleteChange = useCallback((v: boolean) => {
    setConfirmBeforeDelete(v)
    onChange({ confirmBeforeDelete: v })
  }, [setConfirmBeforeDelete, onChange])

  // 排序变更：即时写 layoutStore，同时 debounce 保存
  const handleSortByChange = useCallback((sortBy: PhotoSortField) => {
    setSort(sortBy, settings.sortAsc)
    onChange({ sortBy })
  }, [settings.sortAsc, setSort, onChange])

  const handleSortAscChange = useCallback((dir: 'asc' | 'desc') => {
    const sortAsc = dir === 'asc'
    setSort(settings.sortBy, sortAsc)
    onChange({ sortAsc })
  }, [settings.sortBy, setSort, onChange])

  return (
    <div>
      {/* ── 排序 ── */}
      <SettingSection title="默认排序" icon="chevron-down">
        <SettingRow label="排序字段" description="照片网格的默认排序方式">
          <SettingSelect
            options={SORT_OPTIONS}
            value={settings.sortBy}
            onChange={handleSortByChange}
            width={180}
          />
        </SettingRow>

        <SettingRow label="排序方向">
          <SegmentedControl
            options={SORT_DIR_OPTIONS}
            value={settings.sortAsc ? 'asc' : 'desc'}
            onChange={handleSortAscChange}
          />
        </SettingRow>
      </SettingSection>

      {/* ── 预览行为 ── */}
      <SettingSection title="预览行为" icon="eye">
        <SettingRow
          label="双击进入大图预览"
          description="开启后需要双击才能打开大图预览，单击仅选中照片"
        >
          <ToggleSwitch
            checked={settings.previewOnDoubleClick}
            onChange={handlePreviewOnDoubleClickChange}
            label="双击进入大图预览"
          />
        </SettingRow>

        <SettingRow
          label="自动隐藏预览界面"
          description="大图预览模式下，2 秒无操作后自动隐藏工具栏和胶片条"
        >
          <ToggleSwitch
            checked={settings.autoHidePreviewUi}
            onChange={handleAutoHidePreviewUiChange}
            label="自动隐藏预览界面"
          />
        </SettingRow>
      </SettingSection>

      {/* ── 删除行为 ── */}
      <SettingSection title="删除行为" icon="trash">
        <SettingRow
          label="移入回收站前确认"
          description="关闭后右键删除或按 Delete 会立即把照片移入回收站（仍可撤销）。永久删除始终需要确认。"
        >
          <ToggleSwitch
            checked={settings.confirmBeforeDelete ?? true}
            onChange={handleConfirmBeforeDeleteChange}
            label="移入回收站前确认"
          />
        </SettingRow>
      </SettingSection>
    </div>
  )
})
