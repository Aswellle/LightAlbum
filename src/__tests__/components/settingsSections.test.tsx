/**
 * @file src/__tests__/components/settingsSections.test.tsx
 * @description 设置面板接线回归：主题、布局、删除确认、性能选项必须同时
 *              更新运行时 store 与待保存的 AppSettings。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'

vi.mock('@/services/tauriIpc', () => ({
  api: {
    settings: {
      update: vi.fn().mockResolvedValue({}),
    },
  },
}))

import { GeneralSection } from '@/components/settings/sections/GeneralSection'
import { AppearanceSection } from '@/components/settings/sections/AppearanceSection'
import { PerformanceSection } from '@/components/settings/sections/PerformanceSection'
import { useUiStore } from '@/stores/uiStore'
import { useLayoutStore } from '@/stores/layoutStore'
import { api } from '@/services/tauriIpc'
import type { AppSettings } from '@/types/ipc'

const baseSettings: AppSettings = {
  theme:          'system',
  gridDensity:    2,
  sortBy:         'created_at',
  sortAsc:        false,
  sidebarWidth:   220,
  autoHidePreviewUi: true,
  previewOnDoubleClick: false,
  layoutMode:     'grid',
  confirmBeforeDelete: true,
  recycleBinRetentionDays: 30,
  thumbnailCacheLimitMb: 5120,
  thumbnailThreads: 0,
  fileWatcherEnabled: true,
  preloadThumbnails: true,
  thumbnailBackfillOnStartup: true,
  ocrEnabled: false,
  ocrMaxImageSide: 2048,
}

beforeEach(() => {
  useUiStore.setState({
    theme: 'system',
    confirmBeforeDelete: true,
    preloadThumbnails: true,
  })
  useLayoutStore.setState({ mode: 'grid' })
})

afterEach(() => {
  cleanup()
  vi.clearAllMocks()
})

describe('settings sections wiring', () => {
  it('general: the delete-confirmation toggle updates the store and settings', () => {
    const onChange = vi.fn()
    render(<GeneralSection settings={baseSettings} onChange={onChange} />)

    fireEvent.click(screen.getByRole('switch', { name: '移入回收站前确认' }))

    expect(useUiStore.getState().confirmBeforeDelete).toBe(false)
    expect(onChange).toHaveBeenCalledWith({ confirmBeforeDelete: false })
  })

  it('appearance: theme and layout controls update their stores', async () => {
    const onChange = vi.fn()
    render(<AppearanceSection settings={baseSettings} onChange={onChange} />)

    fireEvent.click(screen.getByRole('button', { name: '浅色' }))

    expect(useUiStore.getState().theme).toBe('light')
    expect(onChange).toHaveBeenCalledWith({ theme: 'light' })

    fireEvent.click(screen.getByRole('button', { name: '瀑布流' }))

    expect(useLayoutStore.getState().mode).toBe('waterfall')
    // 布局切换会防抖写回 AppSettings，重启后保持。
    await vi.waitFor(() => {
      expect(vi.mocked(api.settings.update)).toHaveBeenCalledWith({ layoutMode: 'waterfall' })
    }, { timeout: 2_000 })
  })

  it('performance: preload and thread controls update settings', () => {
    const onChange = vi.fn()
    render(<PerformanceSection settings={baseSettings} onChange={onChange} />)

    fireEvent.click(screen.getByRole('switch', { name: '滚动时预加载' }))

    expect(useUiStore.getState().preloadThumbnails).toBe(false)
    expect(onChange).toHaveBeenCalledWith({ preloadThumbnails: false })

    fireEvent.change(screen.getByRole('combobox'), { target: { value: '4' } })

    expect(onChange).toHaveBeenCalledWith({ thumbnailThreads: 4 })
  })
})
