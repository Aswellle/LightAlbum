/**
 * @file src/features/library/hooks/usePhotoCollection.ts
 * @description V2 集合数据 Hook — 替代原 usePhotoData
 *
 * 职责：
 *   - 接收 PhotoFilter，生成稳定的 CollectionKey
 *   - 管理 TanStack Query useInfiniteQuery
 *   - 将分页结果归一化写入 EntityStore + CollectionStore
 *   - 暴露集合状态（orderedIds / sections / total / hasMore）
 *
 * 不做的事：
 *   - 不直接返回 pages（禁止 flatMap）
 *   - 不在组件中重构 groups
 *   - 一个 collection 只维护一个 ordered ID 数组
 *   - Filter 变更时使用新 CollectionKey，旧集合保留缓存
 *
 * 实现结构：
 *   usePhotoCollection(filter)
 *     ├── queryKey = ['photos', 'collection', collectionKey]
 *     ├── fetch page (via repository)
 *     ├── normalize items → EntityStore.upsertMany(items)
 *     └── update CollectionStore (replaceFirstPage / appendPage)
 */

import { useLayoutEffect, useMemo, useRef, useCallback } from 'react'
import { useInfiniteQuery } from '@tanstack/react-query'
import type { PhotoFilter } from '@/types/ipc'
import type { PhotoPage } from '@/types/photo'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import {
  useCollectionStore,
  type PhotoCollection,
} from '@/stores/collectionStore'
import { fetchPhotoPage, PHOTO_PAGE_SIZE } from '@/data/photos/photoRepository'
import { buildCollectionKey } from '@/data/photos/photoQueries'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

// ─────────────────────────────────────────────────────────
//  Hook 返回类型
// ─────────────────────────────────────────────────────────

export interface UsePhotoCollectionResult {
  /** 当前集合（含 orderedIds / sections / total）*/
  collection: PhotoCollection | null
  /** 是否正在加载首页 */
  isInitialLoading: boolean
  /** 是否正在加载更多页 */
  isFetchingMore: boolean
  /** 是否有更多页 */
  hasMore: boolean
  /** 错误 */
  error: Error | null
  /** 集合内容是否已对应当前 filter（用于骨架屏/空态判定） */
  isSynced: boolean
  /** 视图键（切换时滚动复位） */
  viewKey: string
  /** 当前筛选条件下的总数 */
  totalCount: number
  /** 加载更多 */
  loadMore: () => void
  /** 刷新 */
  refresh: () => void
}

// ─────────────────────────────────────────────────────────
//  Hook
// ─────────────────────────────────────────────────────────

/**
 * 「哪些照片」的集合标识 —— 忽略排序字段。
 *
 * 切换排序（拍摄时间升/降序、或换排序字段）时照片集合本身没有变化，
 * 只是顺序变了。保留这个标识可以让查询在新顺序到达前沿用旧数据，
 * 避免先闪一帧骨架屏再出现照片。
 */
function buildPhotoSetKey(filter: PhotoFilter): string {
  const { sortBy: _sortBy, sortAsc: _sortAsc, ...rest } = filter
  return buildCollectionKey(rest)
}

export function usePhotoCollection(
  filter: PhotoFilter,
  options: { enabled?: boolean } = {},
): UsePhotoCollectionResult {
  const { enabled = true } = options
  const collectionKey = useMemo(() => buildCollectionKey(filter), [filter])
  const photoSetKey = useMemo(() => buildPhotoSetKey(filter), [filter])

  const upsertMany = usePhotoEntityStore((s) => s.upsertMany)
  const ensureCollection = useCollectionStore((s) => s.ensureCollection)
  const setActiveKey = useCollectionStore((s) => s.setActiveKey)
  const replaceFirstPage = useCollectionStore((s) => s.replaceFirstPage)
  const appendPage = useCollectionStore((s) => s.appendPage)

  // 确保集合存在并设为当前视图（layout effect：数据同步前完成）
  useLayoutEffect(() => {
    if (!enabled) return
    ensureCollection(collectionKey)
    setActiveKey(collectionKey)
  }, [enabled, collectionKey, ensureCollection, setActiveKey])

  const {
    data,
    fetchNextPage,
    hasNextPage,
    isFetchingNextPage,
    isPlaceholderData,
    isLoading,
    error,
    refetch,
  } = useInfiniteQuery({
    queryKey: ['photos', 'collection', collectionKey] as const,
    queryFn: ({ pageParam }) =>
      fetchPhotoPage(filter, pageParam as string | undefined, PHOTO_PAGE_SIZE),
    getNextPageParam: (lastPage: PhotoPage) => lastPage.nextCursor ?? undefined,
    initialPageParam: undefined as string | undefined,
    staleTime: Infinity,
    gcTime: 10 * 60 * 1000,
    enabled,
    // 仅切换排序时沿用上一份数据：
    //   同一批照片换一个顺序，没必要先清空再重新加载 —— 那会让网格
    //   闪一帧骨架屏（或空态）再显示照片。照片集合本身变了（切视图、
    //   改筛选）时不能沿用，否则会把上一个视图的照片画进新视图。
    placeholderData: (previousData, previousQuery) => {
      const previousKey = previousQuery?.queryKey[2]
      if (typeof previousKey !== 'string') return undefined
      try {
        const previousFilter = JSON.parse(previousKey) as PhotoFilter
        return buildPhotoSetKey(previousFilter) === photoSetKey ? previousData : undefined
      } catch {
        return undefined
      }
    },
  })

  // 跟踪已同步的页数与集合键，实现增量追加
  const prevPageCountRef = useRef(0)
  const syncedKeyRef = useRef<string | null>(null)
  const syncedFirstPageRef = useRef<PhotoPage | null>(null)

  useLayoutEffect(() => {
    if (!enabled) return

    if (!data) {
      prevPageCountRef.current = 0
      syncedKeyRef.current = collectionKey
      syncedFirstPageRef.current = null
      return
    }

    const currentPageCount = data.pages.length
    const total = data.pages[0]?.total ?? 0
    const firstPage = data.pages[0] ?? null

    // 只有「同一集合、第一页引用未变、页数变多」才是分页追加。
    // 失效重取会替换页对象，必须走全量替换，否则会重复追加历史页。
    const isAppend =
      syncedKeyRef.current === collectionKey &&
      prevPageCountRef.current > 0 &&
      currentPageCount > prevPageCountRef.current &&
      firstPage === syncedFirstPageRef.current

    if (!isAppend) {
      const allIds: string[] = []
      const allEntities: PhotoEntity[] = []
      for (const page of data.pages) {
        upsertMany(page.items as PhotoEntity[])
        for (const item of page.items) {
          allIds.push(item.id)
          allEntities.push(item as PhotoEntity)
        }
      }
      replaceFirstPage(
        collectionKey,
        allIds,
        allEntities,
        total,
        data.pages[data.pages.length - 1]?.nextCursor ?? null,
      )
    } else {
      // 新页追加 → 仅同步增量，不触碰已有实体/ID
      const newPages = data.pages.slice(prevPageCountRef.current)
      for (const page of newPages) {
        upsertMany(page.items as PhotoEntity[])
        appendPage(
          collectionKey,
          page.items.map((p) => p.id),
          page.items as PhotoEntity[],
          page.nextCursor,
        )
      }
    }

    syncedKeyRef.current = collectionKey
    syncedFirstPageRef.current = firstPage
    prevPageCountRef.current = currentPageCount
  }, [data, enabled, collectionKey, upsertMany, replaceFirstPage, appendPage])

  const loadMore = useCallback(
    () => {
      // 占位数据属于上一份排序：此时翻页会把新顺序的第 2 页接到旧首页后面，
      // 等真正的首页到达后又要整体替换。等首页落地再翻页。
      if (isPlaceholderData) return
      if (hasNextPage && !isFetchingNextPage) fetchNextPage()
    },
    [hasNextPage, isFetchingNextPage, isPlaceholderData, fetchNextPage],
  )

  const refresh = useCallback(() => {
    prevPageCountRef.current = 0
    refetch()
  }, [refetch])

  // 订阅当前集合状态
  const collection = useCollectionStore((s) => s.collections[collectionKey] ?? null)

  return {
    collection,
    isInitialLoading: isLoading,
    isFetchingMore: isFetchingNextPage,
    hasMore: hasNextPage ?? false,
    error: error as Error | null,
    isSynced: collection != null,
    viewKey: collectionKey,
    totalCount: collection?.total ?? 0,
    loadMore,
    refresh,
  }
}
