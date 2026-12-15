/**
 * @file src/hooks/usePhotoQuery.ts
 * @description 协调层 Hook — 视图感知、状态协调，数据读取委托给 usePhotoCollection
 *
 * 职责：
 *   - 从 layoutStore 读取 viewState
 *   - 调用 viewStateToFilter() 构建 PhotoFilter
 *   - 视图切换时清空选中（照片内容的替换由 usePhotoCollection 原子完成）
 *   - 把协调后的 filter 交给 usePhotoCollection
 *
 * 不做的事：
 *   - 不直接调用 api.*
 *   - 不管理 TanStack Query 状态
 *   - 不直接写入实体/集合 store（由 usePhotoCollection 负责）
 *
 * 闪烁修复：
 *   旧实现在 filter 变化时先清空照片列表，但清空发生在绘制之后、新数据
 *   写入之前，于是切换选项卡会闪一帧空白网格/空态。
 *   usePhotoCollection 的 viewKey 同步在绘制前原子替换内容，这里只负责
 *   清空选中项。
 */

import { useContext, useEffect, useMemo, useRef } from 'react'
import { useUiStore, selectCurrentView, selectSearchScope } from '@/stores/uiStore'
import { useLayoutStore, selectSortBy, selectSortAsc } from '@/stores/layoutStore'
import { useSelectionStore } from '@/stores/selectionStore'
import { viewStateToFilter } from '@/types/layout'
import { usePhotoCollection } from '@/features/library/hooks/usePhotoCollection'
import { AlbumContext } from '@/components/album/AlbumView'
import { isIpcError, type PhotoFilter } from '@/types/ipc'

export interface UsePhotoQueryResult {
  isLoading: boolean
  isFetchingMore: boolean
  hasMore: boolean
  totalCount: number
  loadMore: () => void
  /** 重新请求当前视图（错误态重试） */
  refresh: () => void
  error: Error | null
  viewKey: string
  isSynced: boolean
}

export interface UsePhotoQueryOptions {
  /**
   * false = 当前视图由其它 hook 提供数据（标签视图走 useTagPhotoQuery）。
   * 此时本 hook 不发起查询、不写入集合 store，避免两个写入方互相覆盖造成闪烁。
   */
  enabled?: boolean
}

export function usePhotoQuery(options?: UsePhotoQueryOptions): UsePhotoQueryResult {
  const enabled        = (options?.enabled ?? true)
  const currentView    = useUiStore(selectCurrentView)
  const searchScope    = useUiStore(selectSearchScope)
  const sortBy         = useLayoutStore(selectSortBy)
  const sortAsc        = useLayoutStore(selectSortAsc)
  const resetSelection = useSelectionStore((s) => s.reset)
  // SEC-H3: read session token from AlbumContext (set by PrivateAlbumView on unlock)
  const { sessionToken, onTokenExpired } = useContext(AlbumContext)

  // 判断是否为 tag 搜索视图（由 useTagPhotoQuery 负责写入集合 store）
  const isTagSearch =
    currentView.type === 'search' &&
    'query' in currentView &&
    typeof currentView.query === 'string' &&
    currentView.query.startsWith('#')

  // 构建 filter：视图特定字段（base）优先级高于 layoutStore 默认排序
  // SEC-H3: include sessionToken so backend can authorize private album access
  const filter = useMemo((): PhotoFilter => {
    if (isTagSearch) return { isDeleted: false }
    const base = viewStateToFilter(currentView)
    // 搜索范围：图片文字 / 全部时附加 OCR 条件；文件信息维持原文本条件。
    if (currentView.type === 'search') {
      if (searchScope === 'image_text') {
        base.text = undefined
        base.ocrText = currentView.query
      } else if (searchScope === 'all') {
        base.ocrText = currentView.query
      }
    }
    return {
      sortBy,
      sortAsc,
      ...base,
      ...(sessionToken != null ? { sessionToken } : {}),
    }
  }, [currentView, sortBy, sortAsc, isTagSearch, sessionToken, searchScope])

  // 视图切换时清空选中（防止对已不在视图中的照片执行批量操作）
  const prevFilterRef = useRef<string>('')
  useEffect(() => {
    if (isTagSearch) return
    const curr = JSON.stringify(filter)
    if (prevFilterRef.current !== curr) {
      prevFilterRef.current = curr
      resetSelection()
    }
  }, [isTagSearch, filter, resetSelection])

  const result = usePhotoCollection(filter, { enabled: enabled && !isTagSearch })

  // SEC-H3: 后端拒绝会话令牌时重新锁定私密相册
  useEffect(() => {
    if (result.error && isIpcError(result.error) && result.error.code === 'TOKEN_REQUIRED') {
      onTokenExpired()
    }
  }, [result.error, onTokenExpired])

  return {
    isLoading: result.isInitialLoading,
    isFetchingMore: result.isFetchingMore,
    hasMore: result.hasMore,
    totalCount: result.totalCount,
    loadMore: result.loadMore,
    refresh: result.refresh,
    error: result.error,
    viewKey: result.viewKey,
    isSynced: result.isSynced,
  }
}
