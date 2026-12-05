/**
 * @file src/features/library/grid/usePhotoContextMenu.ts
 * @description 网格格子的右键菜单：单张/多选、相册、标签、收藏、删除。
 */

import { useCallback } from 'react'
import type { QueryClient } from '@tanstack/react-query'
import { api } from '@/services/tauriIpc'
import { toast } from '@/stores/uiStore'
import type { ContextMenuItem } from '@/stores/uiStore'
import { patchPhotoInStores } from '@/data/photos/photoMutations'
import { useSelectionStore } from '@/stores/selectionStore'
import { usePrivateSessionStore } from '@/stores/privateSessionStore'
import { usePrivateAlbumAddStore } from '@/stores/privateAlbumAddStore'
import type { PhotoThumb } from '@/types/photo'
import type { AlbumSummary } from '@/types/album'

interface UsePhotoContextMenuOptions {
  photo: PhotoThumb | null
  allIds: string[]
  albumId: string | null
  isPrivateAlbum: boolean
  removeFromAlbum: (ids: string[]) => void
  openTagEditor: (photoId: string) => void
  openPreview: (photoId: string, orderedIds: string[], rect?: DOMRect) => void
  openCtxMenu: (x: number, y: number, items: ContextMenuItem[], photoId?: string) => void
  queryClient: QueryClient
  cancelLongPress: () => void
  endDragSelect: () => void
  elementRef: React.RefObject<HTMLDivElement | null>
}

export function usePhotoContextMenu({
  photo,
  allIds,
  albumId,
  isPrivateAlbum,
  removeFromAlbum,
  openTagEditor,
  openPreview,
  openCtxMenu,
  queryClient,
  cancelLongPress,
  endDragSelect,
  elementRef,
}: UsePhotoContextMenuOptions) {
  return useCallback(
    async (e: React.MouseEvent) => {
      if (!photo) return
      e.preventDefault()
      e.stopPropagation()
      cancelLongPress()
      endDragSelect()

      const selStore = useSelectionStore.getState()
      const isMultiSelect =
        selStore.selectedIds.size > 1 && selStore.selectedIds.has(photo.id)
      if (!selStore.selectedIds.has(photo.id)) {
        useSelectionStore.getState().select(photo.id)
      }

      const selectedIds = isMultiSelect ? [...selStore.selectedIds] : [photo.id]

      // 使用 listAll 获取含私密相册的完整列表（v3）
      let albums: AlbumSummary[] = []
      try {
        albums = await queryClient.ensureQueryData<AlbumSummary[]>({
          queryKey: ['albums-all'],
          queryFn: api.albums.listAll,
          staleTime: 5 * 60 * 1000,
        })
      } catch {
        /* 获取失败不阻断菜单 */
      }

      const albumSubmenu = albums.map((album) => ({
        id: `add-${album.id}`,
        label: album.name,
        icon: (album.isPrivate ? 'lock' : 'book') as 'lock' | 'book',
        onClick: () => {
          // 未解锁（或会话属于另一个相册）时，直接弹出密码框；
          // token 失效后同样回到密码框，而不是让用户转到批量操作栏。
          const session = usePrivateSessionStore.getState()
          if (album.isPrivate && session.albumId !== album.id) {
            usePrivateAlbumAddStore.getState().open({
              albumId: album.id,
              albumName: album.name,
              photoIds: selectedIds,
            })
            return
          }
          api.albums
            .addPhotos(album.id, selectedIds)
            .then(() => {
              toast.success(
                album.isPrivate
                  ? `已添加到私密相册「${album.name}」`
                  : `已添加到「${album.name}」`,
              )
              queryClient.invalidateQueries({ queryKey: ['photos'] })
              queryClient.invalidateQueries({ queryKey: ['album', album.id] })
              queryClient.invalidateQueries({ queryKey: ['albums'] })
              queryClient.invalidateQueries({ queryKey: ['albums-all'] })
              queryClient.invalidateQueries({ queryKey: ['stats'] })
              if (album.isPrivate) {
                queryClient.resetQueries({ queryKey: ['photos'] })
              }
            })
            .catch(() => {
              if (album.isPrivate) {
                usePrivateAlbumAddStore.getState().open({
                  albumId: album.id,
                  albumName: album.name,
                  photoIds: selectedIds,
                })
              } else {
                toast.error('添加失败')
              }
            })
        },
      }))

      const items: ContextMenuItem[] = isMultiSelect
        ? [
            ...(!isPrivateAlbum
              ? [{
                  id: 'add-to-album',
                  label: `添加 ${selectedIds.length} 张到相册`,
                  icon: 'book' as const,
                  children:
                    albumSubmenu.length > 0
                      ? albumSubmenu
                      : [{ id: 'no-album', label: '暂无相册', disabled: true, icon: 'book' as const }],
                }]
              : []),
            ...(albumId
              ? [{
                  id: 'remove-from-album',
                  label: isPrivateAlbum
                    ? `移出私密相册 ${selectedIds.length} 张`
                    : `从相册移除 ${selectedIds.length} 张`,
                  icon: isPrivateAlbum ? ('lock' as const) : ('x' as const),
                  danger: true,
                  onClick: () => removeFromAlbum(selectedIds),
                }]
              : []),
            { id: 'sep1', label: '', separator: true },
            ...(!isPrivateAlbum
              ? [{
                  id: 'favorite',
                  label: '批量收藏',
                  icon: 'heart' as const,
                  onClick: () => {
                    selectedIds.forEach((id) =>
                      patchPhotoInStores(id, { isFavorite: true }),
                    )
                    Promise.all(selectedIds.map((id) => api.photos.setFavorite(id, true)))
                      .then(() => {
                        queryClient.resetQueries({ queryKey: ['photos'] })
                        queryClient.invalidateQueries({ queryKey: ['stats'] })
                      })
                      .catch(() => {
                        selectedIds.forEach((id) =>
                          patchPhotoInStores(id, { isFavorite: false }),
                        )
                        toast.error('操作失败')
                      })
                  },
                }]
              : []),
            { id: 'sep2', label: '', separator: true },
            {
              id: 'delete',
              label: `删除 ${selectedIds.length} 张`,
              icon: 'trash' as const,
              danger: true,
              onClick: () =>
                document.dispatchEvent(
                  new CustomEvent('grid:delete-selected', { detail: { ids: selectedIds } }),
                ),
            },
          ]
        : [
            {
              id: 'open',
              label: '在大图中查看',
              icon: 'eye' as const,
              onClick: () =>
                openPreview(photo.id, allIds, elementRef.current?.getBoundingClientRect()),
            },
            {
              id: 'reveal',
              label: '在资源管理器中显示',
              icon: 'folder-open' as const,
              onClick: () => {
                api.photos.reveal(photo.id).catch(() => {
                  /* 错误提示由 ipc 层负责 */
                })
              },
            },
            ...(!isPrivateAlbum
              ? [{
                  id: 'add-to-album',
                  label: '添加到相册',
                  icon: 'book' as const,
                  children:
                    albumSubmenu.length > 0
                      ? albumSubmenu
                      : [{
                          id: 'no-album',
                          label: '暂无相册（新建后可用）',
                          disabled: true,
                          icon: 'book' as const,
                        }],
                }]
              : []),
            ...(albumId
              ? [{
                  id: 'remove-from-album',
                  label: isPrivateAlbum ? '移出私密相册' : '从相册移除',
                  icon: isPrivateAlbum ? ('lock' as const) : ('x' as const),
                  danger: true,
                  onClick: () => removeFromAlbum([photo.id]),
                }]
              : []),
            ...(!isPrivateAlbum
              ? [{
                  id: 'manage-tags',
                  label: '管理标签',
                  icon: 'tag' as const,
                  onClick: () => openTagEditor(photo.id),
                }]
              : []),
            { id: 'sep1', label: '', separator: true },
            ...(!isPrivateAlbum
              ? [{
                  id: 'favorite',
                  label: photo.isFavorite ? '取消收藏' : '收藏',
                  icon: (photo.isFavorite ? 'heart-fill' : 'heart') as
                    | 'heart-fill'
                    | 'heart',
                  onClick: () => {
                    const newFav = !photo.isFavorite
                    patchPhotoInStores(photo.id, { isFavorite: newFav })
                    api.photos
                      .setFavorite(photo.id, newFav)
                      .then(() => {
                        queryClient.resetQueries({ queryKey: ['photos'] })
                        queryClient.invalidateQueries({ queryKey: ['stats'] })
                      })
                      .catch(() => {
                        patchPhotoInStores(photo.id, { isFavorite: photo.isFavorite })
                        toast.error('操作失败')
                      })
                  },
                }]
              : []),
            { id: 'sep2', label: '', separator: true },
            {
              id: 'delete',
              label: '删除',
              icon: 'trash' as const,
              danger: true,
              onClick: () =>
                document.dispatchEvent(
                  new CustomEvent('grid:delete-selected', { detail: { ids: [photo.id] } }),
                ),
            },
          ]

      openCtxMenu(e.clientX, e.clientY, items, photo.id)
    },
    [
      photo,
      allIds,
      albumId,
      isPrivateAlbum,
      removeFromAlbum,
      openTagEditor,
      openPreview,
      openCtxMenu,
      queryClient,
      cancelLongPress,
      endDragSelect,
      elementRef,
    ],
  )
}
