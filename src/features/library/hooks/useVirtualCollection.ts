/**
 * @file src/features/library/hooks/useVirtualCollection.ts
 * @description V2 虚拟化集合 Hook — 替代原 useVirtualGrid
 *
 * 核心改进：
 *   - 不再创建全量 rows 对象（100K 照片 → 0 个对象）
 *   - 使用 FixedGridIndex 轻量索引 + 二分查找
 *   - 仅创建 visible row 对象（通常 < 20 个）
 *   - scroll handler 本身不做 Array filter
 *
 * 可见范围在渲染期由「视口 + 索引」推导，viewport 的测量放在
 * useLayoutEffect 中完成 —— 数据到达后的第一帧就能算出正确的可见行，
 * 不会先渲染空切片再等 effect 回填。
 */

import { useRef, useState, useLayoutEffect, useCallback, useMemo } from 'react'
import type { PhotoCollection } from '@/stores/collectionStore'
import type { FixedGridConfig, VisibleGridRow } from '../layout/types'
import { createFixedGridIndex, computeVisibleRows } from '../layout/fixedGridLayout'

const OVERSCAN_ROWS = 3

export interface UseVirtualCollectionOptions {
  collection: PhotoCollection | null
  config: Pick<FixedGridConfig, 'columns' | 'itemSize' | 'gap'> | null
  /** 视图键：变化时滚动位置回到顶部（切换视图应从第一张照片开始） */
  resetKey?: string
}

export interface UseVirtualCollectionResult {
  containerRef: React.RefObject<HTMLDivElement | null>
  totalHeight: number
  offsetTop: number
  offsetBottom: number
  visibleRows: VisibleGridRow[]
  /** 可见照片 ID 数组（供缩略图预加载）*/
  visiblePhotoIds: string[]
  /** 全部照片 ID（供键盘导航 / 全选）*/
  allPhotoIds: string[]
  /** 视口中心照片 ID（缩略图高优先级）*/
  centerPhotoId: string | null
}

export function useVirtualCollection({
  collection,
  config,
  resetKey,
}: UseVirtualCollectionOptions): UseVirtualCollectionResult {
  const containerRef = useRef<HTMLDivElement>(null)
  const rafRef = useRef<number | null>(null)

  // ── 构建轻量布局索引（仅 sections/config 变化时重建）──
  const gridIndex = useMemo(() => {
    if (!config || !collection || collection.sections.length === 0) return null
    return createFixedGridIndex(collection.sections, config)
  }, [collection, config])

  // ── 总高度 ──
  const totalHeight = gridIndex?.totalHeight ?? 0

  // ── 全部照片 ID ──
  const allPhotoIds = useMemo(
    () => (collection?.orderedIds ? [...collection.orderedIds] : []),
    [collection],
  )

  // ── 视口状态 ──
  const [viewport, setViewport] = useState({ scrollTop: 0, height: 0 })

  const commitViewport = useCallback(() => {
    const el = containerRef.current
    if (!el) return
    const scrollTop = el.scrollTop
    const height = el.clientHeight
    setViewport((prev) =>
      prev.scrollTop === scrollTop && prev.height === height
        ? prev
        : { scrollTop, height },
    )
  }, [])

  // ── 布局阶段测量 + 监听滚动/尺寸 ──
  //   hasContainer 纳入依赖：gridConfig 尚未算出时组件返回 null，容器不在 DOM 中，
  //   必须等容器挂载后再测量，否则只会渲染 overscan 的几行。
  const hasContainer = config != null

  useLayoutEffect(() => {
    const el = containerRef.current
    if (!el) return

    commitViewport()

    const ro = new ResizeObserver(commitViewport)
    ro.observe(el)

    // rAF 节流：每帧最多触发一次状态更新
    const onScroll = () => {
      if (rafRef.current !== null) return
      rafRef.current = requestAnimationFrame(() => {
        rafRef.current = null
        commitViewport()
      })
    }
    el.addEventListener('scroll', onScroll, { passive: true })

    return () => {
      ro.disconnect()
      el.removeEventListener('scroll', onScroll)
      if (rafRef.current !== null) {
        cancelAnimationFrame(rafRef.current)
        rafRef.current = null
      }
    }
  }, [commitViewport, hasContainer])

  // ── 视图切换：滚动位置回到顶部 ──
  useLayoutEffect(() => {
    const el = containerRef.current
    if (!el) return
    if (el.scrollTop !== 0) el.scrollTop = 0
    setViewport((prev) =>
      prev.scrollTop === 0 && prev.height === el.clientHeight
        ? prev
        : { scrollTop: 0, height: el.clientHeight },
    )
  }, [resetKey, hasContainer])

  // ── 可见行（渲染期推导）──
  const visibleRows = useMemo(() => {
    if (!gridIndex) return []
    return computeVisibleRows(gridIndex, viewport.scrollTop, viewport.height, OVERSCAN_ROWS)
  }, [gridIndex, viewport.scrollTop, viewport.height])

  // ── 可见照片 ID ──
  const visiblePhotoIds = useMemo(() => {
    const ids: string[] = []
    if (!collection) return ids
    for (const row of visibleRows) {
      if (row.isHeader) continue
      for (let i = row.photoStart; i < row.photoEnd; i++) {
        const id = collection.orderedIds[i]
        if (id) ids.push(id)
      }
    }
    return ids
  }, [visibleRows, collection])

  // ── 占位高度 ──
  const offsetTop = visibleRows[0]?.top ?? 0
  const offsetBottom = useMemo(() => {
    const lastVisible = visibleRows[visibleRows.length - 1]
    if (!lastVisible) return 0
    return Math.max(0, totalHeight - lastVisible.top - lastVisible.height)
  }, [visibleRows, totalHeight])

  // ── 视口中心照片 ──
  const centerPhotoId = useMemo(() => {
    if (!collection) return null
    const centerY = viewport.scrollTop + viewport.height / 2

    for (const row of visibleRows) {
      if (row.isHeader) continue
      if (row.top <= centerY && centerY < row.top + row.height) {
        const midIdx = Math.floor((row.photoStart + row.photoEnd - 1) / 2)
        return collection.orderedIds[midIdx] ?? null
      }
    }
    return null
  }, [visibleRows, viewport.scrollTop, viewport.height, collection])

  return {
    containerRef,
    totalHeight,
    offsetTop,
    offsetBottom,
    visibleRows,
    visiblePhotoIds,
    allPhotoIds,
    centerPhotoId,
  }
}
