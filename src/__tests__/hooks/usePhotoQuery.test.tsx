/**
 * @file src/__tests__/hooks/usePhotoQuery.test.tsx
 * @description 搜索范围 → PhotoFilter 的映射回归。
 *
 * 搜索框的「全部 / 文件信息 / 图片文字」只改变 filter 的字段组合：
 *   - 图片文字：清空 text，只带 ocrText（不按文件名匹配）
 *   - 文件信息：保持 viewStateToFilter 的 text，不带 ocrText
 *   - 全部：text 与 ocrText 同时携带，后端按 OR 组合
 * 这里直接断言交给 usePhotoCollection 的 filter，避免只测 UI 文案。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, renderHook } from '@testing-library/react'
import type { PhotoFilter } from '@/types/ipc'

const captured: { filter: PhotoFilter | null } = { filter: null }

vi.mock('@/features/library/hooks/usePhotoCollection', () => ({
  usePhotoCollection: (filter: PhotoFilter) => {
    captured.filter = filter
    return {
      collection: null,
      isInitialLoading: false,
      isFetchingMore: false,
      hasMore: false,
      error: null,
      isSynced: true,
      viewKey: 'test',
      totalCount: 0,
      loadMore: () => {},
      refresh: () => {},
    }
  },
}))

import { usePhotoQuery } from '@/hooks/usePhotoQuery'
import { useUiStore } from '@/stores/uiStore'
import { useLayoutStore } from '@/stores/layoutStore'
import type { SearchScope } from '@/types/ipc'

function run(query: string, scope: SearchScope): PhotoFilter {
  useUiStore.setState({ currentView: { type: 'search', query }, searchScope: scope })
  renderHook(() => usePhotoQuery())
  const filter = captured.filter
  if (!filter) throw new Error('usePhotoCollection was not called')
  return filter
}

beforeEach(() => {
  captured.filter = null
  useLayoutStore.setState({ sortBy: 'created_at', sortAsc: false })
})

afterEach(() => {
  cleanup()
})

describe('usePhotoQuery search scope', () => {
  it('图片文字范围只带 ocrText，不按文件名匹配', () => {
    const filter = run('发票', 'image_text')
    expect(filter.ocrText).toBe('发票')
    expect(filter.text).toBeUndefined()
    expect(filter.isDeleted).toBe(false)
  })

  it('文件信息范围只带 text，不触发 OCR 检索', () => {
    const filter = run('发票', 'file')
    expect(filter.text).toBe('发票')
    expect(filter.ocrText).toBeUndefined()
  })

  it('全部范围同时携带 text 与 ocrText（后端按 OR 组合）', () => {
    const filter = run('发票', 'all')
    expect(filter.text).toBe('发票')
    expect(filter.ocrText).toBe('发票')
  })

  it('非搜索视图不受搜索范围影响', () => {
    useUiStore.setState({ currentView: { type: 'all_photos' }, searchScope: 'image_text' })
    renderHook(() => usePhotoQuery())
    const filter = captured.filter
    expect(filter?.ocrText).toBeUndefined()
    expect(filter?.text).toBeUndefined()
  })
})
