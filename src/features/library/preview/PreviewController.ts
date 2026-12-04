/**
 * @file src/features/library/preview/PreviewController.ts
 * @description V2 预览控制器 — 大图预览的唯一状态机
 *
 * 职责：
 *   - 打开/关闭/左右切换/胶片条跳转
 *   - 飞入动画所需的 sourceRect / openedAt / direction
 *   - 信息面板、胶片条、自动隐藏 UI 的开关状态
 *   - 渐进式图源（thumbnail → preview → original）与加载阶段
 *   - 缩放/平移状态（手势与工具栏共用）
 *
 * 与旧 previewStore 的差异：
 *   - 字段名与 domain 对齐（photoId / orderedIds / index）
 *   - 左右切换不循环（到边界即停止，与 selectHasNext / selectHasPrev 一致）
 *   - source / loadingStage 纳入状态机，预览图源切换不再由组件各自维护
 */

import { create } from 'zustand'
import type { PreviewSource } from './previewSource'

export type PreviewLoadingStage = 'none' | 'placeholder' | 'preview' | 'original'

/** 网格格子的视口矩形 —— 飞入/飞出动画的起点（见 ADR-007） */
export interface SourceRect {
  x: number
  y: number
  width: number
  height: number
}

export interface PreviewState {
  // ── 会话状态 ──
  isOpen: boolean
  photoId: string | null
  orderedIds: string[]
  index: number

  // ── 动画 / 布局 ──
  sourceRect: SourceRect | null
  openedAt: number
  direction: number

  // ── UI 状态 ──
  isExifOpen: boolean
  isFilmstripVisible: boolean
  isUiHidden: boolean

  // ── 图源 ──
  source: PreviewSource | null
  loadingStage: PreviewLoadingStage

  // ── 缩放 ──
  scale: number
  offset: { x: number; y: number }

  // ── 操作 ──
  open: (photoId: string, orderedIds: string[], rect?: SourceRect | null) => void
  close: () => void
  next: () => void
  prev: () => void
  goTo: (index: number) => void

  toggleExif: () => void
  setFilmstripVisible: (visible: boolean) => void
  setUiHidden: (hidden: boolean) => void

  setSource: (source: PreviewSource | null) => void
  setLoadingStage: (stage: PreviewLoadingStage) => void

  setScale: (scale: number) => void
  setOffset: (offset: { x: number; y: number }) => void
  setTransform: (scale: number, offset: { x: number; y: number }) => void
  zoomIn: () => void
  zoomOut: () => void
  resetZoom: () => void
}

const MIN_SCALE = 1
const MAX_SCALE = 4
const ZOOM_STEP = 1.25

function clampScale(scale: number): number {
  return Math.max(MIN_SCALE, Math.min(MAX_SCALE, scale))
}

/**
 * 纯数据初始状态（不含 action），供测试与显式重置使用。
 */
export const PREVIEW_INITIAL_STATE = {
  isOpen: false,
  photoId: null as string | null,
  orderedIds: [] as string[],
  index: 0,
  sourceRect: null as SourceRect | null,
  openedAt: 0,
  direction: 0,
  isExifOpen: false,
  isFilmstripVisible: true,
  isUiHidden: false,
  source: null as PreviewSource | null,
  loadingStage: 'none' as PreviewLoadingStage,
  scale: 1,
  offset: { x: 0, y: 0 },
}

export const usePreviewController = create<PreviewState>()((set, get) => ({
  ...PREVIEW_INITIAL_STATE,

  open: (photoId, orderedIds, rect) => {
    const idx = orderedIds.indexOf(photoId)
    set({
      isOpen: true,
      photoId,
      orderedIds,
      index: idx >= 0 ? idx : 0,
      sourceRect: rect ?? null,
      openedAt: performance.now(),
      direction: 0,
      isExifOpen: false,
      isUiHidden: false,
      source: null,
      loadingStage: 'placeholder',
      scale: 1,
      offset: { x: 0, y: 0 },
    })
  },

  close: () => set({
    isOpen: false,
    isExifOpen: false,
    isUiHidden: false,
    // photoId / orderedIds / source / sourceRect / direction 保留到退出动画结束：
    // PhotoPreview 在 AnimatePresence 中仍会渲染最后一帧并执行回飞。
  }),

  next: () => {
    const { orderedIds, index } = get()
    const nextIndex = index + 1
    if (nextIndex >= orderedIds.length) return
    const nextId = orderedIds[nextIndex]
    if (!nextId) return

    set({
      photoId: nextId,
      index: nextIndex,
      direction: 1,
      source: null,
      loadingStage: 'placeholder',
      isUiHidden: false,
      scale: 1,
      offset: { x: 0, y: 0 },
    })
  },

  prev: () => {
    const { orderedIds, index } = get()
    const prevIndex = index - 1
    if (prevIndex < 0) return
    const prevId = orderedIds[prevIndex]
    if (!prevId) return

    set({
      photoId: prevId,
      index: prevIndex,
      direction: -1,
      source: null,
      loadingStage: 'placeholder',
      isUiHidden: false,
      scale: 1,
      offset: { x: 0, y: 0 },
    })
  },

  goTo: (index) => {
    const { orderedIds, index: currentIndex } = get()
    if (index < 0 || index >= orderedIds.length) return
    const id = orderedIds[index]
    if (!id) return

    set({
      photoId: id,
      index,
      direction: index > currentIndex ? 1 : index < currentIndex ? -1 : 0,
      source: null,
      loadingStage: 'placeholder',
      isUiHidden: false,
      scale: 1,
      offset: { x: 0, y: 0 },
    })
  },

  toggleExif: () => set((s) => ({ isExifOpen: !s.isExifOpen })),

  setFilmstripVisible: (isFilmstripVisible) => set({ isFilmstripVisible }),

  setUiHidden: (isUiHidden) => set({ isUiHidden }),

  setSource: (source) => set({ source }),

  setLoadingStage: (loadingStage) => set({ loadingStage }),

  setScale: (scale) => set({ scale: clampScale(scale) }),

  setOffset: (offset) => set({ offset: { ...offset } }),

  setTransform: (scale, offset) =>
    set({ scale: clampScale(scale), offset: { ...offset } }),

  zoomIn: () => {
    const { scale } = get()
    set({ scale: clampScale(scale * ZOOM_STEP) })
  },

  zoomOut: () => {
    const { scale } = get()
    set({ scale: clampScale(scale / ZOOM_STEP) })
  },

  resetZoom: () => set({ scale: 1, offset: { x: 0, y: 0 } }),
}))

// ─────────────────────────────────────────────────────────
//  选择器
// ─────────────────────────────────────────────────────────

export const selectIsPreviewOpen = (s: PreviewState) => s.isOpen
export const selectCurrentPhotoId = (s: PreviewState) => s.photoId
export const selectPhotoIds = (s: PreviewState) => s.orderedIds
export const selectCurrentIndex = (s: PreviewState) => s.index
export const selectDirection = (s: PreviewState) => s.direction
export const selectIsExifOpen = (s: PreviewState) => s.isExifOpen
export const selectIsFilmstrip = (s: PreviewState) => s.isFilmstripVisible
export const selectIsUiHidden = (s: PreviewState) => s.isUiHidden
export const selectHasNext = (s: PreviewState) => s.index < s.orderedIds.length - 1
export const selectHasPrev = (s: PreviewState) => s.index > 0
export const selectTotal = (s: PreviewState) => s.orderedIds.length
export const selectPreviewSource = (s: PreviewState) => s.source
export const selectLoadingStage = (s: PreviewState) => s.loadingStage
export const selectPreviewScale = (s: PreviewState) => s.scale
export const selectPreviewOffset = (s: PreviewState) => s.offset
