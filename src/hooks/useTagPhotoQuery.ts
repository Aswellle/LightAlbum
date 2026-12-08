/**
 * @file src/hooks/useTagPhotoQuery.ts
 * @description 标签视图照片查询 Hook（Fix: 标签搜索功能）
 *
 * 问题：
 *   TagFilterPanel 点击标签 → setView({type:'search', query:'#tagName'})
 *   但 usePhotoQuery 把 search 视图当做普通列表查询（photos_list），
 *   完全不处理 '#tagName' 语法，标签过滤无效。
 *
 * 方案：
 *   在 search 视图且 query 以 '#' 开头时：
 *     1. 从 tags 缓存中查找同名标签，取其 id
 *     2. 调用 api.search.query({ tagIds: [tagId] }) 逐页获取照片
 *     3. 归一化写入实体 store 与标签视图集合（与 usePhotoCollection 同构）
 *   返回 { isTagSearch, isSynced, viewKey } 供外层决定是否替代 usePhotoQuery。
 *
 * 使用方：PhotoGrid 中检测当前是否为标签搜索视图，若是则用本 hook。
 *
 * 闪烁修复：
 *   - 同步改用 useLayoutEffect（原 useEffect 在绘制后才写 store → 先闪一帧空内容）
 *   - 标签视图的首页/清空同样在绘制前完成；标签列表尚未加载完时不显示空态
 *   - 暴露 isSynced：为 false 时渲染层必须显示骨架屏，不得显示空态
 *   - usePhotoQuery 在标签视图下被禁用（enabled=false），避免两个写入方互相覆盖
 */

import { useCallback, useLayoutEffect, useMemo, useRef } from 'react'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { api } from '@/services/tauriIpc'
import { useUiStore, selectCurrentView } from '@/stores/uiStore'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import { useCollectionStore } from '@/stores/collectionStore'
import { useSelectionStore } from '@/stores/selectionStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'
import type { Tag } from '@/types/ipc'

export interface UseTagPhotoQueryResult {
  /** 当前是否是标签搜索模式（query 以 # 开头） */
  isTagSearch: boolean
  /** 提取的标签名（不含 #） */
  tagName:     string
  isLoading:   boolean
  /** 当前标签视图的集合内容是否已同步到 store */
  isSynced:    boolean
  /** 标签视图键（供内容区判断是否需要重置滚动位置） */
  viewKey:     string
  totalCount:  number
  /** 是否还有下一页 */
  hasMore:     boolean
  /** 加载下一页 */
  loadMore:    () => void
  /** 查询错误（错误态显示与重试） */
  error:       Error | null
  /** 重新请求标签与照片（错误态重试） */
  refresh:     () => void
}

const TAG_PAGE_SIZE = 100

/** 从 search view query 中提取标签名（去掉 # 前缀，trim） */
function extractTagName(query: string): string {
  return query.startsWith('#') ? query.slice(1).trim() : ''
}

export function useTagPhotoQuery(): UseTagPhotoQueryResult {
  const currentView  = useUiStore(selectCurrentView)
  const upsertMany   = usePhotoEntityStore((s) => s.upsertMany)
  const ensureCollection = useCollectionStore((s) => s.ensureCollection)
  const setActiveKey = useCollectionStore((s) => s.setActiveKey)
  const replaceFirstPage = useCollectionStore((s) => s.replaceFirstPage)
  const appendPage = useCollectionStore((s) => s.appendPage)
  const resetSelection = useSelectionStore((s) => s.reset)

  // 只在 search 视图且 query 以 '#' 开头时激活
  const isTagSearch =
    currentView.type === 'search' &&
    'query' in currentView &&
    typeof currentView.query === 'string' &&
    currentView.query.startsWith('#')

  const tagName = isTagSearch
    ? extractTagName(currentView.query)
    : ''

  const viewKey = `tag:${tagName.toLowerCase()}`

  // 获取所有标签列表，从中找到匹配的标签 id
  const {
    data: allTags = [],
    isLoading: tagsLoading,
    error: tagsError,
    refetch: refetchTags,
  } = useQuery<Tag[]>({
    queryKey: ['tags'],
    queryFn:  () => api.tags.list(),
    staleTime: 60_000,
    enabled:   isTagSearch,
  })

  const matchedTag = useMemo(() =>
    allTags.find((t) => t.name.toLowerCase() === tagName.toLowerCase()),
    [allTags, tagName]
  )

  // 用 search_photos 接口按 tagIds 分页查询照片
  const {
    data: searchData,
    isLoading: searchLoading,
    error: searchError,
    refetch: refetchSearch,
    hasNextPage,
    fetchNextPage,
    isFetchingNextPage,
  } = useInfiniteQuery({
    queryKey: ['tag-photos', matchedTag?.id ?? ''],
    queryFn: ({ pageParam }) =>
      api.search.query({
        tagIds: [matchedTag?.id ?? ''],
        limit: TAG_PAGE_SIZE,
        cursor: pageParam as string | undefined,
      }),
    getNextPageParam: (lastPage) => lastPage.nextCursor ?? undefined,
    initialPageParam: undefined as string | undefined,
    enabled: isTagSearch && !!matchedTag,
    staleTime: 30_000,
  })

  const isLoading = isTagSearch && (tagsLoading || searchLoading)
  const hasMore = isTagSearch && (hasNextPage ?? false)
  const loadMore = useCallback(() => {
    if (hasNextPage && !isFetchingNextPage) void fetchNextPage()
  }, [hasNextPage, isFetchingNextPage, fetchNextPage])

  // 离开标签视图后作废同步标记，再次进入同一标签时必须重新同步
  const syncedKeyRef = useRef<string | null>(null)
  const syncedPagesRef = useRef(0)
  const syncedFirstPageRef = useRef<unknown>(null)
  useLayoutEffect(() => {
    if (isTagSearch) return
    syncedKeyRef.current = null
    syncedPagesRef.current = 0
    syncedFirstPageRef.current = null
  }, [isTagSearch])

  // 绘制前同步到标签集合 —— 与普通视图共用 collectionStore / facade，
  // 切换标签时同一帧内替换，不留「空网格/空态」中间帧。
  useLayoutEffect(() => {
    if (!isTagSearch) return

    ensureCollection(viewKey)
    setActiveKey(viewKey)

    const keyChanged = syncedKeyRef.current !== viewKey
    if (keyChanged) {
      syncedKeyRef.current = viewKey
      syncedPagesRef.current = 0
      syncedFirstPageRef.current = null
      resetSelection()
    }

    if (tagsLoading || searchLoading) return

    const pages = searchData?.pages
    if (pages && pages.length > 0) {
      const firstPage = pages[0]
      const isAppend =
        !keyChanged &&
        syncedPagesRef.current > 0 &&
        pages.length > syncedPagesRef.current &&
        firstPage === syncedFirstPageRef.current

      if (isAppend) {
        for (const page of pages.slice(syncedPagesRef.current)) {
          const items = page.items as PhotoEntity[]
          upsertMany(items)
          appendPage(
            viewKey,
            items.map((item) => item.id),
            items,
            page.nextCursor,
          )
        }
      } else {
        const allIds: string[] = []
        const allEntities: PhotoEntity[] = []
        for (const page of pages) {
          const items = page.items as PhotoEntity[]
          upsertMany(items)
          for (const item of items) {
            allIds.push(item.id)
            allEntities.push(item)
          }
        }
        replaceFirstPage(
          viewKey,
          allIds,
          allEntities,
          firstPage?.total ?? 0,
          pages[pages.length - 1]?.nextCursor ?? null,
        )
      }

      syncedPagesRef.current = pages.length
      syncedFirstPageRef.current = firstPage
    } else if (!matchedTag) {
      // 标签名未找到 → 空态
      replaceFirstPage(viewKey, [], [], 0, null)
    }
  }, [
    isTagSearch,
    viewKey,
    tagsLoading,
    searchLoading,
    searchData,
    matchedTag,
    upsertMany,
    ensureCollection,
    setActiveKey,
    replaceFirstPage,
    appendPage,
    resetSelection,
  ])

  const refresh = useCallback(() => {
    if (!isTagSearch) return
    void refetchTags()
    void refetchSearch()
  }, [isTagSearch, refetchTags, refetchSearch])

  return {
    isTagSearch,
    tagName,
    isLoading,
    isSynced:   isTagSearch && syncedKeyRef.current === viewKey,
    viewKey,
    totalCount: searchData?.pages[0]?.total ?? 0,
    hasMore,
    loadMore,
    error: (isTagSearch ? (tagsError ?? searchError) : null) as Error | null,
    refresh,
  }
}
