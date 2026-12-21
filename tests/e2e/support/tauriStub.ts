/**
 * @file tests/e2e/support/tauriStub.ts
 * @description 共用的假 Tauri IPC + 逐帧探针（测试基建）
 *
 * 为什么集中在一处：
 *   1. **契约**：列表类命令必须返回数组。组件里的 `const { data: x = [] } = useQuery(...)`
 *      默认值只对 `undefined` 生效——stub 返回 `null` 会直接落到 `.length` 上抛错，
 *      把应用打进 ErrorBoundary（曾让断言时好时坏并阻断一次发行）。
 *      因此这里对所有 `*_list` / `*_all` / `*_batch` 形状的命令统一兜底为 `[]`，其余返回 `null`。
 *   2. **探针**：页面静止时 CI 的合成器可能不再产生 rAF 帧，只靠 rAF 会漏采整段窗口，
 *      让「不闪烁」的断言变成「没采到 = 没闪」的假通过。这里 rAF 与 50ms 心跳同时采样，
 *      并统一记录「界面是否已崩进错误边界」。
 */

import { expect, type Page } from '@playwright/test'

// ─────────────────────────────────────────────────────────
//  类型
// ─────────────────────────────────────────────────────────

export interface StubPhoto {
  id:           string
  filePath:     string
  fileName:     string
  fileSize:     number
  fileHash:     string
  width:        number
  height:       number
  orientation:  number
  format:       string
  createdAt:    string
  modifiedAt:   string
  importedAt:   string
  folderPath:   string
  gpsLat:       null
  gpsLng:       null
  cameraMake:   null
  cameraModel:  null
  lensModel:    null
  focalLength:  null
  aperture:     null
  shutterSpeed: null
  iso:          null
  isFavorite:   boolean
  rating:       number
  isDeleted:    boolean
  tags:         string[]
}

export interface InvokeRecord {
  cmd:     string
  /** photos_list 的命令参数（形状未校验，断言方按需读取） */
  filter?: Record<string, unknown>
  /** photos_get / photo_tags_get 等按 id 调用的命令参数 */
  id?:     string
  /** 完整命令参数（形状未校验，断言方按需读取；如 photos_export 的 destDir/format） */
  args?:   Record<string, unknown>
}

export interface ProbeFrame {
  /** 页面内 performance.now() */
  ts:          number
  /** 内容区 data-grid-state（none = 网格未挂载） */
  gridState:   string
  /** 已渲染格子数 */
  gridItems:   number
  /** 状态栏首个数（照片计数） */
  statusTotal: number
  /** 大图预览覆盖层是否在 DOM 中 */
  previewOpen: boolean
  /** 预览内的 <img> 数量 */
  previewImgs: number
  /** 预览内第一张 <img> 的渲染宽度（px，含 transform）——用于断言飞入过程 */
  previewImgW: number
  /** 侧边栏空态引导文案 */
  albumHint:   boolean
  tagHint:     boolean
  /** 是否已崩进错误边界（界面被替换为「界面渲染出错」） */
  crashed:     boolean
}

export interface StubOptions {
  /** 「所有照片」数据集（默认 12 张） */
  photos?:    StubPhoto[]
  /** 在页面内生成 N 张照片（避免 100K 数据经 Playwright 序列化） */
  photoCount?: number
  /** 收藏视图数据集（默认 6 张） */
  favorites?: StubPhoto[]
  /** 标签视图数据集（默认 4 张） */
  tagged?:    StubPhoto[]
  /** 侧边栏标签（默认一个「旅行」，usageCount 取 tagged 数量） */
  tags?:      Array<{
    id: string; name: string; color: string
    usageCount: number; sortOrder?: number; createdAt?: string
  }>
  /** 列表类命令的响应延迟（毫秒）——用于人为放大启动/加载窗口 */
  delayMs?:   number
  /** OCR 初始启用状态（默认 true；设为 false 以验证「启用」流程） */
  ocrEnabled?: boolean
  /** OCR 模型状态（默认 installed）；'missing' 用于验证下载按钮 */
  ocrModel?:  'missing' | 'downloading' | 'installed' | 'error'
  /** OCR 索引计数（默认 pending 1 / done 1）；覆盖以验证进度文案 */
  ocrCounts?: Partial<{
    pending: number; processing: number; done: number; empty: number
    unsupported: number; failed: number
  }>
  /** OCR 建议片段（默认一条命中）；设为 [] 验证「无结果不显示下拉」 */
  ocrSnippets?: Array<{ photoId: string; fileName: string; snippet: string }>
  /** 覆盖 settings_get 的部分字段（如两个预览行为开关） */
  settings?:  {
    theme?:                string
    gridDensity?:          number
    previewOnDoubleClick?: boolean
    autoHidePreviewUi?:    boolean
  }
  /**
   * T-01：私密相册。提供时 `albums_list_all` / `albums_get` /
   * `album_verify_password` / `album_check_token` 都按这个配置应答，
   * 便于验证「锁定 → 解锁 → 过期 → 主动退出」的完整前端行为。
   */
  privateAlbum?: {
    id:        string
    name:      string
    password:  string
    /** 每次验证失败后的锁定次数阈值（模拟后端退避） */
    maxAttempts?: number
  }
}

const THUMB_DATA_URL =
  'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7'

// ─────────────────────────────────────────────────────────
//  数据工厂
// ─────────────────────────────────────────────────────────

/**
 * 生成按时间**有序**（后端返回即有序）的照片数据。
 * 顺序很重要：分组按 createdAt 的月份切分，乱序会让相邻照片落进不同分组。
 */
export function makePhotos(
  prefix: string,
  count: number,
  options: { isFavorite?: boolean } = {},
): StubPhoto[] {
  const { isFavorite = false } = options
  return Array.from({ length: count }, (_, i) => ({
    id:           `${prefix}-${i}`,
    filePath:     `C:/photos/${prefix}/${i}.jpg`,
    fileName:     `${prefix}-${i}.jpg`,
    fileSize:     1024 * (i + 1),
    fileHash:     `${prefix}-hash-${i}`,
    width:        1200,
    height:       800,
    orientation:  1,
    format:       'jpeg',
    createdAt:    new Date(Date.UTC(2025, 5, 28 - i, 10, 0, 0)).toISOString(),
    modifiedAt:   new Date(Date.UTC(2025, 5, 28, 10, 0, 0)).toISOString(),
    importedAt:   new Date(Date.UTC(2025, 5, 28, 10, 0, 0)).toISOString(),
    folderPath:   'C:/photos',
    gpsLat:       null,
    gpsLng:       null,
    cameraMake:   null,
    cameraModel:  null,
    lensModel:    null,
    focalLength:  null,
    aperture:     null,
    shutterSpeed: null,
    iso:          null,
    isFavorite,
    rating:       0,
    isDeleted:    false,
    tags:         [],
  }))
}

// ─────────────────────────────────────────────────────────
//  安装
// ─────────────────────────────────────────────────────────

/** 注入假 IPC 与逐帧探针（必须在 page.goto 之前调用） */
export async function installTauriStub(page: Page, options: StubOptions = {}): Promise<void> {
  const photos    = options.photos    ?? (options.photoCount != null ? [] : makePhotos('p', 12))
  const favorites = options.favorites ?? makePhotos('fav', 6, { isFavorite: true })
  const tagged    = options.tagged    ?? makePhotos('tag', 4)
  // 与真实 Rust `Tag` 结构对齐（camelCase：usageCount / sortOrder / createdAt）。
  const tags      = options.tags      ?? [
    {
      id: 'tag-1', name: '旅行', color: '#0A84FF',
      usageCount: tagged.length, sortOrder: 0, createdAt: '2024-01-01T00:00:00Z',
    },
  ]
  const delayMs   = options.delayMs   ?? 0
  const ocrEnabled = options.ocrEnabled ?? true
  const ocrModel  = options.ocrModel  ?? 'installed'
  const ocrCounts = options.ocrCounts ?? {}
  const ocrSnippets = options.ocrSnippets ?? null
  const settings  = options.settings  ?? {}
  const thumb     = THUMB_DATA_URL

  await page.addInitScript(
    ({ photos: basePhotos, photoCount, favorites, tagged, tags, delayMs, ocrEnabled, ocrModel, ocrCounts, ocrSnippets, settings, thumb, privateAlbum }) => {
      // T-01：私密相册的会话状态（仅存在于页面内，模拟后端 token 生命周期）
      let issuedToken: string | null = null
      let failedAttempts = 0
      // OCR 状态：E2E 默认已启用且模型已安装，避免测试依赖真实下载。
      let ocrStatus = {
        enabled: ocrEnabled,
        paused: false,
        model: { state: ocrModel },
        counts: {
          pending: 1, processing: 0, done: 1, empty: 0,
          unsupported: 0, failed: 0, totalPhotos: 0,
          ...ocrCounts,
        },
        engine: 'ppocrv6_small.ort.1',
        maxImageSide: 2048,
      }
      const maxAttempts = privateAlbum?.maxAttempts ?? 3
      const photos = photoCount != null
        ? Array.from({ length: photoCount }, (_, i) => ({
            id:           `p-${i}`,
            filePath:     `C:/photos/p/${i}.jpg`,
            fileName:     `p-${i}.jpg`,
            fileSize:     1024 * (i + 1),
            fileHash:     `p-hash-${i}`,
            width:        1200,
            height:       800,
            orientation:  1,
            format:       'jpeg',
            createdAt:    new Date(Date.UTC(2025, 5, 28 - i, 10, 0, 0)).toISOString(),
            modifiedAt:   new Date(Date.UTC(2025, 5, 28, 10, 0, 0)).toISOString(),
            importedAt:   new Date(Date.UTC(2025, 5, 28, 10, 0, 0)).toISOString(),
            folderPath:   'C:/photos',
            gpsLat:       null,
            gpsLng:       null,
            cameraMake:   null,
            cameraModel:  null,
            lensModel:    null,
            focalLength:  null,
            aperture:     null,
            shutterSpeed: null,
            iso:          null,
            isFavorite:   false,
            rating:       0,
            isDeleted:    false,
            tags:         [],
          }))
        : basePhotos
      const w = window as unknown as {
        __TAURI_INTERNALS__?: unknown
        __invokes?: InvokeRecord[]
        __frames?: ProbeFrame[]
        __stubListResolvedAt?: number
        [k: string]: unknown
      }

      const sleep = (ms: number) => {
        const { promise, resolve } = Promise.withResolvers<void>()
        setTimeout(resolve, ms)
        return promise
      }

      const page1 = (items: unknown[]) => ({
        items,
        nextCursor: null,
        total: items.length,
      })

      // 侧边栏的空态提示依赖相册与标签两组列表都到达；
      // 只记录其中一组会让「另一组先返回」被误判为提前渲染空态。
      let albumsResolved = false
      let tagsResolved   = false
      const markAlbumsResolved = () => {
        albumsResolved = true
        w.__stubAlbumsResolvedAt = performance.now()
        if (tagsResolved) w.__stubListResolvedAt = performance.now()
      }
      const markTagsResolved = () => {
        tagsResolved = true
        w.__stubTagsResolvedAt = performance.now()
        if (albumsResolved) w.__stubListResolvedAt = performance.now()
      }

      w.__TAURI_INTERNALS__ = {
        transformCallback(cb: unknown) {
          const id = Math.floor(Math.random() * 1_000_000_000)
          w[`_${id}`] = cb
          return id
        },
        // 预览用 convertFileSrc 取原图 URL；测试里复用缩略图 data URL，
        // 让「原图」也能立即加载完成（覆盖底图 → 原图的交叉淡变路径）
        convertFileSrc: (_path: string) => thumb,
        async invoke(cmd: string, args?: Record<string, unknown>) {
          w.__invokes?.push({
            cmd,
            filter: args?.filter as Record<string, unknown> | undefined,
            id:     args?.id as string | undefined,
            args,
          })

          // 文件夹选择对话框（tauri-plugin-dialog）：测试里固定返回一个假目录
          if (cmd.startsWith('plugin:dialog|')) return 'C:\\e2e-export-out'

          switch (cmd) {
            case 'photos_reveal':
              return null

            case 'photos_export': {
              const ids = (args?.photoIds as string[] | undefined) ?? []
              return {
                exported:  ids.length,
                copied:    ids.length,
                converted: 0,
                failed:    0,
                failures:  [],
              }
            }

            case 'settings_get':
              return {
                theme: 'dark',
                gridDensity: 2,
                sortBy: 'created_at',
                sortAsc: false,
                sidebarWidth: 220,
                autoHidePreviewUi: true,
                previewOnDoubleClick: false,
                layoutMode: 'grid',
                confirmBeforeDelete: true,
                recycleBinRetentionDays: 30,
                thumbnailCacheLimitMb: 5120,
                thumbnailThreads: 0,
                fileWatcherEnabled: true,
                preloadThumbnails: true,
                thumbnailBackfillOnStartup: true,
                ocrEnabled,
                ocrMaxImageSide: 2048,
                ...settings,
              }
            case 'photos_list': {
              if (delayMs) await sleep(delayMs)
              const filter = args?.filter as Record<string, unknown> | undefined
              if (filter?.favoritesOnly === true) return page1(favorites)
              if (filter?.isDeleted === true) return page1([])
              // OCR 范围：只返回第一张“命中”的照片，验证筛选链路
              if (typeof filter?.ocrText === 'string') return page1(photos.slice(0, 1))
              return page1(photos)
            }
            case 'photos_get':
              return (
                photos.find((p) => p.id === args?.id) ??
                favorites.find((p) => p.id === args?.id) ??
                tagged.find((p) => p.id === args?.id) ??
                photos[0]
              )
            case 'photos_get_batch':
              return photos
            case 'search_photos':
              return page1(tagged)
            case 'ocr_status':
              return {
                ...ocrStatus,
                counts: { ...ocrStatus.counts, totalPhotos: photos.length },
              }
            case 'ocr_set_enabled': {
              ocrStatus = { ...ocrStatus, enabled: Boolean(args?.enabled) }
              return ocrStatus
            }
            case 'ocr_pause': {
              ocrStatus = { ...ocrStatus, paused: Boolean(args?.paused) }
              return ocrStatus
            }
            case 'ocr_download_model':
              ocrStatus = { ...ocrStatus, model: { state: 'installed' } }
              return ocrStatus
            case 'ocr_retry_failed':
            case 'ocr_rebuild_index':
            case 'ocr_clear_index':
              return ocrStatus
            case 'ocr_suggestions':
            case 'ocr_search_snippets': {
              if (ocrSnippets) return ocrSnippets
              return [{
                photoId: photos[0]?.id ?? 'p-0',
                fileName: photos[0]?.fileName ?? 'p-0.jpg',
                snippet: '发票 12345 元',
              }]
            }
            case 'thumbnail_get_path':
            // S-01：缩略图与原图都改为后端签发的资源能力 URL；测试里直接
            // 复用 data URL，让 <img> 能立即加载完成。
            case 'photo_asset_url':
              return thumb
            case 'thumbnail_request':
              return null
            case 'search_stats':
              if (delayMs) await sleep(delayMs)
              return {
                totalPhotos:     photos.length,
                totalFavorites:  favorites.length,
                totalAlbums:     0,
                totalSizeBytes:  0,
                // 与 Rust `Vec<FormatCount>` / `Vec<CameraCount>` 一致（数组）。
                formatDistribution: [],
                cameraDistribution: [],
                dateRange:       { earliest: null, latest: null },
                monthlyCounts:   [],
              }
            case 'library_get_sync_state':
              return {
                revision:     0,
                photoCount:   photos.length,
                deletedCount: 0,
                lastScanAt:   null,
              }
            case 'albums_list':
              if (delayMs) await sleep(delayMs)
              // 列表数据真正到达的时刻：此前的空态提示都属于「闪烁」
              markAlbumsResolved()
              return []

            // ── T-01：私密相册 ──────────────────────────────
            case 'albums_list_all': {
              if (delayMs) await sleep(delayMs)
              markAlbumsResolved()
              if (!privateAlbum) return []
              const unlocked = issuedToken != null
              return [{
                id:             privateAlbum.id,
                name:           privateAlbum.name,
                // 锁定状态：封面与数量都必须被后端脱敏
                coverThumbnail: unlocked ? thumb : null,
                coverPhotoId:   unlocked ? photos[0]?.id ?? null : null,
                photoCount:     unlocked ? photos.length : 0,
                updatedAt:      '2025-01-01T00:00:00Z',
                isPrivate:      true,
                hasPassword:    true,
              }]
            }

            case 'albums_get': {
              if (!privateAlbum || args?.id !== privateAlbum.id) return null
              const unlocked = issuedToken != null
              return {
                id:             privateAlbum.id,
                name:           privateAlbum.name,
                description:    unlocked ? '私密相册' : null,
                coverPhotoId:   unlocked ? photos[0]?.id ?? null : null,
                coverThumbnail: unlocked ? thumb : null,
                createdAt:      '2025-01-01T00:00:00Z',
                updatedAt:      '2025-01-01T00:00:00Z',
                sortOrder:      0,
                photoCount:     unlocked ? photos.length : 0,
                isPrivate:      true,
                hasPassword:    true,
              }
            }

            case 'album_verify_password': {
              if (!privateAlbum || args?.id !== privateAlbum.id) return null
              if (failedAttempts >= maxAttempts) {
                return Promise.reject({
                  code: 'TOO_MANY_ATTEMPTS',
                  message: 'TOO_MANY_ATTEMPTS',
                })
              }
              if (args?.password === privateAlbum.password) {
                failedAttempts = 0
                issuedToken = 'e2e-session-token'
                return issuedToken
              }
              failedAttempts += 1
              return null
            }

            case 'album_lock_session':
              return null

            case 'album_check_token':
              return (
                issuedToken != null &&
                args?.token === issuedToken &&
                args?.id === privateAlbum?.id
              )

            /** 模拟会话过期 / 主动锁定：后续受保护命令都会失败 */
            case 'e2e_expire_private_session':
              issuedToken = null
              return null
            case 'tags_list':
              if (delayMs) await sleep(delayMs)
              markTagsResolved()
              return tags
            case 'folders_list':
              if (delayMs) await sleep(delayMs)
              return []
            // S-02：目录选择在 Rust 侧完成，返回路径 + 一次性凭证
            case 'import_pick_folder':
              return { path: 'C:\\e2e-library', grant: 'e2e-grant' }
            case 'export_pick_folder':
              return { path: 'C:\\e2e-export-out', grant: 'e2e-export-grant' }
            case 'import_scan':
              return {
                taskId:        'e2e-task',
                folder:        (args?.path as string) ?? '',
                phase:         'discovering',
                discovered:    0,
                indexed:       0,
                thumbnailsDone: 0,
                errors:        0,
                currentFile:   null,
                speedPerSec:   0,
                etaSeconds:    null,
                percent:       0,
              }
            case 'photo_tags_get':
            case 'photo_tags_list':
              return []
            default:
              // 形状兜底：未显式处理的列表类命令一律返回数组。
              // `const { data = [] }` 的默认值只对 undefined 生效，返回 null 会崩进错误边界。
              return /(_list|_all|_batch)$/.test(cmd) ? [] : null
          }
        },
      }

      w.__invokes = []
      const frames: ProbeFrame[] = []
      w.__frames = frames

      const sample = () => {
        const text        = document.body.textContent ?? ''
        const grid        = document.querySelector('[data-testid="photo-grid"]')
        const preview     = document.querySelector('[data-testid="preview-root"]')
        const previewImg  = preview?.querySelector('img')
        const footerText  = document.querySelector('footer')?.textContent ?? ''
        // 状态栏对大数字使用千分位（10,000），不能只匹配第一段数字
        const statusMatch = /([\d,]+)\s*张照片/.exec(footerText) ?? /([\d,]+)/.exec(footerText)
        frames.push({
          ts:          performance.now(),
          gridState:   grid ? grid.getAttribute('data-grid-state') ?? 'unknown' : 'none',
          gridItems:   document.querySelectorAll('.la-grid-item').length,
          statusTotal: statusMatch ? Number(statusMatch[1]!.replace(/,/g, '')) : -1,
          previewOpen: Boolean(preview),
          previewImgs: preview ? preview.querySelectorAll('img').length : 0,
          previewImgW: previewImg ? previewImg.getBoundingClientRect().width : 0,
          albumHint:   text.includes('暂无相册'),
          tagHint:     text.includes('暂无标签'),
          crashed:     text.includes('界面渲染出错'),
        })
      }

      // rAF（贴近绘制）+ 定时心跳（空闲期也覆盖）——见文件头说明
      window.requestAnimationFrame(function loop() {
        sample()
        window.requestAnimationFrame(loop)
      })
      window.setInterval(sample, 50)
    },
    { photos, photoCount: options.photoCount, favorites, tagged, tags, delayMs, ocrEnabled, ocrModel, ocrCounts, ocrSnippets, settings, thumb, privateAlbum: options.privateAlbum },
  )
}

// ─────────────────────────────────────────────────────────
//  读取
// ─────────────────────────────────────────────────────────

/** 读取并原地清空逐帧采样（必须原地清空：采样闭包持有同一数组引用） */
export async function drainProbe(page: Page): Promise<ProbeFrame[]> {
  return page.evaluate(() => {
    const w = window as unknown as { __frames?: ProbeFrame[] }
    const frames = w.__frames ?? []
    const drained = frames.slice()
    frames.length = 0
    return drained
  })
}

/** 最近一帧采样（探针未启动时抛出，便于定位「stub 是否在 goto 之前安装」） */
export async function lastProbe(page: Page): Promise<ProbeFrame> {
  const frame = await page.evaluate(() => {
    const w = window as unknown as { __frames?: ProbeFrame[] }
    const frames = w.__frames ?? []
    return frames.length > 0 ? frames[frames.length - 1] : null
  })
  if (!frame) throw new Error('逐帧探针没有产出采样：installTauriStub 必须在 page.goto 之前调用')
  return frame
}

/** 已发出的 IPC 命令记录 */
export async function readInvokes(page: Page): Promise<InvokeRecord[]> {
  return page.evaluate(
    () => (window as unknown as { __invokes?: InvokeRecord[] }).__invokes ?? [],
  )
}

/** 列表数据（相册/标签等）真正到达页面的时刻 */
export async function readListResolvedAt(page: Page): Promise<number> {
  return page.evaluate(
    () => (window as unknown as { __stubListResolvedAt?: number }).__stubListResolvedAt ?? 0,
  )
}

export async function readAlbumsResolvedAt(page: Page): Promise<number> {
  return page.evaluate(
    () => (window as unknown as { __stubAlbumsResolvedAt?: number }).__stubAlbumsResolvedAt ?? 0,
  )
}

export async function readTagsResolvedAt(page: Page): Promise<number> {
  return page.evaluate(
    () => (window as unknown as { __stubTagsResolvedAt?: number }).__stubTagsResolvedAt ?? 0,
  )
}

// ─────────────────────────────────────────────────────────
//  等待与逐帧断言
// ─────────────────────────────────────────────────────────

/** 等待内容区渲染出至少 minItems 个格子 */
export async function waitForGridItems(page: Page, minItems = 1): Promise<void> {
  await expect
    .poll(async () => (await lastProbe(page)).gridItems, { timeout: 15_000 })
    .toBeGreaterThanOrEqual(minItems)
}

/** 等待内容区进入 content 且状态栏计数为 expectedTotal */
export async function waitForView(page: Page, expectedTotal: number): Promise<void> {
  await expect
    .poll(
      async () => {
        const p = await lastProbe(page)
        return { state: p.gridState, total: p.statusTotal }
      },
      { timeout: 15_000 },
    )
    .toMatchObject({ state: 'content', total: expectedTotal })
}

/**
 * 逐帧不变量（内容区）：
 *   - 不允许崩进错误边界
 *   - 不允许出现空态帧
 *   - 不允许出现「content 但 0 格」的空白帧
 */
export function assertNoBlankOrEmptyFrames(frames: ProbeFrame[]): void {
  const trace = frames.map((f) => `${f.gridState}/${f.gridItems}@${Math.round(f.ts)}`).join(' ')
  expect(frames.filter((f) => f.crashed).length, `crashed: ${trace}`).toBe(0)
  expect(frames.map((f) => f.gridState), trace).not.toContain('empty')
  for (const f of frames.filter((x) => x.gridState === 'content')) {
    expect(f.gridItems, `blank content frame: ${trace}`).toBeGreaterThan(0)
  }
}

/** 断言当前没有渲染异常（界面未被错误边界替换） */
export async function expectNoRenderCrash(page: Page): Promise<void> {
  await expect(page.getByText('界面渲染出错')).toHaveCount(0)
}
