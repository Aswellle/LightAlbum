// src/__tests__/features/library/usePhotoCollection.test.tsx
import type { ReactNode } from 'react'
import { act, renderHook, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { usePhotoCollection } from '@/features/library/hooks/usePhotoCollection'
import { useCollectionStore } from '@/stores/collectionStore'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import { fetchPhotoPage } from '@/data/photos/photoRepository'
import { buildCollectionKey } from '@/data/photos/photoQueries'
import type { PhotoFilter } from '@/types/ipc'
import type { PhotoPage } from '@/types/photo'

vi.mock('@/data/photos/photoRepository', () => ({
  PHOTO_PAGE_SIZE: 100,
  fetchPhotoPage: vi.fn(),
}))

const fetchPhotoPageMock = vi.mocked(fetchPhotoPage)

const FILTER_A: PhotoFilter = { sortBy: 'created_at', sortAsc: false }
const FILTER_B: PhotoFilter = { sortBy: 'created_at', sortAsc: true }

function photo(id: string): PhotoPage['items'][number] {
  return {
    id,
    fileName: `${id}.jpg`,
    width: 100,
    height: 100,
    orientation: 1,
    createdAt: '2025-03-01T00:00:00Z',
    isFavorite: false,
    isDeleted: false,
    thumbnailS: null,
    thumbnailM: null,
    format: 'jpeg',
    folderPath: '/photos',
  }
}

function page(ids: string[], nextCursor: string | null, total: number): PhotoPage {
  return { items: ids.map(photo), nextCursor, total }
}

function createWrapper() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  })
  return function Wrapper({ children }: { children: ReactNode }) {
    return <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
  }
}

beforeEach(() => {
  fetchPhotoPageMock.mockReset()
  usePhotoEntityStore.getState().clear()
  useCollectionStore.getState().clear()
})

describe('usePhotoCollection', () => {
  it('首页写入集合，追加页只扩展 orderedIds 且保持 epoch', async () => {
    fetchPhotoPageMock
      .mockResolvedValueOnce(page(['a'], 'c1', 2))
      .mockResolvedValueOnce(page(['b'], null, 2))

    const { result } = renderHook(() => usePhotoCollection(FILTER_A), {
      wrapper: createWrapper(),
    })

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a']))

    const key = buildCollectionKey(FILTER_A)
    const epochAfterFirstPage = useCollectionStore.getState().collections[key]?.epoch
    expect(usePhotoEntityStore.getState().byId.get("a")?.id).toBe('a')

    act(() => result.current.loadMore())

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a', 'b']))
    expect(useCollectionStore.getState().collections[key]?.epoch).toBe(epochAfterFirstPage)
    expect(result.current.hasMore).toBe(false)
  })

  it('切换集合键后重新全量替换，不会沿用旧页数', async () => {
    fetchPhotoPageMock.mockResolvedValueOnce(page(['a'], null, 1))

    const { result, rerender } = renderHook(
      ({ filter }: { filter: PhotoFilter }) => usePhotoCollection(filter),
      { initialProps: { filter: FILTER_A }, wrapper: createWrapper() },
    )

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a']))

    fetchPhotoPageMock.mockResolvedValueOnce(page(['c'], null, 1))
    rerender({ filter: FILTER_B })

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['c']))
  })

  it('切换排序方向时沿用上一份照片，不出现空集合帧', async () => {
    fetchPhotoPageMock.mockResolvedValueOnce(page(['a', 'b'], null, 2))

    const { result, rerender } = renderHook(
      ({ filter }: { filter: PhotoFilter }) => usePhotoCollection(filter),
      { initialProps: { filter: FILTER_A }, wrapper: createWrapper() },
    )

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a', 'b']))

    // 新顺序还在路上：集合必须继续持有旧数据，否则网格会先闪一帧骨架屏 / 空态。
    let resolveNext: (value: PhotoPage) => void = () => {}
    fetchPhotoPageMock.mockImplementationOnce(
      () => new Promise<PhotoPage>((resolve) => { resolveNext = resolve }),
    )
    rerender({ filter: FILTER_B })

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a', 'b']))
    expect(result.current.isInitialLoading).toBe(false)

    resolveNext(page(['b', 'a'], null, 2))
    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['b', 'a']))
  })

  it('切换照片集合（非排序变化）时不沿用上一份数据', async () => {
    fetchPhotoPageMock.mockResolvedValueOnce(page(['a'], null, 1))

    const { result, rerender } = renderHook(
      ({ filter }: { filter: PhotoFilter }) => usePhotoCollection(filter),
      { initialProps: { filter: FILTER_A }, wrapper: createWrapper() },
    )

    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual(['a']))

    fetchPhotoPageMock.mockImplementationOnce(
      () => new Promise<PhotoPage>(() => {}),
    )
    rerender({ filter: { ...FILTER_A, favoritesOnly: true } })

    // 收藏视图没有数据时绝不能把「所有照片」画进去。
    await waitFor(() => expect(result.current.collection?.orderedIds).toEqual([]))
  })
})
