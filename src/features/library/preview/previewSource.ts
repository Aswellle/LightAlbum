/**
 * @file src/features/library/preview/previewSource.ts
 * @description V2 预览源解析 — M 缩略图 → L/XL → original 渐进加载
 *
 * 打开预览的目标不是等待原图加载，而是：
 *   → <100ms 已有 M 缩略图立即出现
 *   → L/XL 渐进替换
 *   → 高质量细节完成
 *
 * 用户主观感受应该是"一直有东西可看"。
 */


export type PreviewSource =
  | {
      kind: 'thumbnail'
      size: 'm'
      url: string
    }
  | {
      kind: 'preview'
      size: 'l' | 'xl'
      url: string
    }
  | {
      kind: 'original'
      url: string
    }

/** 当前可用的各级图源 URL（未就绪为 null） */
export interface PreviewSourceUrls {
  /** M 缩略图（网格里通常已缓存，进入预览即可显示） */
  thumbnailM: string | null
  /** L 预览图（1600px，按需生成） */
  previewL?: string | null
  /** XL 预览图（预留） */
  previewXL?: string | null
  /**
   * 原图 URL。只有确认能展示时才传入（例如 onLoad 完成之后），
   * 否则会在原图尚未解码时提前切走底图。
   */
  original: string | null
}

/**
 * 从可用图源中选择质量最高的一级。
 *
 * 优先级：original > XL > L > M。调用方在 URL 就绪时重新调用即可，
 * 不需要自己维护「上一级是什么」。
 */
export function resolvePreviewSource(urls: PreviewSourceUrls): PreviewSource | null {
  if (urls.original) {
    return { kind: 'original', url: urls.original }
  }
  if (urls.previewXL) {
    return { kind: 'preview', size: 'xl', url: urls.previewXL }
  }
  if (urls.previewL) {
    return { kind: 'preview', size: 'l', url: urls.previewL }
  }
  if (urls.thumbnailM) {
    return { kind: 'thumbnail', size: 'm', url: urls.thumbnailM }
  }
  return null
}

/**
 * WebView 不能直接解码的格式。
 *
 * HEIC/HEIF（HEVC）在 WebView2 中没有稳定解码器；TIFF 也不被 Chromium 支持；
 * 相机 RAW（CR2/CR3/NEF/ARW/DNG/ORF/RW2/RAF）更不可能由 <img> 直接显示。
 * 这些格式必须使用后端生成的 L 预览图，而不是 original 资产 URL。
 */
const ORIGINAL_PREVIEW_UNSUPPORTED = new Set([
  'heic',
  'heif',
  'tiff',
  'tif',
  'cr2',
  'cr3',
  'nef',
  'arw',
  'dng',
  'orf',
  'rw2',
  'raf',
])

/**
 * 该格式能否由 WebView 直接用原图 URL 显示。
 *
 * 返回 false 时调用方应把 original 传为 null，让 resolvePreviewSource
 * 落到 L（1600px）预览图，避免渲染一张必然失败的原图。
 */
export function supportsOriginalPreview(
  format: string | null | undefined,
  fileName?: string | null,
): boolean {
  // 旧版本导入的 HEIC/RAW 行 format 可能是 'unknown'，用扩展名兜底。
  const ext = fileName?.split('.').pop()?.toLowerCase()
  if (ext && ORIGINAL_PREVIEW_UNSUPPORTED.has(ext)) return false
  if (!format) return true
  return !ORIGINAL_PREVIEW_UNSUPPORTED.has(format.toLowerCase())
}

/**
 * 原图只在用户放大到超过适配尺寸后才加载。
 *
 * 打开预览时先用 M / L 立即出图；50MB 的原始文件不应该在用户只是
 * 快速翻看时被读入内存。`scale > 1.01` 允许 1% 的浮点误差。
 */
export const ORIGINAL_ZOOM_THRESHOLD = 1.01

export function shouldLoadOriginal(scale: number, canUseOriginal: boolean): boolean {
  return canUseOriginal && scale > ORIGINAL_ZOOM_THRESHOLD
}

/**
 * 原图 URL 的查询键。
 *
 * S-01：原图不再能由磁盘路径直接拼出 `asset://` URL（asset 协议已不再授权
 * 图库目录），必须由后端签发绑定 photo_id 的资源能力 URL。
 */
export const originalAssetQueryKey = (photoId: string) =>
  ['photo-asset', photoId] as const
