/**
 * @file src/__tests__/services/eventBusScanCompleted.test.tsx
 * @description `scan:completed` 的完成提示必须如实反映扫描是否完整。
 *
 * `errors` 既包含读不了的位置，也包含扫描时还在写入、没有读取的文件。
 * 大于 0 时不能报成成功，并且要说清楚这些项目会在下一次扫描时重新处理。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, render, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'

type Handler = (event: { payload: unknown }) => void

const listeners = new Map<string, Handler>()

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((event: string, handler: Handler) => {
    listeners.set(event, handler)
    return Promise.resolve(() => {
      listeners.delete(event)
    })
  }),
}))

vi.mock('@/services/tauriIpc', () => ({
  api: {
    photos: { resolvePaths: vi.fn().mockResolvedValue([]) },
    library: { getSyncState: vi.fn().mockResolvedValue({ revision: 1 }) },
  },
}))

import { useEventBus } from '@/services/eventBus'
import { useUiStore, type ToastItem } from '@/stores/uiStore'
import { useLibrarySyncStore } from '@/data/events/librarySync'
import { resetScanNotificationState } from '@/services/scanNotifications'

const added: Omit<ToastItem, 'id'>[] = []

function BusMount() {
  useEventBus()
  return null
}

function mount() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  render(
    <QueryClientProvider client={client}>
      <BusMount />
    </QueryClientProvider>,
  )
}

function completed(payload: Record<string, unknown>) {
  const handler = listeners.get('scan:completed')
  expect(handler).toBeDefined()
  act(() => {
    handler?.({
      payload: {
        folder:    'D:/Photos',
        totalNew:  1200,
        totalUpdated: 0,
        durationMs: 4200,
        revision:  2,
        ...payload,
      },
    })
  })
}

const toasts = () => added.map((t) => `${t.variant}: ${t.message}`)

beforeEach(async () => {
  listeners.clear()
  added.length = 0
  resetScanNotificationState()
  useLibrarySyncStore.setState({ latestRevision: 1 })
  // toast 工厂最终调用 store 里的 addToast；替换它来收集提示，不依赖渲染
  useUiStore.setState({
    isScanning:   true,
    scanProgress: { taskId: 't', folder: 'D:/Photos', phase: 'indexing', discovered: 0, indexed: 0, thumbnailsDone: 0, errors: 0, speedPerSec: 0, etaSeconds: null, percent: 0 },
    addToast:     (item) => {
      added.push(item)
      return 'test-toast'
    },
  })
  mount()
  await waitFor(() => expect(listeners.has('scan:completed')).toBe(true))
})

afterEach(() => {
  cleanup()
})

describe('eventBus · scan:completed 提示', () => {
  it('没有错误时报成功', () => {
    completed({ errors: 0 })
    expect(toasts()).toEqual(['success: 扫描完成：新增 1200 张，更新 0 张（用时 4.2s）'])
  })

  it('有未处理的项目时报警告，不报成功', () => {
    completed({ errors: 3 })
    expect(toasts()).toEqual([
      'warning: 扫描完成，3 项未处理（正在写入或无法读取），下次扫描时重试：新增 1200 张，更新 0 张（用时 4.2s）',
    ])
  })

  it('取消的扫描如实说明，不与“未处理”混在一起', () => {
    completed({ errors: 2, cancelled: true, totalNew: 40 })
    expect(toasts()).toEqual(['info: 扫描已取消：新增 40 张，更新 0 张（用时 4.2s）'])
  })

  it('完成后退出扫描状态', () => {
    completed({ errors: 0 })
    expect(useUiStore.getState().isScanning).toBe(false)
    expect(useUiStore.getState().scanProgress).toBeNull()
  })
})
