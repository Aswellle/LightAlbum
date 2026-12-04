// src/__tests__/stores/selectionStore.test.ts
import { beforeEach, describe, expect, it } from 'vitest'
import { useSelectionStore } from '@/stores/selectionStore'

beforeEach(() => {
  useSelectionStore.getState().reset()
})

describe('选择模式手势会话', () => {
  it('按下后移入其他格子才开始拖拽，并在 click 中消费拖拽标志', () => {
    const store = useSelectionStore.getState()
    store.armPointerGesture()

    // 纯按下不会立即选中（避免与 click 的 toggle 相反）
    expect(useSelectionStore.getState().selectedIds.size).toBe(0)

    useSelectionStore.getState().tryBeginDragSelect('a')
    const dragging = useSelectionStore.getState()
    expect(dragging.pointerHeld).toBe(false)
    expect(dragging.isDragSelecting).toBe(true)
    expect(dragging.selectedIds.has('a')).toBe(true)

    expect(useSelectionStore.getState().consumeDragStarted()).toBe(true)
    expect(useSelectionStore.getState().consumeDragStarted()).toBe(false)
  })

  it('未按下时 pointerEnter 不会开始拖拽', () => {
    useSelectionStore.getState().tryBeginDragSelect('a')
    const state = useSelectionStore.getState()
    expect(state.isDragSelecting).toBe(false)
    expect(state.selectedIds.size).toBe(0)
  })

  it('松开指针清除按压标志，但保留拖拽标志供 click 消费', () => {
    const store = useSelectionStore.getState()
    store.armPointerGesture()
    useSelectionStore.getState().tryBeginDragSelect('a')
    useSelectionStore.getState().disarmPointerGesture()
    useSelectionStore.getState().endDragSelect()

    expect(useSelectionStore.getState().pointerHeld).toBe(false)
    expect(useSelectionStore.getState().isDragSelecting).toBe(false)
    expect(useSelectionStore.getState().consumeDragStarted()).toBe(true)
  })

  it('Shift 范围选择按 orderedIds 顺序取区间', () => {
    const allIds = ['a', 'b', 'c', 'd']
    useSelectionStore.getState().select('b')
    useSelectionStore.getState().rangeSelect('d', allIds)

    expect([...useSelectionStore.getState().selectedIds].sort()).toEqual(['b', 'c', 'd'])
  })

  it('退出选择模式会清理手势状态', () => {
    const store = useSelectionStore.getState()
    store.enterSelectionMode()
    useSelectionStore.getState().armPointerGesture()
    useSelectionStore.getState().exitSelectionMode()

    const state = useSelectionStore.getState()
    expect(state.pointerHeld).toBe(false)
    expect(state.dragStartedAt).toBeNull()
    expect(state.isDragSelecting).toBe(false)
  })
})
