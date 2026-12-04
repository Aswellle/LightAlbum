/**
 * @file src/features/library/grid/usePhotoInteraction.ts
 * @description 网格格子的交互控制器：长按、拖拽框选、单击/双击、预览入口。
 *
 * 拖拽会话使用 pointerId + setPointerCapture：指针移出原格子后仍能收到
 * pointermove，通过 elementFromPoint 找到经过的格子，避免依赖 pointerenter
 * （捕获后 pointerenter 不会在其他格子上触发）。
 */

import { useCallback, useRef } from 'react'
import {
  useSelectionStore,
  selectIsSelectionMode,
  selectIsDragSelecting,
} from '@/stores/selectionStore'

interface OpenPreview {
  (photoId: string, orderedIds: string[], sourceRect?: DOMRect): void
}

interface UsePhotoInteractionOptions {
  photoId: string
  allIds: string[]
  elementRef: React.RefObject<HTMLDivElement | null>
  openOnDoubleClick: boolean
  openPreview: OpenPreview
}

export interface PhotoInteraction {
  handlePointerDown: (e: React.PointerEvent<HTMLDivElement>) => void
  handlePointerMove: (e: React.PointerEvent<HTMLDivElement>) => void
  handlePointerUp: () => void
  handlePointerEnter: () => void
  handleClick: (e: React.MouseEvent) => void
  cancelLongPress: () => void
}

export function usePhotoInteraction({
  photoId,
  allIds,
  elementRef,
  openOnDoubleClick,
  openPreview,
}: UsePhotoInteractionOptions): PhotoInteraction {
  const isSelectionMode = useSelectionStore(selectIsSelectionMode)
  const isDragSelecting = useSelectionStore(selectIsDragSelecting)

  const select = useSelectionStore((s) => s.select)
  const toggle = useSelectionStore((s) => s.toggle)
  const rangeSelect = useSelectionStore((s) => s.rangeSelect)
  const enterSelection = useSelectionStore((s) => s.enterSelectionMode)
  const beginDragSelect = useSelectionStore((s) => s.beginDragSelect)
  const dragSelectOver = useSelectionStore((s) => s.dragSelectOver)
  const endDragSelect = useSelectionStore((s) => s.endDragSelect)
  const armPointerGesture = useSelectionStore((s) => s.armPointerGesture)
  const disarmPointerGesture = useSelectionStore((s) => s.disarmPointerGesture)
  const tryBeginDragSelect = useSelectionStore((s) => s.tryBeginDragSelect)
  const consumeDragStarted = useSelectionStore((s) => s.consumeDragStarted)

  const longPressTimer = useRef<ReturnType<typeof setTimeout> | null>(null)
  const isLongPressed = useRef(false)
  const pointerIdRef = useRef<number | null>(null)
  const clickTimeRef = useRef(0)

  const cancelLongPress = useCallback(() => {
    if (longPressTimer.current) {
      clearTimeout(longPressTimer.current)
      longPressTimer.current = null
    }
  }, [])

  const releaseCapture = useCallback(() => {
    const element = elementRef.current
    const pointerId = pointerIdRef.current
    if (element && pointerId != null && element.hasPointerCapture(pointerId)) {
      element.releasePointerCapture(pointerId)
    }
    pointerIdRef.current = null
  }, [elementRef])

  const handlePointerDown = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (e.button !== 0) return

      isLongPressed.current = false
      pointerIdRef.current = e.pointerId
      // 捕获后指针移出格子仍能收到 move/up；经过的格子由 pointermove 计算。
      try {
        e.currentTarget.setPointerCapture(e.pointerId)
      } catch {
        // 某些合成事件/旧 WebView 不支持捕获，退化为 pointerenter 路径
      }

      if (isSelectionMode) {
        // 不在此处 beginDragSelect：纯单击由 click 的 toggle 处理。
        armPointerGesture()
        return
      }

      // 非选择模式：500ms 长按 → 进入选择模式 + 开始拖拽框选
      longPressTimer.current = setTimeout(() => {
        isLongPressed.current = true
        enterSelection()
        select(photoId)
        beginDragSelect(photoId)
        if ('vibrate' in navigator) navigator.vibrate(10)
      }, 500)
    },
    [
      isSelectionMode,
      photoId,
      enterSelection,
      select,
      beginDragSelect,
      armPointerGesture,
    ],
  )

  const handlePointerMove = useCallback(
    (e: React.PointerEvent<HTMLDivElement>) => {
      if (pointerIdRef.current !== e.pointerId) return

      const store = useSelectionStore.getState()
      if (!store.isDragSelecting && !store.pointerHeld) return

      const target = document
        .elementFromPoint(e.clientX, e.clientY)
        ?.closest<HTMLElement>('[data-photo-id]')
      const targetId = target?.dataset.photoId
      if (!targetId) return

      if (store.isDragSelecting) {
        if (targetId !== photoId) dragSelectOver(targetId)
      } else if (targetId !== photoId) {
        // 选择模式下按下后第一次移入其他格子：真正开始拖拽
        tryBeginDragSelect(targetId)
      }
    },
    [photoId, dragSelectOver, tryBeginDragSelect],
  )

  const handlePointerUp = useCallback(() => {
    releaseCapture()
    disarmPointerGesture()
    cancelLongPress()
    endDragSelect()
  }, [releaseCapture, disarmPointerGesture, cancelLongPress, endDragSelect])

  const handlePointerEnter = useCallback(() => {
    if (isDragSelecting) {
      dragSelectOver(photoId)
      return
    }
    // 未捕获指针时的兜底路径；未按下时该 action 是 no-op
    tryBeginDragSelect(photoId)
  }, [isDragSelecting, photoId, dragSelectOver, tryBeginDragSelect])

  const handleClick = useCallback(
    (e: React.MouseEvent) => {
      e.stopPropagation()

      // 长按已触发：忽略随后的 click 事件
      if (isLongPressed.current) {
        isLongPressed.current = false
        return
      }

      cancelLongPress()

      // 选择模式下：单击 → toggle / Shift+单击 → rangeSelect（不进入预览）
      if (isSelectionMode) {
        if (consumeDragStarted()) {
          // 本次交互发生了跨格拖拽：拖拽已更新了选中集合，不再 toggle
          return
        }
        if (e.shiftKey) {
          rangeSelect(photoId, allIds)
        } else {
          toggle(photoId)
        }
        return
      }

      // 正常模式：双击 → 预览，修饰键 → 选中
      const now = Date.now()
      const isDoubleClick = now - clickTimeRef.current < 300
      clickTimeRef.current = now

      if (isDoubleClick) {
        if (openOnDoubleClick) {
          openPreview(photoId, allIds, elementRef.current?.getBoundingClientRect())
        }
        return
      }

      if (e.shiftKey) {
        rangeSelect(photoId, allIds)
      } else if (e.ctrlKey || e.metaKey) {
        toggle(photoId)
      } else {
        select(photoId)
        if (!openOnDoubleClick) {
          openPreview(photoId, allIds, elementRef.current?.getBoundingClientRect())
        }
      }
    },
    [
      photoId,
      allIds,
      isSelectionMode,
      consumeDragStarted,
      select,
      toggle,
      rangeSelect,
      openPreview,
      cancelLongPress,
      openOnDoubleClick,
      elementRef,
    ],
  )

  return {
    handlePointerDown,
    handlePointerMove,
    handlePointerUp,
    handlePointerEnter,
    handleClick,
    cancelLongPress,
  }
}
