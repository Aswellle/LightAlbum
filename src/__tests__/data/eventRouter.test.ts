import { beforeEach, describe, expect, it, vi } from 'vitest'
import { QueryClient } from '@tanstack/react-query'
import { EventRouter } from '@/data/events/eventRouter'
import { photoQueryKeys } from '@/data/photos/photoQueries'
import { useLibrarySyncStore } from '@/data/events/librarySync'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'
import type { V2EventEnvelope } from '@/data/events/eventTypes'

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
    expect(usePhotoEntityStore.getState().byId[PHOTO.id]?.isFavorite).toBe(true)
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
