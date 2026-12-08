/**
 * @file src/__tests__/hooks/useTheme.test.tsx
 * @description 启动主题加载：settings_get 返回前不得把默认值写回磁盘，
 *              否则慢磁盘下会用 'system' 覆盖用户已保存的主题。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render } from '@testing-library/react'

vi.hoisted(() => {
  Object.defineProperty(window, 'matchMedia', {
    writable: true,
    value: vi.fn().mockImplementation((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
      addListener: vi.fn(),
      removeListener: vi.fn(),
      dispatchEvent: vi.fn(),
    })),
  })
})

const deferred = vi.hoisted(() => {
  let resolve!: (value: unknown) => void
  const promise = new Promise<unknown>((r) => { resolve = r })
  return { promise, resolve }
})

vi.mock('@/services/tauriIpc', () => ({
  api: {
    settings: {
      get: vi.fn(() => deferred.promise),
      update: vi.fn().mockResolvedValue({}),
    },
  },
}))

import { useTheme } from '@/hooks/useTheme'
import { useUiStore } from '@/stores/uiStore'
import { api } from '@/services/tauriIpc'
import type { AppSettings } from '@/types/ipc'

const savedSettings = {
  theme: 'dark',
  gridDensity: 2,
  sortBy: 'created_at',
  sortAsc: false,
  sidebarWidth: 220,
  autoHidePreviewUi: true,
  previewOnDoubleClick: false,
  layoutMode: 'grid',
  confirmBeforeDelete: true,
  recycleBinRetentionDays: 30,
  thumbnailCacheLimitMb: 5120,
  thumbnailThreads: 0,
  fileWatcherEnabled: true,
  preloadThumbnails: true,
  thumbnailBackfillOnStartup: true,
} as AppSettings

function Harness() {
  useTheme()
  return null
}

describe('useTheme startup persistence', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
    useUiStore.setState({ theme: 'system' })
  })

  afterEach(() => {
    cleanup()
    vi.useRealTimers()
  })

  it('does not overwrite the saved theme before settings finish loading', async () => {
    render(<Harness />)

    // 设置仍未返回：挂载 600ms 后也不应写回默认值。
    await vi.advanceTimersByTimeAsync(600)
    expect(api.settings.update).not.toHaveBeenCalled()

    await act(async () => {
      deferred.resolve(savedSettings)
      await Promise.resolve()
    })

    expect(useUiStore.getState().theme).toBe('dark')

    await vi.advanceTimersByTimeAsync(600)
    expect(api.settings.update).not.toHaveBeenCalledWith({ theme: 'system' })
  })
})
