/**
 * @file src/features/library/grid/VirtualPhotoGrid.tsx
 * @description V2 虚拟化固定网格 — 使用轻量布局索引 + 二分查找
 *
 * 核心改进（vs 旧 VirtualGrid）：
 *   - 不再创建全量 rows 对象（100K 照片 → 0 个对象）
 *   - 使用 FixedGridIndex 轻量索引 + 二分查找定位可见行
 *   - 仅创建 visible row 对象（通常 < 20 个）
 *   - 单元格直接订阅自身实体（O(1)），不再从整表数组查找
 *
 * 视觉输出与旧版 VirtualGrid 一致（行高、间距、分组标题、三态互斥），
 * 并保留 E2E 依赖的 data-testid / data-grid-state 观测点。
 */

import { useCallback, memo } from 'react'
import { useVirtualCollection } from '../hooks/useVirtualCollection'
import { usePhotoEntity } from '../hooks/usePhotoEntity'
import { useScrollVelocity } from '@/hooks/useScrollVelocity'
import { usePreloadThumbnails, useThumbnailPriority } from '@/hooks/useThumbnail'
import { useLayoutStore, selectGridConfig } from '@/stores/layoutStore'
import { useUiStore, selectPreloadThumbnails } from '@/stores/uiStore'
import type { PhotoCollection } from '@/stores/collectionStore'
import type { VisibleGridRow } from '../layout/types'
import { DateGroup } from '@/components/grid/DateGroup'
import { GridItem } from '@/components/grid/GridItem'
import { GridSkeleton } from '@/components/grid/GridSkeleton'
import { GridEmptyState } from '@/components/grid/GridEmptyState'
import { GridErrorState } from '@/components/grid/GridErrorState'
import { resolveGridState, type ViewContentHint } from './gridState'

// ─────────────────────────────────────────────────────────
//  EntityCell — 单实体订阅，实体变化只重渲染自身
// ─────────────────────────────────────────────────────────

interface EntityCellProps {
  id: string
  size: number
  allIds: string[]
}

const EntityCell = memo(function EntityCell({ id, size, allIds }: EntityCellProps) {
  const photo = usePhotoEntity(id)

  if (!photo) {
    // 实体暂时缺失（删除事件先于集合更新）时保留占位，避免行内格子移位
    return <div style={{ width: size, height: size, flexShrink: 0 }} />
  }

  return <GridItem photo={photo} size={size} allIds={allIds} />
})

// ─────────────────────────────────────────────────────────
//  RowRenderer — 渲染单行
// ─────────────────────────────────────────────────────────

interface RowRendererProps {
  row: VisibleGridRow
  columns: number
  itemSize: number
  gap: number
  orderedIds: string[]
  allIds: string[]
}

const RowRenderer = memo(function RowRenderer({
  row,
  columns,
  itemSize,
  gap,
  orderedIds,
  allIds,
}: RowRendererProps) {
  if (row.isHeader) {
    const groupPhotoIds = orderedIds.slice(row.photoStart, row.photoEnd)
    return (
      <DateGroup
        label={row.sectionLabel ?? ''}
        count={groupPhotoIds.length}
        photoIds={groupPhotoIds}
      />
    )
  }

  const ids: string[] = []
  for (let i = row.photoStart; i < row.photoEnd; i++) {
    const id = orderedIds[i]
    if (id) ids.push(id)
  }

  return (
    <div style={{ display: 'flex', gap }}>
      {ids.map((id) => (
        <EntityCell key={id} id={id} size={itemSize} allIds={allIds} />
      ))}
      {ids.length < columns &&
        Array.from({ length: columns - ids.length }).map((_, i) => (
          <div key={`pad-${i}`} style={{ width: itemSize, height: itemSize, flexShrink: 0 }} />
        ))}
    </div>
  )
})

// ─────────────────────────────────────────────────────────
//  VirtualPhotoGrid — 主组件
// ─────────────────────────────────────────────────────────

interface VirtualPhotoGridProps {
  collection: PhotoCollection | null
  isLoading?: boolean
  /** 内容是否已对应当前视图（false 时不得渲染集合中的旧照片） */
  isSynced?: boolean
  /** 视图键：变化时滚动回顶部（切换视图从第一张照片开始） */
  viewKey?: string
  onLoadMore?: () => void
  hasMore?: boolean
  /** 视图元数据提供的空/非空提示（避免空视图闪骨架屏） */
  contentHint?: ViewContentHint
  /** 查询错误；有错误且无内容时显示错误态而不是空态/骨架屏 */
  error?: Error | null
  /** 错误态的重试回调 */
  onRetry?: () => void
}

export const VirtualPhotoGrid = memo(function VirtualPhotoGrid({
  collection,
  isLoading = false,
  isSynced = true,
  viewKey,
  onLoadMore,
  hasMore = false,
  contentHint = 'unknown',
  error = null,
  onRetry,
}: VirtualPhotoGridProps) {
  const config = useLayoutStore(selectGridConfig)
  const preloadThumbnails = useUiStore(selectPreloadThumbnails)
  const { isFast, onScroll: onScrollVelocity } = useScrollVelocity()

  const {
    containerRef,
    totalHeight,
    offsetTop,
    offsetBottom,
    visibleRows,
    visiblePhotoIds,
    centerPhotoId,
    allPhotoIds,
  } = useVirtualCollection({
    collection,
    config: config
      ? { columns: config.columns, itemSize: config.itemSize, gap: config.gap }
      : null,
    resetKey: viewKey,
  })

  usePreloadThumbnails(visiblePhotoIds, 's', isFast, preloadThumbnails)
  useThumbnailPriority(centerPhotoId, 's', !isFast)

  // ── 滚动触底加载更多 ──
  const handleScroll = useCallback(
    (e: React.UIEvent<HTMLDivElement>) => {
      onScrollVelocity(e)
      if (!onLoadMore || !hasMore) return
      const { scrollTop, scrollHeight, clientHeight } = e.currentTarget
      if (scrollTop + clientHeight >= scrollHeight * 0.85) {
        onLoadMore()
      }
    },
    [onScrollVelocity, onLoadMore, hasMore],
  )

  // ── 内容 / 骨架屏 / 空态 / 等待（四态互斥）──
  if (!config) return null
  const { columns, itemSize, gap } = config
  const orderedIds = collection?.orderedIds ?? []
  const state = resolveGridState({
    synced:      isSynced,
    loading:     isLoading,
    itemCount:   orderedIds.length,
    contentHint,
    error:       error != null,
  })
  const hasContent   = state === 'content'
  const showSkeleton = state === 'skeleton'
  const showEmpty    = state === 'empty'
  const showError    = state === 'error'

  return (
    <div
      ref={containerRef}
      onScroll={handleScroll}
      data-testid="photo-grid"
      // 三态标记：E2E 逐帧断言「不出现空白网格 / 空态闪烁」的观测点
      data-grid-state={state}
      style={{
        height: '100%',
        overflowY: 'auto',
        overflowX: 'hidden',
        position: 'relative',
        backgroundColor: 'var(--la-bg-app)',
      }}
    >
      {/* 加载骨架屏 */}
      {showSkeleton && <GridSkeleton columns={columns} itemSize={itemSize} gap={gap} />}

      {/* 空态 */}
      {showEmpty && <GridEmptyState />}

      {/* 错误态（可重试） */}
      {showError && <GridErrorState detail={error?.message} onRetry={onRetry} />}

      {/* 虚拟化内容区 */}
      {hasContent && (
        <div style={{ height: totalHeight, position: 'relative' }}>
          {/* 上方占位 */}
          <div style={{ height: offsetTop }} />

          {/* 可见行 */}
          <div style={{ padding: `0 ${gap}px` }}>
            {visibleRows.map((row) => (
              <div
                key={row.rowIndex}
                style={{
                  height: row.height,
                  marginBottom: row.isHeader ? 0 : gap,
                }}
              >
                <RowRenderer
                  row={row}
                  columns={columns}
                  itemSize={itemSize}
                  gap={gap}
                  orderedIds={orderedIds}
                  allIds={allPhotoIds}
                />
              </div>
            ))}
          </div>

          {/* 下方占位 */}
          <div style={{ height: offsetBottom }} />
        </div>
      )}
    </div>
  )
})
