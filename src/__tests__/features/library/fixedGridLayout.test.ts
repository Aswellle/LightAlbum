// src/__tests__/features/library/fixedGridLayout.test.ts
import { describe, expect, it } from 'vitest'
import {
  createFixedGridIndex,
  computeVisibleRows,
} from '@/features/library/layout/fixedGridLayout'
import type { SectionMeta } from '@/domain/photo/photoTypes'

const CONFIG = { columns: 5, itemSize: 100, gap: 4 }

// 两个分组：10 张（2 行）+ 3 张（1 行）
const SECTIONS: SectionMeta[] = [
  { key: '2025-03', label: '2025年3月', start: 0, count: 10 },
  { key: '2025-02', label: '2025年2月', start: 10, count: 3 },
]

describe('createFixedGridIndex', () => {
  it('空分组不产生行或高度', () => {
    const index = createFixedGridIndex([], CONFIG)
    expect(index.totalRows).toBe(0)
    expect(index.totalHeight).toBe(0)
    expect(computeVisibleRows(index, 0, 800, 3)).toEqual([])
  })

  it('行高与总高度与 VirtualPhotoGrid 的几何一致', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)

    // 照片行自身高 = itemSize + gap，行间再留一个 gap
    expect(index.rowHeight).toBe(104)
    expect(index.headerHeight).toBe(44)

    // 分组1：44 + 2×104 + 1×4 = 256
    // 分组2：44 + 1×104 = 148
    expect(index.totalHeight).toBe(404)
    // 1 header + 2 photo rows + 1 header + 1 photo row
    expect(index.totalRows).toBe(5)
  })

  it('行顶部偏移按「分组头 + 行步进」累计', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)

    expect(index.getRowTop(0)).toBe(0)   // 分组1 标题
    expect(index.getRowTop(1)).toBe(44)
    expect(index.getRowTop(2)).toBe(152) // 44 + (104 + 4)
    expect(index.getRowTop(3)).toBe(256) // 分组2 标题
    expect(index.getRowTop(4)).toBe(300)
  })

  it('分组标题行与照片行的类型判断正确', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)

    expect(index.isHeaderRow(0)).toBe(true)
    expect(index.isHeaderRow(1)).toBe(false)
    expect(index.isHeaderRow(2)).toBe(false)
    expect(index.isHeaderRow(3)).toBe(true)
    expect(index.isHeaderRow(4)).toBe(false)
  })

  it('照片行返回正确的 orderedIds 区间', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)

    expect(index.getRowPhotoRange(0)).toEqual({ start: 0, end: 10 })
    expect(index.getRowPhotoRange(1)).toEqual({ start: 0, end: 5 })
    expect(index.getRowPhotoRange(2)).toEqual({ start: 5, end: 10 })
    expect(index.getRowPhotoRange(3)).toEqual({ start: 10, end: 13 })
    expect(index.getRowPhotoRange(4)).toEqual({ start: 10, end: 13 })
  })

  it('分组信息仅对照片行返回', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)
    expect(index.getSectionAtRow(1)).toEqual({ key: '2025-03', label: '2025年3月' })
    expect(index.getSectionAtRow(4)).toEqual({ key: '2025-02', label: '2025年2月' })
  })
})

describe('computeVisibleRows', () => {
  it('视口从顶部开始时可覆盖首屏行并带 overscan', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)
    const rows = computeVisibleRows(index, 0, 400, 0)

    expect(rows.map((r) => r.rowIndex)).toEqual([0, 1, 2, 3, 4])
    expect(rows[0]?.top).toBe(0)
    expect(rows[0]?.height).toBe(44)
    expect(rows[1]?.height).toBe(104)
  })

  it('滚动到分组交界处时只返回视口附近的行', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)
    const rows = computeVisibleRows(index, 160, 100, 0)

    expect(rows.map((r) => r.rowIndex)).toEqual([2, 3])
  })

  it('overscan 行数不会越过首尾', () => {
    const index = createFixedGridIndex(SECTIONS, CONFIG)

    const top = computeVisibleRows(index, 0, 50, 3)
    expect(top[0]?.rowIndex).toBe(0)

    const bottom = computeVisibleRows(index, 400, 100, 3)
    expect(bottom[bottom.length - 1]?.rowIndex).toBe(index.totalRows - 1)
  })
})
