/**
 * @file src/components/grid/GridItem.tsx
 * @description 网格格子 — 组合媒体层、叠加层与交互控制器。
 *
 * 交互（长按、拖拽框选、单击/双击、预览）由
 * `features/library/grid/usePhotoInteraction` 负责；右键菜单由
 * `usePhotoContextMenu` 负责。本组件只负责订阅实体/选择状态并组合视觉。
 */

import { memo, useRef } from 'react'
import { AnimatePresence } from 'framer-motion'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useThumbnail } from '@/hooks/useThumbnail'
import {
  useSelectionStore,
  selectIsSelected,
  selectIsFocused,
  selectIsSelectionMode,
  selectIsDragSelecting,
} from '@/stores/selectionStore'
import { useUiStore } from '@/stores/uiStore'
import { usePreviewController } from '@/features/library/preview/PreviewController'
import { usePhotoInteraction } from '@/features/library/grid/usePhotoInteraction'
import { usePhotoContextMenu } from '@/features/library/grid/usePhotoContextMenu'
import {
  GridThumb,
  SkeletonCell,
  FailedCell,
} from '@/features/library/grid/PhotoGridMedia'
import {
  CheckboxOverlay,
  SelectionBadge,
  FavoriteBadge,
  TagDots,
} from '@/features/library/grid/PhotoGridOverlay'
import { useAlbumContext } from '@/components/album/AlbumView'
import { useTagEditor } from '@/components/common/TagEditor'
import { api } from '@/services/tauriIpc'
import type { PhotoThumb } from '@/types/photo'
import type { Tag } from '@/types/ipc'

interface GridItemProps {
  photo: PhotoThumb
  size: number
  allIds: string[]
}

export const GridItem = memo(function GridItem({ photo, size, allIds }: GridItemProps) {
  const divRef = useRef<HTMLDivElement>(null)
  const queryClient = useQueryClient()

  const isSelected = useSelectionStore(selectIsSelected(photo.id))
  const isFocused = useSelectionStore(selectIsFocused(photo.id))
  const isSelectionMode = useSelectionStore(selectIsSelectionMode)
  const isDragSelecting = useSelectionStore(selectIsDragSelecting)
  const endDragSelect = useSelectionStore((s) => s.endDragSelect)

  const openPreview = usePreviewController((s) => s.open)
  const openOnDoubleClick = useUiStore((s) => s.previewOnDoubleClick)
  const openCtxMenu = useUiStore((s) => s.openContextMenu)

  const { albumId, isPrivateAlbum, removeFromAlbum } = useAlbumContext()
  const openTagEditor = useTagEditor()

  const { url: thumbUrl, isFailed: thumbFailed } = useThumbnail(photo.id, 's', 'normal')

  // 挂载时缩略图缓存已命中 → 直接显示，不做淡入。
  const hasThumbAtMount = useRef(thumbUrl != null).current

  // 标签角标
  const { data: photoTags = [] } = useQuery<Tag[]>({
    queryKey: ['photo-tags', photo.id],
    queryFn: () => api.tags.getForPhoto(photo.id),
    staleTime: 60_000,
    enabled: true,
  })

  const interaction = usePhotoInteraction({
    photoId: photo.id,
    allIds,
    elementRef: divRef,
    openOnDoubleClick,
    openPreview,
  })

  const handleContextMenu = usePhotoContextMenu({
    photo,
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

  const borderRadius = size < 130 ? 0 : 4

  // A-02：每个格子是一个可聚焦的 gridcell。
  //   - role/tabIndex 让它进入无障碍树并可用 Tab/方向键到达；
  //   - aria-label 用文件名，读屏用户听到的是「IMG_0001.jpg」而不是空白；
  //   - aria-selected / aria-current 表达选中与键盘焦点；
  //   - 键盘 Enter/Space 打开预览，Shift+F10 打开右键菜单（A-03）。
  // 虚拟滚动下只有视口内的格子存在，因此无障碍树不会塞进十万个节点。
  const label = photo.isFavorite
    ? `${photo.fileName}（已收藏）`
    : photo.fileName

  return (
    <div
      ref={divRef}
      data-photo-id={photo.id}
      className="la-grid-item"
      role="gridcell"
      tabIndex={isFocused ? 0 : -1}
      aria-label={label}
      aria-selected={isSelected}
      aria-current={isFocused ? 'true' : undefined}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault()
          openPreview(photo.id, allIds)
        } else if (e.key === 'ContextMenu' || (e.shiftKey && e.key === 'F10')) {
          // A-03：键盘打开上下文菜单，定位到格子中心
          e.preventDefault()
          const rect = divRef.current?.getBoundingClientRect()
          if (rect) {
            openCtxMenu(rect.left + rect.width / 2, rect.top + rect.height / 2, [], photo.id)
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
      style={{
        width: size,
        height: size,
        position: 'relative',
        overflow: 'hidden',
        borderRadius,
        flexShrink: 0,
        cursor: 'default',
        outline: isSelected
          ? '2px solid var(--la-accent)'
          : isFocused
            ? '2px solid var(--la-accent-subtle)'
            : 'none',
        outlineOffset: '-2px',
        opacity: isSelectionMode && !isSelected ? 0.82 : 1,
        transition: 'opacity 150ms ease',
        userSelect: isDragSelecting ? 'none' : undefined,
      }}
    >
      {thumbUrl ? (
        <GridThumb url={thumbUrl} fileName={photo.fileName} hasThumbAtMount={hasThumbAtMount} />
      ) : thumbFailed ? (
        <FailedCell size={size} fileName={photo.fileName} />
      ) : (
        <SkeletonCell size={size} />
      )}

      <AnimatePresence>
        {isSelectionMode && <CheckboxOverlay key="checkbox" isSelected={isSelected} />}
      </AnimatePresence>

      {!isSelectionMode && isSelected && <SelectionBadge />}

      {photo.isFavorite && <FavoriteBadge />}

      {photoTags.length > 0 && !isSelectionMode && <TagDots tags={photoTags} />}

      <div className="la-grid-item-overlay" />
    </div>
  )
})
