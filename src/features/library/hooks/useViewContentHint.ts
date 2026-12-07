/**
 * @file src/features/library/hooks/useViewContentHint.ts
 * @description 在照片查询返回前判断「当前视图是否确定为空」
 *
 * 目的：
 *   空视图不应该播放骨架屏动画。侧边栏/状态栏已经持有每个视图的计数
 *   （照片总数、收藏数、相册/文件夹照片数、回收站数量、标签使用次数），
 *   这些元数据通常先于照片分页可用。网格据此在加载阶段区分：
 *     - empty     → 直接显示空态
 *     - nonEmpty  → 允许骨架屏
 *     - unknown   → 静态等待（不播放动画），等查询结果落地
 *
 * 所有查询都复用已有缓存键，不会额外扫描图库；标签、相册、文件夹等
 * 查询只在对应视图下启用。
 */

import { useQuery } from '@tanstack/react-query'
import { api } from '@/services/tauriIpc'
import { useUiStore, selectCurrentView } from '@/stores/uiStore'
import { usePrivateSessionStore } from '@/stores/privateSessionStore'
import type { ViewContentHint } from '../grid/gridState'
import type { LibraryStats, WatchedFolder } from '@/types/album'
import type { LibrarySyncSnapshot, Tag } from '@/types/ipc'

/** null / undefined / NaN 一律视为「计数未知」。 */
function hintFromCount(count: number | null | undefined): ViewContentHint {
  if (count == null || !Number.isFinite(count)) return 'unknown'
  return count === 0 ? 'empty' : 'nonEmpty'
}

function tagNameFromSearch(query: string): string {
  return query.slice(1).trim().toLowerCase()
}

export function useViewContentHint(): ViewContentHint {
  const currentView = useUiStore(selectCurrentView)

  const needsStats =
    currentView.type === 'all_photos' ||
    currentView.type === 'favorites' ||
    currentView.type === 'recently_imported'

  const folderPath = currentView.type === 'folder' ? currentView.folderPath : ''

  // 与 useTagPhotoQuery 的判定保持一致：只有查询串本身以 # 开头才是标签视图。
  const isTagView =
    currentView.type === 'search' &&
    currentView.query.startsWith('#')
  const tagName = isTagView && currentView.type === 'search'
    ? tagNameFromSearch(currentView.query)
    : ''

  const albumId = currentView.type === 'album' ? currentView.albumId : ''
  const albumUnlocked = usePrivateSessionStore(
    (s) => s.albumId === albumId && s.token != null,
  )

  const { data: stats } = useQuery<LibraryStats>({
    queryKey: ['stats'],
    queryFn:  api.search.stats,
    staleTime: 30 * 1000,
    enabled:   needsStats,
  })

  const { data: folders = [] } = useQuery<WatchedFolder[]>({
    queryKey: ['folders'],
    queryFn:  api.folders.list,
    staleTime: 30 * 1000,
    enabled:   Boolean(folderPath),
  })

  const { data: tags = [] } = useQuery<Tag[]>({
    queryKey: ['tags'],
    queryFn:  () => api.tags.list(),
    staleTime: 60 * 1000,
    enabled:   isTagView,
  })

  const { data: syncState } = useQuery<LibrarySyncSnapshot>({
    queryKey: ['library', 'sync-state'],
    queryFn:  api.library.getSyncState,
    staleTime: 30 * 1000,
    enabled:   currentView.type === 'trash',
  })

  // 相册详情由 AlbumViewRouter / AlbumView 负责请求；这里只读取并订阅缓存，
  // 不重复发起查询。
  const { data: album } = useQuery({
    queryKey: ['album', albumId],
    queryFn:  () => api.albums.get(albumId),
    staleTime: Infinity,
    enabled:   false,
  })

  switch (currentView.type) {
    case 'all_photos':
      return hintFromCount(stats?.totalPhotos)

    case 'favorites':
      return hintFromCount(stats?.totalFavorites)

    case 'recently_imported':
      // 无法从总数推断「最近导入」是否为空，但总数为 0 时一定为空。
      return stats?.totalPhotos === 0 ? 'empty' : 'unknown'

    case 'folder': {
      const folder = folders.find((f) => f.path === folderPath)
      return folder ? hintFromCount(folder.photoCount) : 'unknown'
    }

    case 'album': {
      if (!album || !albumId) return 'unknown'
      // 私密相册在未授权时后端会把 photoCount 脱敏为 0，不能据此显示空态。
      if (album.isPrivate && !albumUnlocked) return 'unknown'
      return hintFromCount(album.photoCount)
    }

    case 'search': {
      if (!isTagView) return 'unknown'
      const tag = tags.find((t) => t.name.toLowerCase() === tagName)
      return tag ? hintFromCount(tag.usageCount) : 'unknown'
    }

    case 'trash':
      return hintFromCount(syncState?.deletedCount)

    default:
      return 'unknown'
  }
}
