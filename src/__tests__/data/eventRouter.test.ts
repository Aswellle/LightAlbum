import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { QueryClient } from '@tanstack/react-query'
import { EventRouter } from '@/data/events/eventRouter'
import { photoQueryKeys } from '@/data/photos/photoQueries'
import { useLibrarySyncStore } from '@/data/events/librarySync'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'
import type { V2EventEnvelope } from '@/data/events/eventTypes'
import { api } from '@/services/tauriIpc'

const PHOTO: PhotoEntity = {
  id: 'p-1',
  fileName: 'p-1.jpg',
  width: 1200,
  height: 800,
  orientation: 1,
  createdAt: '2025-06-28T10:00:00Z',
  isFavorite: false,
  isDeleted: false,
  thumbnailS: null,
  thumbnailM: null,
  format: 'jpeg',
  folderPath: 'C:/photos',
}

function photoUpdated(
  seq: number,
  payload: { photoId: string; fields: string[]; patch?: Record<string, unknown> },
): V2EventEnvelope {
  return {
    version: 1,
    type: 'photo:updated',
    seq,
    revision: 0,
    emittedAt: 0,
    payload,
  } as V2EventEnvelope
}

function libraryChanged(
  seq: number,
  payload: {
    added: string[]
    modified: string[]
    removed: string[]
    addedCount?: number
    modifiedCount?: number
    removedCount?: number
    refresh?: boolean
  },
): V2EventEnvelope {
  return {
    version: 1,
    type: 'library:changed',
    seq,
    revision: 0,
    emittedAt: 0,
    payload,
  } as V2EventEnvelope
}

describe('EventRouter library:changed', () => {
  beforeEach(() => {
    vi.useFakeTimers()
    // api.photos.resolvePaths 是 setup.ts 里的持久 vi.fn()，调用历史会跨
    // 用例累积；每个用例前清空历史并恢复默认实现。
    vi.clearAllMocks()
    vi.mocked(api.photos.resolvePaths).mockResolvedValue([])
    localStorage.clear()
    useLibrarySyncStore.getState().reset()
    usePhotoEntityStore.getState().clear()
    usePhotoEntityStore.getState().upsertMany([PHOTO])
  })

  afterEach(() => {
    vi.useRealTimers()
  })

  it('把 added/modified/removed 当作文件路径解析，只刷新受影响的实体', async () => {
    vi.spyOn(api.photos, 'resolvePaths').mockResolvedValue([
      { id: PHOTO.id, filePath: 'C:/photos/p-1.jpg', isDeleted: false },
    ])

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent(
      libraryChanged(1, {
        added: [],
        modified: ['C:/photos/p-1.jpg'],
        removed: [],
      }),
    )

    // 事件先进入 200ms 合并窗口，窗口结束时才解析并应用。
    expect(invalidate).not.toHaveBeenCalled()
    await vi.advanceTimersByTimeAsync(250)

    // 只失效该照片的详情，不做整表重取。
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: photoQueryKeys.detail(PHOTO.id) }),
    )
    expect(usePhotoEntityStore.getState().byId.get(PHOTO.id)).toBeDefined()
  })

  it('多个连续事件合并成一次路径解析', async () => {
    const resolve = vi
      .spyOn(api.photos, 'resolvePaths')
      .mockResolvedValue([{ id: PHOTO.id, filePath: 'C:/photos/p-1.jpg', isDeleted: false }])

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)

    for (let i = 0; i < 5; i++) {
      router.handleEvent(
        libraryChanged(i + 1, {
          added: [],
          modified: [`C:/photos/p-${i}.jpg`],
          removed: [],
        }),
      )
    }
    await vi.advanceTimersByTimeAsync(250)

    expect(resolve).toHaveBeenCalledTimes(1)
    expect(resolve.mock.calls[0][0]).toHaveLength(5)
  })

  it('removed 路径对应的实体从 store 与集合中移除', async () => {
    vi.spyOn(api.photos, 'resolvePaths').mockResolvedValue([
      { id: PHOTO.id, filePath: 'C:/photos/p-1.jpg', isDeleted: true },
    ])

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)

    router.handleEvent(
      libraryChanged(1, {
        added: [],
        modified: [],
        removed: ['C:/photos/p-1.jpg'],
      }),
    )
    await vi.advanceTimersByTimeAsync(250)

    expect(usePhotoEntityStore.getState().byId.get(PHOTO.id)).toBeUndefined()
  })

  it('路径解析失败时退化为整表刷新', async () => {
    vi.spyOn(api.photos, 'resolvePaths').mockRejectedValue(new Error('backend down'))

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent(
      libraryChanged(1, {
        added: [],
        modified: ['C:/photos/p-1.jpg'],
        removed: [],
      }),
    )
    await vi.advanceTimersByTimeAsync(250)

    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({
        queryKey: photoQueryKeys.all,
        refetchType: 'active',
      }),
    )
  })

  it('明细被截断的事件（数量大于路径数）直接整表刷新，不逐条解析', async () => {
    const resolve = vi.spyOn(api.photos, 'resolvePaths')

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    // 首次导入大量照片：Rust 侧只带前 2000 条路径，真实数量在 addedCount 里。
    router.handleEvent(
      libraryChanged(1, {
        added: Array.from({ length: 2000 }, (_, i) => `C:/photos/new-${i}.jpg`),
        modified: [],
        removed: [],
        addedCount: 100_000,
        modifiedCount: 0,
        removedCount: 0,
      }),
    )
    await vi.advanceTimersByTimeAsync(250)

    expect(resolve).not.toHaveBeenCalled()
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: photoQueryKeys.all, refetchType: 'active' }),
    )
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: ['stats'], refetchType: 'active' }),
    )
  })

  it('同一张照片先新增后修改不会被误判为截断', async () => {
    const resolve = vi
      .spyOn(api.photos, 'resolvePaths')
      .mockResolvedValue([{ id: PHOTO.id, filePath: 'C:/photos/p-1.jpg', isDeleted: false }])

    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)

    router.handleEvent(
      libraryChanged(1, {
        added: ['C:/photos/p-1.jpg'],
        modified: [],
        removed: [],
        addedCount: 1,
        modifiedCount: 0,
        removedCount: 0,
      }),
    )
    router.handleEvent(
      libraryChanged(2, {
        added: [],
        modified: ['C:/photos/p-1.jpg'],
        removed: [],
        addedCount: 0,
        modifiedCount: 1,
        removedCount: 0,
      }),
    )
    await vi.advanceTimersByTimeAsync(250)

    // 两个事件合并后仍然走局部更新：只解析这一个路径。
    expect(resolve).toHaveBeenCalledTimes(1)
    expect(resolve.mock.calls[0][0]).toEqual(['C:/photos/p-1.jpg'])
  })

  it('公开变化与私密变化混合时仍然刷新当前视图', async () => {
    const resolve = vi.spyOn(api.photos, 'resolvePaths').mockResolvedValue([])
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent(
      libraryChanged(1, {
        added: [],
        modified: ['C:/photos/public.jpg'],
        removed: [],
        refresh: true,
      }),
    )
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({ queryKey: photoQueryKeys.all, refetchType: 'active' }),
    )
    await vi.advanceTimersByTimeAsync(250)
    expect(resolve).toHaveBeenCalledWith(['C:/photos/public.jpg'])
  })

  it('私密变化只要求刷新当前视图，不解析路径', async () => {
    const resolve = vi.spyOn(api.photos, 'resolvePaths')
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent(
      libraryChanged(1, {
        added: [],
        modified: [],
        removed: [],
        addedCount: 0,
        modifiedCount: 0,
        removedCount: 0,
        refresh: true,
      }),
    )

    expect(resolve).not.toHaveBeenCalled()
    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({
        queryKey: photoQueryKeys.all,
        refetchType: 'active',
      }),
    )
  })
})

describe('EventRouter revision gap', () => {
  it('检测到 revision 缺口时全量失效', () => {
    localStorage.clear()
    useLibrarySyncStore.getState().reset()
    useLibrarySyncStore.getState().setRevision(5)
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    const router = new EventRouter(queryClient)
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent({
      version: 1,
      type: 'library:changed',
      seq: 1,
      revision: 8,
      emittedAt: 0,
      payload: { added: [], modified: [], removed: [] },
    } as V2EventEnvelope)

    expect(invalidate).toHaveBeenCalledWith(
      expect.objectContaining({
        queryKey: photoQueryKeys.all,
        refetchType: 'all',
      }),
    )
    expect(useLibrarySyncStore.getState().latestRevision).toBe(8)
  })
})

describe('EventRouter photo:updated', () => {
  let queryClient: QueryClient
  let router: EventRouter

  beforeEach(() => {
    localStorage.clear()
    useLibrarySyncStore.getState().reset()
    usePhotoEntityStore.getState().clear()
    usePhotoEntityStore.getState().upsertMany([PHOTO])

    queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    router = new EventRouter(queryClient)
  })

  it('事件携带 patch 时直接更新实体与详情缓存，不触发重取', () => {
    queryClient.setQueryData(photoQueryKeys.detail(PHOTO.id), {
      id: PHOTO.id,
      fileName: PHOTO.fileName,
      extra: 'kept',
    })
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    const handled = router.handleEvent(
      photoUpdated(1, {
        photoId: PHOTO.id,
        fields: ['isFavorite'],
        patch: { isFavorite: true },
      }),
    )

    expect(handled).toBe(true)
    expect(usePhotoEntityStore.getState().byId.get(PHOTO.id)?.isFavorite).toBe(true)
    expect(queryClient.getQueryData(photoQueryKeys.detail(PHOTO.id))).toMatchObject({
      id: PHOTO.id,
      fileName: PHOTO.fileName,
      extra: 'kept',
      isFavorite: true,
    })
    expect(invalidate).not.toHaveBeenCalled()
  })

  it('缺少 patch 的旧事件退回详情失效并重新获取', () => {
    const invalidate = vi.spyOn(queryClient, 'invalidateQueries')

    router.handleEvent(
      photoUpdated(1, { photoId: PHOTO.id, fields: ['rating'] }),
    )

    expect(invalidate).toHaveBeenCalledWith({
      queryKey: photoQueryKeys.detail(PHOTO.id),
    })
  })

  it('重复 seq 的事件被丢弃', () => {
    expect(router.handleEvent(photoUpdated(2, { photoId: PHOTO.id, fields: [] }))).toBe(true)
    expect(router.handleEvent(photoUpdated(2, { photoId: PHOTO.id, fields: [] }))).toBe(false)
  })
})
