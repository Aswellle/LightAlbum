// src/__tests__/features/library/waterfallLayout.test.ts
import { describe, expect, it } from 'vitest'
import {
  buildWaterfallLayout,
  appendWaterfallLayout,
} from '@/features/library/layout/waterfallLayout'
import {
  queryVisibleWaterfallItems,
  findCenterWaterfallItem,
} from '@/features/library/layout/spatialIndex'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

const CONFIG = { columnCount: 2, columnWidth: 100, gap: 10 }

function entity(id: string, width: number, height: number): PhotoEntity {
  return {
    id,
    fileName: `${id}.jpg`,
    width,
    height,
    orientation: 1,
    createdAt: '2025-03-01T00:00:00Z',
    isFavorite: false,
    isDeleted: false,
    thumbnailS: null,
    thumbnailM: null,
    format: 'jpeg',
    folderPath: '/photos',
  }
}

const ENTITIES: Record<string, PhotoEntity> = {
  a: entity('a', 100, 100), // 高 100
  b: entity('b', 200, 100), // 高 50
  c: entity('c', 100, 200), // 高 200
}

function lookup(id: string): PhotoEntity | undefined {
  return ENTITIES[id]
}

describe('buildWaterfallLayout', () => {
  it('按最短列贪心放置，并记录全局索引', () => {
    const state = buildWaterfallLayout(['a', 'b', 'c'], lookup, CONFIG)

    expect(state.count).toBe(3)

    // a → 列0；b → 列1；c → 列1（高度最低）
    expect(Array.from(state.x.slice(0, 3))).toEqual([10, 120, 120])
    expect(Array.from(state.y.slice(0, 3))).toEqual([10, 10, 70])
    expect(Array.from(state.height.slice(0, 3))).toEqual([100, 50, 200])

    expect(Array.from(state.globalIndex.slice(0, 3))).toEqual([0, 1, 2])

    // 列高：列0 = 10 + 100 + 10 = 120；列1 = 10 + 50 + 10 + 200 + 10 = 280
    expect(state.totalHeight).toBe(280)
  })

  it('跳过实体缺失的 id 时，全局索引仍然指向 orderedIds 的正确位置', () => {
    const state = buildWaterfallLayout(['a', 'missing', 'b'], lookup, CONFIG)

    expect(state.count).toBe(2)
    expect(Array.from(state.globalIndex.slice(0, 2))).toEqual([0, 2])

    const items = queryVisibleWaterfallItems(state, 0, 1000)
    expect(items.map((item) => item.index).sort((x, y) => x - y)).toEqual([0, 2])
  })

  it('空集合返回空布局', () => {
    const state = buildWaterfallLayout([], lookup, CONFIG)
    expect(state.count).toBe(0)
    expect(state.totalHeight).toBe(0)
    expect(queryVisibleWaterfallItems(state, 0, 800)).toEqual([])
  })
})

describe('appendWaterfallLayout', () => {
  it('增量追加与一次性构建产生相同几何', () => {
    const full = buildWaterfallLayout(['a', 'b', 'c'], lookup, CONFIG)

    const first = buildWaterfallLayout(['a', 'b'], lookup, CONFIG)
    const appended = appendWaterfallLayout(first, ['c'], lookup, 2)

    expect(Array.from(appended.x.slice(0, 3))).toEqual(Array.from(full.x.slice(0, 3)))
    expect(Array.from(appended.y.slice(0, 3))).toEqual(Array.from(full.y.slice(0, 3)))
    expect(Array.from(appended.height.slice(0, 3))).toEqual(
      Array.from(full.height.slice(0, 3)),
    )
    expect(Array.from(appended.globalIndex.slice(0, 3))).toEqual([0, 1, 2])
    expect(appended.totalHeight).toBe(full.totalHeight)
  })

  it('追加时使用 baseIndex 标记新增项的全局位置', () => {
    const state = buildWaterfallLayout(['a'], lookup, CONFIG)
    const appended = appendWaterfallLayout(state, ['b', 'c'], lookup, 10)

    expect(Array.from(appended.globalIndex.slice(0, 3))).toEqual([0, 10, 11])
  })
})

describe('queryVisibleWaterfallItems', () => {
  it('视口查询只返回 overscan 窗口内的项', () => {
    const state = buildWaterfallLayout(['a', 'b', 'c'], lookup, CONFIG)

    // 视口在 y=0 附近，overscan 600 → 三项都可见
    expect(queryVisibleWaterfallItems(state, 0, 50).length).toBe(3)

    // 把视口放到很远的下方，全部项都在 overscan 之上
    expect(queryVisibleWaterfallItems(state, 5000, 50).length).toBe(0)
  })
})

describe('findCenterWaterfallItem', () => {
  const items = [
    { photoId: 'a', x: 10, y: 10, width: 100, height: 100, index: 0, columnIndex: 0 },
    { photoId: 'b', x: 120, y: 10, width: 100, height: 50, index: 1, columnIndex: 1 },
    { photoId: 'c', x: 120, y: 70, width: 100, height: 200, index: 2, columnIndex: 1 },
  ]

  it('返回视口垂直中心最近的项', () => {
    // 视口 [60, 140]，中心 100 → c 的中心 170 距离 70；a 中心 60 距离 40；b 中心 35 距离 65
    expect(findCenterWaterfallItem(items, 60, 80)?.photoId).toBe('a')

    // 视口 [150, 250]，中心 200 → c 中心 170 最近
    expect(findCenterWaterfallItem(items, 150, 100)?.photoId).toBe('c')
  })

  it('无可见项或高度为 0 时返回 null', () => {
    expect(findCenterWaterfallItem([], 0, 800)).toBeNull()
    expect(findCenterWaterfallItem(items, 0, 0)).toBeNull()
  })
})
