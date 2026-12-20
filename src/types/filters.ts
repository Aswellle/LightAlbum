/**
 * @file src/types/filters.ts
 * @description Photo query/filter types, settings, and tag types.
 */

export type PhotoSortField = 'created_at' | 'imported_at' | 'file_name' | 'file_size'

export interface PhotoFilter {
  favoritesOnly?: boolean
  folderPath?: string
  albumId?: string
  format?: string
  /** 文件名/相机/标签文本搜索 */
  text?: string
  /** 图片文字检索（OCR）；与 text 互斥使用 */
  ocrText?: string
  dateFrom?: string
  dateTo?: string
  hasGps?: boolean
  isDeleted?: boolean
  sortBy?: PhotoSortField
  sortAsc?: boolean
}

export interface SearchQuery {
  text?: string
  dateFrom?: string
  dateTo?: string
  cameraMake?: string
  cameraModel?: string
  hasGps?: boolean
  format?: string
  rating?: number
  limit?: number
  cursor?: string
  /** Phase-B（M-12）：按标签 ID 过滤（AND 语义，全部匹配）*/
  tagIds?: string[]

  /**
   * SEC-H3: HMAC session token — required when `albumId` refers to a private album.
   * Issued by `album_verify_password` on success; must be forwarded on every
   * `photos_list` call for that album. Backend rejects missing/expired tokens with
   * `TOKEN_REQUIRED`.
   */
  sessionToken?: string
}

export type ThumbSize = 's' | 'm' | 'l' | 'xl'

export interface PhotoUpdateParams {
  isFavorite?: boolean
  rating?: number
}

export type AppTheme = 'light' | 'dark' | 'system'
export type GridDensityLevel = 1 | 2 | 3 | 4

export interface AppSettings {
  theme: AppTheme
  gridDensity: GridDensityLevel
  sortBy: PhotoSortField
  sortAsc: boolean
  sidebarWidth: number
  autoHidePreviewUi: boolean
  previewOnDoubleClick: boolean
  /** 启动时使用的布局 */
  layoutMode: 'grid' | 'waterfall'
  /** 移入回收站前是否确认（永久删除始终确认） */
  confirmBeforeDelete: boolean
  /** 回收站照片保留天数 */
  recycleBinRetentionDays: number
  /** 缩略图磁盘缓存上限（MB） */
  thumbnailCacheLimitMb: number
  /** 缩略图工作线程数，0 = 自动 */
  thumbnailThreads: number
  /** 是否启用文件系统实时监听 */
  fileWatcherEnabled: boolean
  /** 启动时是否对账一次（应用没运行期间的变化没有事件可收）；需要实时监听开启 */
  reconcileOnStartup?: boolean
  /** 是否在滚动时预加载缩略图 */
  preloadThumbnails: boolean
  /** 启动时是否补全缺失缩略图 */
  thumbnailBackfillOnStartup: boolean
  /** 是否启用本地 OCR 图片文字搜索 */
  ocrEnabled: boolean
  /** OCR 输入的最长边（px） */
  ocrMaxImageSide: number
}

export interface StorageInfo {
  thumbnailCount: number
  thumbnailSizeBytes: number
  dbSizeBytes: number
  totalSizeBytes: number
  dataDir: string
}

// ── 标签类型（Phase-B M-12）──

export type TagSource = 'manual' | 'auto_ai' | 'auto_exif'

export interface Tag {
  id:         string
  name:       string
  color:      string
  createdAt:  string
  sortOrder:  number
  usageCount: number
}

export interface TagSuggestion { id: string; name: string; color: string }
export interface SearchSuggestions { fileNames: string[]; cameras: string[]; folders: string[]; tags: TagSuggestion[] }
