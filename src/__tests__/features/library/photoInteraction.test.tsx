// src/__tests__/features/library/photoInteraction.test.tsx
import { act, renderHook } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { usePhotoInteraction } from '@/features/library/grid/usePhotoInteraction'
import { useSelectionStore } from '@/stores/selectionStore'

beforeEach(() => {
  useSelectionStore.getState().reset()
  vi.restoreAllMocks()
})

function pointerEvent(pointerId: number) {
  const currentTarget = document.createElement('div')
  Object.assign(currentTarget, {
    setPointerCapture: vi.fn(),
    hasPointerCapture: vi.fn(() => true),
    releasePointerCapture: vi.fn(),
  })
  return {
    button: 0,
    pointerId,
    currentTarget,
    clientX: 0,
    clientY: 0,
  } as unknown as React.PointerEvent<HTMLDivElement>
}

describe('usePhotoInteraction 拖拽会话', () => {
  it('按下后移入其他格子才进入拖拽，并选中经过的格子', () => {
    const elementRef = { current: document.createElement('div') }
    const openPreview = vi.fn()
    const { result } = renderHook(() =>
      usePhotoInteraction({
        photoId: 'a',
        allIds: ['a', 'b', 'c'],
        elementRef,
        openOnDoubleClick: false,
        openPreview,
      }),
    )

    act(() => useSelectionStore.getState().enterSelectionMode())
    act(() => result.current.handlePointerDown(pointerEvent(7)))

    const target = document.createElement('div')
    target.dataset.photoId = 'b'
    Object.defineProperty(document, 'elementFromPoint', {
      configurable: true,
      value: vi.fn(() => target),
    })

    act(() =>
      result.current.handlePointerMove({
        pointerId: 7,
        clientX: 10,
        clientY: 10,
      } as unknown as React.PointerEvent<HTMLDivElement>),
    )

    const state = useSelectionStore.getState()
    expect(state.isDragSelecting).toBe(true)
    expect(state.selectedIds.has('b')).toBe(true)
  })

  it('pointerId 不匹配时忽略移动事件', () => {
    const elementRef = { current: document.createElement('div') }
    const { result } = renderHook(() =>
      usePhotoInteraction({
        photoId: 'a',
        allIds: ['a', 'b'],
        elementRef,
        openOnDoubleClick: false,
        openPreview: vi.fn(),
      }),
    )

    act(() => useSelectionStore.getState().enterSelectionMode())
    act(() => result.current.handlePointerDown(pointerEvent(7)))
    act(() =>
      result.current.handlePointerMove({
        pointerId: 8,
        clientX: 10,
        clientY: 10,
      } as unknown as React.PointerEvent<HTMLDivElement>),
    )

    expect(useSelectionStore.getState().isDragSelecting).toBe(false)
  })
})
