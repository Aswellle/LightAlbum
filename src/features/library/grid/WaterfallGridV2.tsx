/**
 * @file src/features/library/grid/WaterfallGridV2.tsx
 * @description V2 瀑布流网格 — 使用 typed arrays 布局引擎 + 列内二分查找
 *
 * 核心改进（vs 旧 WaterfallGrid）：
 *   - 布局数据使用 Float32Array（内存减少 ~80%）
 *   - 增量追加 O(N_new × columnCount)，不重算已有布局
 *   - 视口查询使用列内二分查找 O(C log(N/C) + V)
 *   - 单格只订阅自身实体，不再从整表数组查找
 *
 * 视觉与交互与旧版 WaterfallGrid 一致（缩略图淡入抑制、收藏角标、
 * 选中描边、双击开关），并保留 data-testid / data-grid-state 观测点。
 */

import { memo, useCallback, useMemo, useRef } from 'react'
import { motion } from 'framer-motion'
import { useQueryClient } from '@tanstack/react-query'
import { useWaterfallLayout } from '../hooks/useWaterfallLayout'
import { usePhotoEntity } from '../hooks/usePhotoEntity'
import { useScrollVelocity } from '@/hooks/useScrollVelocity'
import {
  useThumbnail,
  usePreloadThumbnails,
  useThumbnailPriority,
} from '@/hooks/useThumbnail'
import { useLayoutStore, selectGridConfig } from '@/stores/layoutStore'
import { useUiStore, selectPreloadThumbnails } from '@/stores/uiStore'
import { usePreviewController } from '@/features/library/preview/PreviewController'
import { useSelectionStore, selectIsSelected, selectIsFocused } from '@/stores/selectionStore'
import { useAlbumContext } from '@/components/album/AlbumView'
import { useTagEditor } from '@/components/common/TagEditor'
import { usePhotoContextMenu } from './usePhotoContextMenu'
import { usePhotoInteraction } from './usePhotoInteraction'
import type { PhotoThumb } from '@/types/photo'
import type { PhotoCollection } from '@/stores/collectionStore'
import type { WaterfallItem } from '../layout/waterfallLayout'
import { Icon } from '@/components/common/Icon'
import { GridSkeleton } from '@/components/grid/GridSkeleton'
import { GridEmptyState } from '@/components/grid/GridEmptyState'
import { GridErrorState } from '@/components/grid/GridErrorState'
import { resolveGridState, type ViewContentHint } from './gridState'

// ─────────────────────────────────────────────────────────
//  单个瀑布流项目
// ─────────────────────────────────────────────────────────

interface WaterfallItemProps {
  item: WaterfallItem
  allIds: string[]
  photoId: string
}

const WaterfallCell = memo(function WaterfallCell({ item, allIds, photoId }: WaterfallItemProps) {
  const { x, y, width, height } = item
  const photo = usePhotoEntity(photoId)
  const { url } = useThumbnail(photoId, 'm', 'normal')

  // 挂载时缩略图已缓存 → 不淡入（避免滚动回收/切换视图时整屏重复淡入）
  const hasThumbAtMount = useRef(url != null).current

  const isSelected = useSelectionStore(selectIsSelected(photoId))
  const isFocused = useSelectionStore(selectIsFocused(photoId))
  const openPreview = usePreviewController((s) => s.open)
  const openOnDoubleClick = useUiStore((s) => s.previewOnDoubleClick)

  // 瀑布流格子也必须支持与固定网格一致的右键菜单、长按和拖拽框选。
  const divRef = useRef<HTMLDivElement>(null)
  const queryClient = useQueryClient()
  const { albumId, isPrivateAlbum, removeFromAlbum } = useAlbumContext()
  const openTagEditor = useTagEditor()
  const openCtxMenu = useUiStore((s) => s.openContextMenu)
  const endDragSelect = useSelectionStore((s) => s.endDragSelect)

  const interaction = usePhotoInteraction({
    photoId,
    allIds,
    elementRef: divRef,
    openOnDoubleClick,
    openPreview,
  })

  const handleContextMenu = usePhotoContextMenu({
    photo: photo as PhotoThumb | null,
    allIds,
    albumId,
    isPrivateAlbum,
    removeFromAlbum,
    openTagEditor,
    openPreview,
    openCtxMenu,
    queryClient,
    cancelLongPress: interaction.cancelLongPress,
    endDragSelect,
    elementRef: divRef,
  })

  return (
    <motion.div
      ref={divRef}
      layoutId={`photo-${photoId}`}
      data-photo-id={photoId}
      // A-02：与固定网格一致的 gridcell 语义
      role="gridcell"
      aria-label={photo?.isFavorite ? `${photo.fileName}（已收藏）` : (photo?.fileName ?? '')}
      aria-selected={isSelected}
      aria-current={isFocused ? 'true' : undefined}
      tabIndex={isFocused ? 0 : -1}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          openPreview(photoId, allIds)
        } else if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
          e.preventDefault()
          const rect = divRef.current?.getBoundingClientRect()
          if (rect) {
            openCtxMenu(rect.left + rect.width / 2, rect.top + rect.height / 2, [], photoId)
          }
        }
      }}
      onClick={interaction.handleClick}
      onPointerDown={interaction.handlePointerDown}
      onPointerMove={interaction.handlePointerMove}
      onPointerUp={interaction.handlePointerUp}
      onPointerEnter={interaction.handlePointerEnter}
      onPointerLeave={interaction.cancelLongPress}
      onPointerCancel={interaction.handlePointerUp}
      onContextMenu={handleContextMenu}
      whileHover={{ scale: 1.02 }}
      transition={{ duration: 0.15 }}
      className="la-grid-item"
      style={{
        position: 'absolute',
        left: x,
        top: y,
        width,
        height,
        borderRadius: 6,
        overflow: 'hidden',
        cursor: 'default',
        outline: isSelected ? '2px solid var(--la-accent)' : 'none',
        outlineOffset: '-2px',
      }}
    >
      {url ? (
        <motion.img
          src={url}
          alt={photo?.fileName ?? ''}
          initial={hasThumbAtMount ? false : { opacity: 0 }}
          animate={{ opacity: 1 }}
          transition={{ duration: 0.2 }}
          style={{
            width: '100%',
            height: '100%',
            objectFit: 'cover',
            display: 'block',
            pointerEvents: 'none',
          }}
          draggable={false}
        />
      ) : (
        <div
          style={{
            width: '100%',
            height: '100%',
            backgroundColor: 'var(--la-bg-overlay)',
            backgroundImage:
              'linear-gradient(90deg, var(--la-bg-overlay) 0%, var(--la-bg-hover) 50%, var(--la-bg-overlay) 100%)',
            backgroundSize: '200% 100%',
            animation: 'la-shimmer 1.5s linear infinite',
          }}
        />
      )}

      {photo?.isFavorite && (
        <div
          style={{
            position: 'absolute',
            top: 6,
            right: 6,
            filter: 'drop-shadow(0 1px 2px rgba(0,0,0,0.5))',
          }}
        >
          <Icon name="heart-fill" size={14} color="var(--la-favorite)" />
        </div>
      )}
    </motion.div>
  )
})

// ─────────────────────────────────────────────────────────
//  WaterfallGridV2 — 主组件
// ─────────────────────────────────────────────────────────

interface WaterfallGridV2Props {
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

export const WaterfallGridV2 = memo(function WaterfallGridV2({
  collection,
  isLoading = false,
  isSynced = true,
  viewKey,
  onLoadMore,
  hasMore = false,
  contentHint = 'unknown',
  error = null,
  onRetry,
}: WaterfallGridV2Props) {
  const gridConfig = useLayoutStore(selectGridConfig)
  const preloadThumbnails = useUiStore(selectPreloadThumbnails)
  const { isFast, onScroll: onScrollVelocity } = useScrollVelocity()

  const config = useMemo(() => {
    if (!gridConfig) return null
    return {
      columnCount: gridConfig.columns,
      columnWidth: gridConfig.itemSize,
      gap: gridConfig.gap,
    }
  }, [gridConfig])

  const {
    containerRef,
    totalHeight,
    visibleItems,
    visiblePhotoIds,
    centerPhotoId,
    allPhotoIds,
  } = useWaterfallLayout({
    collection,
    config,
    resetKey: viewKey,
  })

  // 可见项（含 overscan）以 low 预取；快速滚动时跳过，中心项停止滚动后提升到 high
  usePreloadThumbnails(visiblePhotoIds, 'm', isFast, preloadThumbnails)
  useThumbnailPriority(centerPhotoId, 'm', !isFast)

  // ── 滚动：速度上报 + 触底加载更多 ──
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

  if (!config) return null

  // ── 四态互斥（与固定网格一致）──
  const { columnCount, columnWidth, gap } = config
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
      // A-02：容器声明为网格。虚拟滚动只渲染视口内的格子，因此无障碍树
      // 里始终只有当前可见的一小部分，不会把十万张照片全部塞进去。
      role="grid"
      aria-label="照片网格"
      aria-rowcount={allPhotoIds.length}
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
      {/* 加载骨架屏（与固定网格共用，避免首屏/切换时出现空白内容区） */}
      {showSkeleton && (
        <GridSkeleton columns={columnCount} itemSize={columnWidth} gap={gap} />
      )}

      {/* 空态 */}
      {showEmpty && <GridEmptyState />}

      {/* 错误态（可重试） */}
      {showError && <GridErrorState detail={error?.message} onRetry={onRetry} />}

      {/* 内容 */}
      {hasContent && (
        <div style={{ height: totalHeight, position: 'relative' }}>
          {visibleItems.map((item) => (
            <WaterfallCell
              key={item.photoId}
              item={item}
              allIds={allPhotoIds}
              photoId={item.photoId}
            />
          ))}
        </div>
      )}
    </div>
  )
})
