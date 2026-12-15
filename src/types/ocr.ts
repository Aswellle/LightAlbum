/**
 * @file src/types/ocr.ts
 * @description 本地 OCR 图片文字搜索的 IPC 类型（与 Rust camelCase 对齐）。
 */

export type OcrModelState =
  | { state: 'missing' }
  | { state: 'downloading'; downloaded: number; total: number }
  | { state: 'installed' }
  | { state: 'error'; message: string }

export interface OcrCounts {
  pending: number
  processing: number
  done: number
  empty: number
  unsupported: number
  failed: number
  totalPhotos: number
}

export interface OcrStatus {
  enabled: boolean
  paused: boolean
  model: OcrModelState
  counts: OcrCounts
  engine: string
  maxImageSide: number
}

export interface OcrSnippet {
  photoId: string
  fileName: string
  snippet: string
}

/** 搜索框的检索范围：文件信息 / 图片文字 / 全部 */
export type SearchScope = 'all' | 'file' | 'image_text'

/** OCR 事件载荷与 `ocr_status` 返回值一致 */
export type OcrStatusPayload = OcrStatus
