/**
 * @file src/__tests__/features/library/usePhotoContextMenu.test.tsx
 * @description 右键菜单向未解锁的私密相册添加照片时，必须直接打开密码对话框。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, renderHook } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import type { ReactNode } from 'react'

const mocks = vi.hoisted(() => ({
  addPhotos: vi.fn(),
}))

vi.mock('@/services/tauriIpc', () => ({
  api: {
    albums: {
      addPhotos: mocks.addPhotos,
    },
  },
}))

import { usePhotoContextMenu } from '@/features/library/grid/usePhotoContextMenu'
import { usePrivateAlbumAddStore } from '@/stores/privateAlbumAddStore'
import { usePrivateSessionStore } from '@/stores/privateSessionStore'
import { useSelectionStore } from '@/stores/selectionStore'
import type { ContextMenuItem } from '@/stores/uiStore'
import type { AlbumSummary } from '@/types/album'
import type { PhotoThumb } from '@/types/photo'

const photo: PhotoThumb = {
  id: 'photo-1',
  fileName: 'photo-1.jpg',
  width: 100,
  height: 100,
  orientation: 1,
  createdAt: '2024-01-01T00:00:00Z',
  isFavorite: false,
  isDeleted: false,
  thumbnailS: null,
  thumbnailM: null,
  format: 'jpeg',
  folderPath: 'C:/photos',
}

const privateAlbum: AlbumSummary = {
  id: 'album-private',
  name: '私密相册',
  coverThumbnail: null,
  photoCount: 1,
  updatedAt: '2024-01-01T00:00:00Z',
  isPrivate: true,
  hasPassword: true,
}

beforeEach(() => {
  mocks.addPhotos.mockReset()
  usePrivateAlbumAddStore.setState({ request: null })
  usePrivateSessionStore.setState({ albumId: null, token: null })
  useSelectionStore.setState({
    selectedIds: new Set([photo.id]),
    lastClickedId: photo.id,
    focusedId: photo.id,
  })
})

afterEach(() => {
  cleanup()
  usePrivateAlbumAddStore.setState({ request: null })
})

describe('usePhotoContextMenu', () => {
  it('私密相册未解锁时打开密码对话框而不是提示去批量栏', async () => {
    const queryClient = new QueryClient({
      defaultOptions: { queries: { retry: false } },
    })
    queryClient.setQueryData(['albums-all'], [privateAlbum])

    const openCtxMenu = vi.fn()
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={queryClient}>{children}</QueryClientProvider>
    )

    const { result } = renderHook(
      () =>
        usePhotoContextMenu({
          photo,
          allIds: [photo.id],
          albumId: null,
          isPrivateAlbum: false,
          removeFromAlbum: vi.fn(),
          openTagEditor: vi.fn(),
          openPreview: vi.fn(),
          openCtxMenu,
          queryClient,
          cancelLongPress: vi.fn(),
          endDragSelect: vi.fn(),
          elementRef: { current: null },
        }),
      { wrapper },
    )

    await act(async () => {
      await result.current({
        clientX: 10,
        clientY: 20,
        preventDefault: vi.fn(),
        stopPropagation: vi.fn(),
      } as unknown as React.MouseEvent)
    })

    expect(openCtxMenu).toHaveBeenCalledTimes(1)
    const items = openCtxMenu.mock.calls[0][2] as ContextMenuItem[]
    const addItem = items.find((item) => item.id === 'add-to-album')
    expect(addItem?.children).toBeDefined()

    const albumItem = addItem?.children?.find(
      (item) => item.id === `add-${privateAlbum.id}`,
    )
    expect(albumItem).toBeDefined()

    act(() => {
      albumItem?.onClick?.()
    })

    expect(usePrivateAlbumAddStore.getState().request).toEqual({
      albumId: privateAlbum.id,
      albumName: privateAlbum.name,
      photoIds: [photo.id],
    })
    expect(mocks.addPhotos).not.toHaveBeenCalled()
  })
})
