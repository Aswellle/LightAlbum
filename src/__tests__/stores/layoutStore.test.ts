/**
 * @file src/__tests__/stores/layoutStore.test.ts
 * @description 布局偏好持久化：Ctrl+滚轮调整的密度必须写回设置，
 *              启动时的 init 恢复不得反向覆盖已保存的值。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'

vi.mock('@/services/tauriIpc', () => ({
  api: {
    settings: {
      update: vi.fn().mockResolvedValue({}),
    },
  },
}))

import { useLayoutStore } from '@/stores/layoutStore'
import { api } from '@/services/tauriIpc'

describe('layoutStore persistence', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    vi.clearAllMocks()
    useLayoutStore.setState({ density: 2, mode: 'grid', sortBy: 'created_at', sortAsc: false })
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('persists a density change made with Ctrl+wheel after the debounce', async () => {
    useLayoutStore.getState().setDensity(3)
    expect(api.settings.update).not.toHaveBeenCalled()

    await vi.advanceTimersByTimeAsync(500)

    expect(api.settings.update).toHaveBeenCalledWith({ gridDensity: 3 })
  })

  it('coalesces rapid density changes into the last value', async () => {
    const store = useLayoutStore.getState()
    store.setDensity(1)
    store.setDensity(4)

    await vi.advanceTimersByTimeAsync(500)

    expect(api.settings.update).toHaveBeenCalledTimes(1)
    expect(api.settings.update).toHaveBeenCalledWith({ gridDensity: 4 })
  })

  it('does not write settings when init restores the saved values', async () => {
    useLayoutStore.getState().init({
      mode: 'waterfall',
      density: 4,
      sortBy: 'file_name',
      sortAsc: true,
    })

    await vi.advanceTimersByTimeAsync(500)

    expect(api.settings.update).not.toHaveBeenCalled()
  })
})
