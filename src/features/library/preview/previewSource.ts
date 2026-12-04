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

import { convertFileSrc } from '@tauri-apps/api/core'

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
 * 将磁盘文件路径转换为可直接用于 <img src> 的 URL。
 */
export function filePathToPreviewUrl(filePath: string): string {
  return convertFileSrc(filePath)
}
