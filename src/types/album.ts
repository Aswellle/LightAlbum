/**
 * @file src/types/album.ts
 * @description 相册相关类型定义（v2 — 私密相册字段）
 *
 * v2 新增：
 *   Album / AlbumSummary 新增 isPrivate: boolean, hasPassword: boolean
 */

export interface Album {
  id: string
  name: string
  description: string | null
  coverPhotoId: string | null
  /**
   * S-01：后端签发的 `la-photo://` 资源能力 URL（不是磁盘路径）。
   * 可直接放进 `<img src>`，不要再用 `convertFileSrc` 转换。
   */
  coverThumbnail: string | null
  createdAt: string
  updatedAt: string
  sortOrder: number
  photoCount: number
  /** v2 新增：是否为私密相册 */
  isPrivate: boolean
  /** v2 新增：是否设置了密码 */
  hasPassword: boolean
}

export interface AlbumSummary {
  id: string
  name: string
  /** S-01：已签发的 `la-photo://` 能力 URL，可直接用于 `<img src>`。 */
  coverThumbnail: string | null
  /** S-01：封面照片 ID（私密相册在锁定时为 null）。 */
  coverPhotoId?: string | null
  photoCount: number
  updatedAt: string
  /** v2 新增 */
  isPrivate: boolean
  hasPassword: boolean
}

export interface AlbumPhoto {
  albumId: string
  photoId: string
  addedAt: string
  sortOrder: number
}

export interface CreateAlbumParams {
  name: string
  description?: string
}

export interface UpdateAlbumParams {
  name?: string
  description?: string
  coverPhotoId?: string | null
  sortOrder?: number
}

export interface WatchedFolder {
  path: string
  addedAt: string
  lastScanAt: string | null
  photoCount: number
}

export const TAG_PRESET_COLORS = [
  '#007AFF', '#34C759', '#FF9500', '#FF3B30',
  '#AF52DE', '#FF2D55', '#5AC8FA', '#FFCC00',
] as const

export type TagColor = typeof TAG_PRESET_COLORS[number] | string
export type TagSource = 'manual' | 'auto_ai' | 'auto_exif'

export interface Tag {
  id: string; name: string; color: TagColor; createdAt: string
  sortOrder: number; usageCount: number
}

export interface PhotoTag {
  photoId: string; tagId: string; taggedAt: string; source: TagSource
}

export interface LibraryStats {
  totalPhotos: number; totalFavorites: number; totalAlbums: number
  totalSizeBytes: number
  /** 与 Rust `Vec<FormatCount>` 对齐（数组，不是映射） */
  formatDistribution: Array<{ format: string; count: number }>
  /** 与 Rust `Vec<CameraCount>` 对齐（数组，不是映射） */
  cameraDistribution: Array<{ camera: string; count: number }>
  dateRange: { earliest: string | null; latest: string | null }
  monthlyCounts: Array<{ month: string; count: number }>
}
