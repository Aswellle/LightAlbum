/**
 * @file src/types/commands.ts
 * @description Tauri IPC command signatures, AlbumUpdateParams, and error types.
 */

import type { Photo, PhotoPage, ScanProgress } from './photo'
import type { Album, AlbumSummary, WatchedFolder, LibraryStats } from './album'
import type {
  PhotoFilter,
  SearchQuery,
  ThumbSize,
  PhotoUpdateParams,
  AppSettings,
  StorageInfo,
  Tag,
  SearchSuggestions,
} from './filters'
import type { OcrSnippet, OcrStatus } from './ocr'

// ── CQ-H5: Typed album update params (replaces Record<string, unknown> spread) ──

export interface AlbumUpdateParams {
  id: string
  name?: string
  description?: string
  coverPhotoId?: string | null
  sortOrder?: number
}

/** 导出结果汇总（Rust `photos_export` 返回值，单字段名无大小写歧义）*/
export interface ExportSummary {
  exported:  number
  copied:    number
  converted: number
  failed:    number
  failures:  Array<{ name: string; reason: string }>
}

export interface LibrarySyncSnapshot {
  revision:     number
  photoCount:   number
  deletedCount: number
  lastScanAt:   string | null
}

export interface IpcCommands {
  // ── 扫描 ──
  /** S-02：Rust 侧弹出原生目录选择框；取消返回 null */
  import_pick_folder: () => { path: string; grant: string } | null
  /** 导出目录：Rust 侧弹出原生目录选择框并签发一次性凭证；取消返回 null */
  export_pick_folder: () => { path: string; grant: string } | null
  /** S-02：新路径必须携带 import_pick_folder 签发的 grant */
  import_scan:        (args: { path: string; grant?: string }) => ScanProgress
  import_scan_status: () => { isScanning: boolean; progress: ScanProgress | null }
  /** 请求取消当前扫描（协作式：当前批次处理完之后停下）；返回是否确有扫描被取消 */
  import_scan_cancel: () => boolean
  folders_list:       () => WatchedFolder[]
  folders_remove:     (args: { path: string; deletePhotos?: boolean }) => void

  // ── 图库同步 ──
  library_get_sync_state: () => LibrarySyncSnapshot

  // ── 照片查询 ──
  photos_list:        (args: { filter: PhotoFilter; cursor?: string; limit?: number }) => PhotoPage
  photos_get:         (args: { id: string; sessionToken?: string }) => Photo
  photos_get_batch:   (args: { ids: string[]; sessionToken?: string }) => Photo[]
  /** P-02：library:changed 的文件路径 → photo_id 映射 */
  photos_resolve_paths: (args: { paths: string[] }) => Array<{ id: string; filePath: string; isDeleted: boolean }>

  // ── 照片修改 ──
  photos_update:      (args: { id: string; params: PhotoUpdateParams; sessionToken?: string }) => Photo
  photos_delete:      (args: { ids: string[]; sessionToken?: string }) => void
  photos_restore:     (args: { ids: string[]; sessionToken?: string }) => void
  /** 永久删除（同时删除磁盘原文件）；返回成功 ID 与失败数量 */
  photos_purge:       (args: { ids: string[]; sessionToken?: string }) => { removedIds: string[]; failed: number }
  /** v2 新增：仅从程序清除（不删磁盘文件）*/
  photos_purge_data:  (args: { ids: string[]; sessionToken?: string }) => void
  photos_favorite:    (args: { id: string; value: boolean; sessionToken?: string }) => void
  /** Phase-D：批量切换收藏，原子写一条 undo_log，支持 Ctrl+Z 回滚整批操作 */
  photos_favorite_batch: (args: { ids: string[]; value: boolean; sessionToken?: string }) => void
  /** 在系统文件管理器中定位该照片的原始文件（Windows：资源管理器）*/
  photos_reveal:      (args: { photoId: string; sessionToken?: string }) => void
  /** 导出（另存/转换）所选照片，结果汇总见 ExportSummary */
  photos_export:      (args: {
    photoIds: string[]
    destDir:  string
    format:   'auto' | 'jpeg' | 'png'
    quality?: number
    maxDim?:  number
    grant?:   string
    sessionToken?: string
  }) => ExportSummary

  // ── 搜索 ──
  search_photos:      (args: { query: SearchQuery }) => PhotoPage
  search_suggestions: (args: { q: string; limit?: number }) => SearchSuggestions
  search_stats:       () => LibraryStats

  // ── 缩略图 ──
  /** S-01：返回 la-photo:// 资源能力 URL（不是磁盘路径） */
  thumbnail_get_path: (args: { photoId: string; size: ThumbSize; sessionToken?: string }) => string | null
  thumbnail_request:  (args: { photoIds: string[]; size: ThumbSize; priority?: 'high' | 'normal'; sessionToken?: string }) => void
  /** S-01：为原图签发资源能力 URL */
  photo_asset_url:    (args: { photoId: string; sessionToken?: string }) => string

  // ── 相册 ──
  albums_list:        () => AlbumSummary[]
  /** v2 新增：含私密相册的完整列表 */
  albums_list_all:    () => AlbumSummary[]
  albums_get:         (args: { id: string; sessionToken?: string }) => Album
  albums_create:      (args: { name: string; description?: string }) => Album
  /** CQ-H5: typed params replace open-ended Record spread */
  albums_update:      (args: AlbumUpdateParams & { sessionToken?: string }) => Album
  albums_delete:      (args: { id: string; sessionToken?: string }) => void
  album_photos_list:  (args: { albumId: string; cursor?: string; limit?: number; sessionToken?: string }) => PhotoPage
  album_photos_add:   (args: { albumId: string; photoIds: string[]; sessionToken?: string }) => void
  album_photos_remove:(args: { albumId: string; photoIds: string[]; sessionToken?: string }) => void
  album_photos_reorder:(args: { albumId: string; orderedPhotoIds: string[]; sessionToken?: string }) => void
  /** v2 新增：创建私密相册 */
  album_create_private:(args: { name: string; password: string }) => Album
  /** v2 新增：设置/取消私密状态 */
  album_set_private:  (args: { id: string; isPrivate: boolean; password?: string; sessionToken?: string }) => Album
  /** v2 新增；SEC-H3：成功返回 HMAC session token，失败/未设置密码返回 null */
  album_verify_password:(args: { id: string; password: string }) => string | null
  /** SEC-H3 新增：检查 token 是否仍有效（未过期且绑定相册匹配）*/
  album_check_token:    (args: { id: string; token: string }) => boolean
  /** 离开/锁定私密相册时立即作废该相册已签发的资源能力 URL */
  album_lock_session:   (args: { albumId: string }) => void

  // ── OCR 图片文字搜索 ──
  ocr_status:           () => OcrStatus
  ocr_set_enabled:      (args: { enabled: boolean; backfill: boolean }) => OcrStatus
  ocr_pause:            (args: { paused: boolean }) => OcrStatus
  ocr_download_model:   () => OcrStatus
  ocr_retry_failed:     () => OcrStatus
  ocr_rebuild_index:    () => OcrStatus
  ocr_clear_index:      () => OcrStatus
  ocr_suggestions:      (args: { query: string; limit?: number }) => OcrSnippet[]
  ocr_search_snippets:  (args: { query: string; photoIds: string[]; limit?: number }) => OcrSnippet[]

  // ── 设置 ──
  settings_get:       () => AppSettings
  settings_update:    (args: { settings: Partial<AppSettings> }) => AppSettings
  storage_get_info:   () => StorageInfo
  storage_clear_thumbnails: () => number
  storage_open_data_dir: () => void

  // ── 标签（Phase-B M-12）──
  tags_list:          (args?: { sessionToken?: string }) => Tag[]
  tags_create:        (args: { name: string; color: string }) => Tag
  tags_delete:        (args: { id: string }) => void
  photo_tags_get:     (args: { photoId: string; sessionToken?: string }) => Tag[]
  photo_tags_add:     (args: { photoId: string; tagIds: string[]; sessionToken?: string }) => void
  photo_tags_remove:  (args: { photoId: string; tagIds: string[]; sessionToken?: string }) => void

  // ── 撤销 ──
  undo_last: (args: { sessionToken?: string }) => { undoId: number; action: string; reversed: boolean; detail: string }
}

export interface IpcError { code: string; detail?: string; message: string }
export function isIpcError(e: unknown): e is IpcError {
  return typeof e === 'object' && e !== null && 'code' in e
}
