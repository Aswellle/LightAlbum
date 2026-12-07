/**
 * @file src/components/settings/sections/PerformanceSection.tsx
 * @description 性能设置分区
 *
 * 只保留用户真正可以调整的选项，不再展示线程优先级、连接池参数等
 * 普通用户无需了解的内部实现细节：
 *   - 缩略图工作线程数（下次启动生效）
 *   - 滚动预加载（立即生效）
 *   - 启动时补全缺失缩略图（下次启动生效）
 *
 * 磁盘缓存上限与回收站保留期属于存储管理，放在「存储」分区。
 */

import { memo, useCallback } from 'react'
import {
  SettingSection,
  SettingRow,
  SettingSelect,
  ToggleSwitch,
  SettingNote,
} from '../SettingsUI'
import { useUiStore } from '@/stores/uiStore'
import type { AppSettings } from '@/types/ipc'

interface PerformanceSectionProps {
  settings: AppSettings
  onChange: (partial: Partial<AppSettings>) => void
}

const THREAD_OPTIONS: Array<{ value: string; label: string }> = [
  { value: '0', label: '自动（推荐）' },
  { value: '1', label: '1 个线程' },
  { value: '2', label: '2 个线程' },
  { value: '3', label: '3 个线程' },
  { value: '4', label: '4 个线程' },
  { value: '6', label: '6 个线程' },
  { value: '8', label: '8 个线程' },
]

export const PerformanceSection = memo(function PerformanceSection({
  settings,
  onChange,
}: PerformanceSectionProps) {
  const setPreloadThumbnails = useUiStore((s) => s.setPreloadThumbnails)

  const handlePreloadChange = useCallback((v: boolean) => {
    setPreloadThumbnails(v)
    onChange({ preloadThumbnails: v })
  }, [setPreloadThumbnails, onChange])

  return (
    <div>
      <SettingSection title="缩略图" icon="cpu">
        <SettingRow
          label="工作线程数"
          description="同时生成缩略图的线程数量。自动模式按 CPU 核心数决定；修改后下次启动应用生效。"
        >
          <SettingSelect
            options={THREAD_OPTIONS}
            value={String(settings.thumbnailThreads ?? 0)}
            onChange={(v) => onChange({ thumbnailThreads: Number(v) })}
            width={140}
          />
        </SettingRow>

        <SettingRow
          label="滚动时预加载"
          description="提前加载即将进入视野的照片缩略图，滚动更顺畅；关闭后可减少后台读取与内存占用。"
        >
          <ToggleSwitch
            checked={settings.preloadThumbnails ?? true}
            onChange={handlePreloadChange}
            label="滚动时预加载"
          />
        </SettingRow>

        <SettingRow
          label="启动时补全缩略图"
          description="启动后在后台为缺失的缩略图排队；关闭后只在浏览时按需生成。下次启动应用生效。"
        >
          <ToggleSwitch
            checked={settings.thumbnailBackfillOnStartup ?? true}
            onChange={(v) => onChange({ thumbnailBackfillOnStartup: v })}
            label="启动时补全缩略图"
          />
        </SettingRow>

        <SettingNote>
          磁盘缓存上限与清理操作在「存储」分区。若界面出现异常，可清理缩略图缓存后重试。
        </SettingNote>
      </SettingSection>
    </div>
  )
})
