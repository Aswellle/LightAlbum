/**
 * @file src/__tests__/services/eventBusOcr.test.tsx
 * @description `ocr:status` 事件必须直接写入查询缓存。
 *
 * OCR 是独立后台任务，不参与照片集合的 revision 协议；设置页与搜索框都
 * 订阅同一份 `['ocr','status']` 数据。这里断言事件到达后缓存被替换，
 * 防止后端推送的状态被前端的 staleTime: Infinity 永久忽略。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, render } from '@testing-library/react'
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
  },
}))

import { useEventBus } from '@/services/eventBus'
import type { OcrStatus } from '@/types/ocr'

function Host({ client }: { client: QueryClient }) {
  return (
    <QueryClientProvider client={client}>
      <BusMount />
    </QueryClientProvider>
  )
}

function BusMount() {
  useEventBus()
  return null
}

const STATUS: OcrStatus = {
  enabled: true,
  paused: false,
  model: { state: 'installed' },
  counts: {
    pending: 3,
    processing: 1,
    done: 10,
    empty: 2,
    unsupported: 0,
    failed: 1,
    totalPhotos: 16,
  },
  engine: 'ppocrv6_small.ort.1',
  maxImageSide: 2048,
}

beforeEach(() => {
  listeners.clear()
})

afterEach(() => {
  cleanup()
})

describe('eventBus · ocr:status', () => {
  it('把事件载荷写入 [ocr, status] 查询缓存', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } })
    client.setQueryData(['ocr', 'status'], { ...STATUS, enabled: false })

    render(<Host client={client} />)

    await vi.waitFor(() => expect(listeners.has('ocr:status')).toBe(true))
    const handler = listeners.get('ocr:status')
    expect(handler).toBeDefined()
    handler?.({ payload: STATUS })

    expect(client.getQueryData(['ocr', 'status'])).toEqual(STATUS)
  })
})
