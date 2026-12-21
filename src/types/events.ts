/**
 * @file src/types/events.ts
 * @description Tauri event payload types and TAURI_EVENTS constants (CQ-L1).
 */

import type { ScanProgress } from './photo'
import type { Photo } from './photo'
import type { OcrStatusPayload } from './ocr'

export interface ScanStartedPayload   { folder: string; taskId: string }
export type ScanProgressPayload       = ScanProgress
export interface ScanCompletedPayload {
  folder: string
  totalNew: number
  totalUpdated: number
  durationMs: number
  /** 扫描完成后图库数据版本；无变化时与上一个事件相同 */
  revision?: number
  /** 读取失败的目录或文件数；大于 0 表示这次扫描不完整 */
  errors?: number
  /** 扫描被取消：totalNew / totalUpdated 只统计到取消为止 */
  cancelled?: boolean
}
export interface ScanErrorPayload     { path: string; error: string }
export interface ThumbReadyPayload    { photoId: string; size: 's' | 'm' | 'l' | 'xl' }
export interface ThumbFailedPayload   { photoId: string; size: 's' | 'm' | 'l' | 'xl'; error?: string }
export interface ThumbBatchDonePayload { count: number; remaining: number }

/**
 * Phase-A：统一为数组格式。
 * Rust 侧两条 emit 路径均已修改为 string[] 格式。
 */
export interface LibraryChangedPayload {
  added:    string[]
  modified: string[]
  removed:  string[]
  /** 本批变化后的图库数据版本 */
  revision?: number
  /** 真实变化数量；变化很多时上面对应的数组只带前一部分路径 */
  addedCount?: number
  modifiedCount?: number
  removedCount?: number
  /** 有一批不能公开明细的变化（私密相册照片）：刷新当前视图，但不提供路径/数量 */
  refresh?: boolean
}

export interface PhotoUpdatedPayload {
  photoId: string
  fields: Array<keyof Photo>
  /** 新字段值；存在时前端直接 patch 实体，不再整表失效 */
  patch?: Record<string, unknown>
}
export interface AlbumUpdatedPayload  { albumId: string; action: 'created' | 'deleted' | 'renamed' | 'photos_added' | 'photos_removed' | 'cover_changed' }

/** 导出进度：每完成一张照片 emit 一次（current = 文件名） */
export interface ExportProgressPayload { done: number; total: number; current: string }

export interface TauriEventMap {
  'ocr:status':      OcrStatusPayload
  'scan:started':    ScanStartedPayload
  'scan:progress':   ScanProgressPayload
  'scan:completed':  ScanCompletedPayload
  'scan:error':      ScanErrorPayload
  'thumb:ready':     ThumbReadyPayload
  'thumb:failed':    ThumbFailedPayload
  'thumb:batch_done': ThumbBatchDonePayload
  'library:changed': LibraryChangedPayload
  'photo:updated':   PhotoUpdatedPayload
  'album:updated':   AlbumUpdatedPayload
  'export:progress': ExportProgressPayload
}

/** CQ-L1: Typed constants for all Tauri event names — avoids stringly-typed event subscriptions. */
export const TAURI_EVENTS = {
  OCR_STATUS:      'ocr:status',
  SCAN_STARTED:    'scan:started',
  SCAN_PROGRESS:   'scan:progress',
  SCAN_COMPLETED:  'scan:completed',
  SCAN_ERROR:      'scan:error',
  THUMB_READY:     'thumb:ready',
  THUMB_FAILED:    'thumb:failed',
  THUMB_BATCH_DONE:'thumb:batch_done',
  LIBRARY_CHANGED: 'library:changed',
  PHOTO_UPDATED:   'photo:updated',
  ALBUM_UPDATED:   'album:updated',
} as const satisfies Record<string, keyof TauriEventMap>
