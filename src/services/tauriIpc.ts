/**
 * @file src/services/tauriIpc.ts
 * @description Tauri IPC 封装层（v2 — 回收站操作 + 私密相册 API）
 *
 * v2 新增：
 *   api.photos.purgeData()         — 仅从程序清除（不删磁盘文件）
 *   api.albums.listAll()           — 含私密相册的完整列表
 *   api.albums.createPrivate()     — 创建私密相册
 *   api.albums.setPrivate()        — 设置/取消私密状态
 *   api.albums.verifyPassword()    — 验证私密相册密码
 */

import { invoke } from '@tauri-apps/api/core'
import { open as openFileDialog } from '@tauri-apps/plugin-dialog'
import type {
  IpcCommands,
  AlbumUpdateParams,
  PhotoFilter,
  SearchQuery,
  ThumbSize,
  AppSettings,
  PhotoUpdateParams,
} from '@/types/ipc'
import { isIpcError } from '@/types/ipc'
import { toast } from '@/stores/uiStore'
import { getPrivateSessionToken } from '@/stores/privateSessionStore'
import { locale } from '@/locales'
import { notePhotoMutation } from '@/services/scanNotifications'

const DEV = import.meta.env.DEV

// SEC-H1: commands whose args contain a password/PIN — redact before logging
const SENSITIVE_IPC_COMMANDS = new Set<string>([
  'album_create_private',
  'album_set_private',
  'album_verify_password',
])

// 会话令牌同样是凭证：DEV 日志里一律打码，避免截图/日志分享时泄漏。
const SENSITIVE_ARG_KEYS = ['password', 'token', 'sessionToken'] as const

function redactForLog(value: unknown): unknown {
  if (value == null || typeof value !== 'object') return value
  const out: Record<string, unknown> = { ...(value as Record<string, unknown>) }
  for (const key of SENSITIVE_ARG_KEYS) {
    if (key in out) out[key] = '[REDACTED]'
  }
  return out
}

export async function ipc<K extends keyof IpcCommands>(
  command: K,
  args?: Parameters<IpcCommands[K]>[0],
  options: IpcCallOptions = {},
): Promise<Awaited<ReturnType<IpcCommands[K]>>> {
  const { silent = false, errorMessage } = options

  // 高频命令（缩略图等）传 `silent`：不弹 toast，也不逐条写 DEBUG 日志。
  // 开发态下每帧几十条 console.debug 会在 DevTools/自动化环境里序列化参数，
  // 足以让滚动帧耗时翻倍，掩盖真正的渲染开销。
  if (DEV && !silent) {
    const loggableArgs = SENSITIVE_IPC_COMMANDS.has(command)
      ? { ...(args as Record<string, unknown> | undefined), password: '[REDACTED]' }
      : redactForLog(args)
    console.debug(`[IPC →] ${command}`, loggableArgs ?? '(no args)')
  }

  try {
    const result = await invoke<Awaited<ReturnType<IpcCommands[K]>>>(
      command,
      args as Record<string, unknown>,
    )
    // album_verify_password 的返回值就是会话令牌本身，不能落进日志。
    if (DEV && !silent) {
      console.debug(
        `[IPC ←] ${command}`,
        SENSITIVE_IPC_COMMANDS.has(command) && typeof result === 'string'
          ? '[REDACTED]'
          : result,
      )
    }
    return result
  } catch (raw) {
    const err = parseIpcError(raw, command)
    if (DEV) console.error(`[IPC ✗] ${command}`, err)
    if (!silent) {
      const msg = errorMessage ?? buildUserMessage(err)
      toast.error(msg)
    }
    throw err
  }
}

export interface IpcCallOptions {
  silent?: boolean
  errorMessage?: string
}

function parseIpcError(raw: unknown, command: string): import('@/types/ipc').IpcError {
  if (isIpcError(raw)) return raw
  if (typeof raw === 'string') {
    try {
      const parsed = JSON.parse(raw)
      if (isIpcError(parsed)) return parsed
      return { code: 'UNKNOWN', message: raw }
    } catch {
      return { code: 'UNKNOWN', message: raw }
    }
  }
  return { code: 'UNKNOWN', message: `IPC command '${command}' failed`, detail: String(raw) }
}

function buildUserMessage(err: import('@/types/ipc').IpcError): string {
  // CQ-M4: single cast on the map avoids the double-as pattern
  const errorsMap = locale.errors as Record<string, string | undefined>
  return errorsMap[err.code] ?? err.message ?? locale.errors.UNKNOWN
}

export const api = {

  folders: {
    /**
     * S-02：目录选择交给 Rust 的原生对话框，前端不再自行调用
     * plugin-dialog —— 后端只接受「由它签发过凭证」的新路径。
     */
    pick: async (): Promise<{ path: string; grant: string } | null> => {
      return ipc('import_pick_folder')
    },
    add:        (path: string, grant?: string) => ipc('import_scan', { path, grant }),
    /**
     * 导出目标目录。这不是图库导入，不涉及 `import_scan` 的路径授权，
     * 仍由前端弹原生对话框选择（导出命令只在该目录下写新文件）。
     */
    pickDestination: async (): Promise<string | null> => {
      const selected = await openFileDialog({
        directory: true,
        multiple: false,
        title: '选择导出目录',
      })
      return typeof selected === 'string' ? selected : null
    },
    scanStatus: () => ipc('import_scan_status'),
    scanCancel: () => ipc('import_scan_cancel'),
    list:       () => ipc('folders_list'),
    remove:     (path: string, deletePhotos = false) => ipc('folders_remove', { path, deletePhotos }),
  },

  library: {
    getSyncState: () => ipc('library_get_sync_state'),
  },

  photos: {
    list: (filter: PhotoFilter = {}, cursor?: string, limit = 100) =>
      ipc('photos_list', { filter, cursor, limit }),
    // SEC-H3: 私密相册照片的按 ID 读取同样需要 token；会话存在时自动附上。
    get:         (id: string) =>
      ipc('photos_get', { id, sessionToken: getPrivateSessionToken() }),
    getBatch:    (ids: string[]) =>
      ipc('photos_get_batch', { ids, sessionToken: getPrivateSessionToken() }),
    /** P-02：把 library:changed 携带的文件路径批量解析成 photo_id */
    resolvePaths: (paths: string[]) =>
      ipc('photos_resolve_paths', { paths }, { silent: true }),
    update:      (id: string, params: PhotoUpdateParams) =>
      ipc('photos_update', { id, params, sessionToken: getPrivateSessionToken() }),
    setFavorite: (id: string, value: boolean) =>
      ipc('photos_favorite', { id, value, sessionToken: getPrivateSessionToken() }),
    delete:      (ids: string[]) => {
      notePhotoMutation()
      return ipc('photos_delete', { ids, sessionToken: getPrivateSessionToken() })
    },
    restore:     (ids: string[]) =>
      ipc('photos_restore', { ids, sessionToken: getPrivateSessionToken() }),
    /** 永久删除（同时删除磁盘原文件）*/
    purge:       (ids: string[]) => {
      notePhotoMutation()
      return ipc('photos_purge', { ids, sessionToken: getPrivateSessionToken() })
    },
    /** v2 新增：仅从程序清除（不删磁盘文件）*/
    purgeData:   (ids: string[]) => {
      notePhotoMutation()
      return ipc('photos_purge_data', { ids, sessionToken: getPrivateSessionToken() })
    },
    /** Phase-D：批量切换收藏，原子 undo_log，支持 Ctrl+Z 一次性回滚整批 */
    setFavoriteBatch: (ids: string[], value: boolean) =>
      ipc('photos_favorite_batch', { ids, value, sessionToken: getPrivateSessionToken() }),
    /**
     * S-01：原图（1:1 放大）的资源能力 URL。
     * 私密相册照片自动携带当前会话令牌。
     */
    assetUrl:    (photoId: string) =>
      ipc('photo_asset_url', { photoId, sessionToken: getPrivateSessionToken() }),
    /** 在系统文件管理器中定位该照片的原始文件 */
    reveal:      (photoId: string) =>
      ipc('photos_reveal', { photoId, sessionToken: getPrivateSessionToken() }),
    /** 导出（另存/转换）所选照片 */
    export:      (args: {
      photoIds: string[]
      destDir:  string
      format:   'auto' | 'jpeg' | 'png'
      quality?: number
      maxDim?:  number
    }) => ipc('photos_export', { ...args, sessionToken: getPrivateSessionToken() }),
  },

  search: {
    query:       (query: SearchQuery) => ipc('search_photos', { query }),
    suggestions: (q: string, limit = 10) => ipc('search_suggestions', { q, limit }),
    stats:       () => ipc('search_stats'),
  },

  ocr: {
    status:        () => ipc('ocr_status'),
    setEnabled:    (enabled: boolean, backfill: boolean) => ipc('ocr_set_enabled', { enabled, backfill }),
    pause:         (paused: boolean) => ipc('ocr_pause', { paused }),
    downloadModel: () => ipc('ocr_download_model', undefined, { errorMessage: '模型下载失败，请稍后重试' }),
    retryFailed:   () => ipc('ocr_retry_failed'),
    rebuildIndex:  () => ipc('ocr_rebuild_index'),
    clearIndex:    () => ipc('ocr_clear_index'),
    suggestions:   (query: string, limit = 5) => ipc('ocr_suggestions', { query, limit }, { silent: true }),
    snippets:      (query: string, photoIds: string[], limit = 5) =>
      ipc('ocr_search_snippets', { query, photoIds, limit }, { silent: true }),
  },

  thumbnails: {
    /**
     * 返回可直接用于 `<img src>` 的 `la-photo://` 资源能力 URL。
     * S-01：不再是磁盘路径，调用方不要再传给 convertFileSrc。
     */
    getPath: (photoId: string, size: ThumbSize) =>
      ipc('thumbnail_get_path', { photoId, size, sessionToken: getPrivateSessionToken() }, { silent: true }),
    request: (photoIds: string[], size: ThumbSize, priority: 'high' | 'normal' = 'normal') =>
      ipc('thumbnail_request', { photoIds, size, priority, sessionToken: getPrivateSessionToken() }, { silent: true }),
  },

  albums: {
    /** 侧边栏列表（排除私密相册）*/
    list:    () => ipc('albums_list'),
    /** 含私密相册的完整列表（管理/私密相册入口用）*/
    listAll: () => ipc('albums_list_all'),
    get:     (id: string) => ipc('albums_get', { id, sessionToken: getPrivateSessionToken() }),
    create:  (name: string, description?: string) => ipc('albums_create', { name, description }),
    update:  (params: AlbumUpdateParams) =>
      ipc('albums_update', { ...params, sessionToken: getPrivateSessionToken() }),
    delete:       (id: string) =>
      ipc('albums_delete', { id, sessionToken: getPrivateSessionToken() }),
    photos:       (albumId: string, cursor?: string, limit = 100) =>
      ipc('album_photos_list', { albumId, cursor, limit, sessionToken: getPrivateSessionToken() }),
    /** 私密相册需要显式传入刚验证得到的 token（相册选择器不在相册视图内）。 */
    addPhotos:    (albumId: string, photoIds: string[], sessionToken: string | undefined = getPrivateSessionToken()) =>
      ipc('album_photos_add', { albumId, photoIds, sessionToken }),
    removePhotos: (albumId: string, photoIds: string[]) =>
      ipc('album_photos_remove', { albumId, photoIds, sessionToken: getPrivateSessionToken() }),
    reorder:      (albumId: string, orderedPhotoIds: string[]) =>
      ipc('album_photos_reorder', { albumId, orderedPhotoIds, sessionToken: getPrivateSessionToken() }),

    /** v2 新增：创建私密相册（传明文密码，后端 bcrypt）*/
    createPrivate:   (name: string, password: string) => ipc('album_create_private', { name, password }),
    /** v2 新增：设置/取消私密状态 */
    setPrivate:      (id: string, isPrivate: boolean, password?: string) =>
      ipc('album_set_private', { id, isPrivate, password, sessionToken: getPrivateSessionToken() }),
    /** v2 新增；SEC-H3：成功返回 HMAC token，失败返回 null */
    verifyPassword:  (id: string, password: string) =>
      ipc('album_verify_password', { id, password }, { silent: true }),
    /** SEC-H3 新增：检查已有 token 是否仍有效 */
    checkToken:      (id: string, token: string) =>
      ipc('album_check_token', { id, token }, { silent: true }),
    /** 离开或锁定私密相册：后端立即作废该相册的资源能力 URL。 */
    lockSession:     (albumId: string) =>
      ipc('album_lock_session', { albumId }, { silent: true }),
  },

  /** Phase-B M-12：标签系统 */
  tags: {
    list:           ()                                    => ipc('tags_list'),
    create:         (name: string, color: string)         => ipc('tags_create', { name, color }),
    delete:         (id: string)                          => ipc('tags_delete', { id }),
    // 网格每个格子都会读取标签角标：失败静默，避免一次滚动弹出几十个 toast。
    getForPhoto:    (photoId: string)                     => ipc('photo_tags_get', { photoId, sessionToken: getPrivateSessionToken() }, { silent: true }),
    addToPhoto:     (photoId: string, tagIds: string[])   => ipc('photo_tags_add', { photoId, tagIds, sessionToken: getPrivateSessionToken() }),
    removeFromPhoto:(photoId: string, tagIds: string[])   => ipc('photo_tags_remove', { photoId, tagIds, sessionToken: getPrivateSessionToken() }),
  },

  settings: {
    get:    () => ipc('settings_get'),
    update: (settings: Partial<AppSettings>) => ipc('settings_update', { settings }),
  },

  storage: {
    getInfo:          () => ipc('storage_get_info'),
    clearThumbnails:  () => ipc('storage_clear_thumbnails'),
    openDataDir:      () => ipc('storage_open_data_dir'),
  },

  undo: {
    last: () => ipc('undo_last', { sessionToken: getPrivateSessionToken() }, { errorMessage: '没有可撤销的操作' }),
  },
}
