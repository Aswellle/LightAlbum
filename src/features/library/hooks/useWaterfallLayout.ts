/**
 * @file src/features/library/hooks/useWaterfallLayout.ts
 * @description V2 瀑布流布局 Hook — typed arrays + 增量追加 + 视口查询
 *
 * 替代原 useWaterfallGrid 中的 buildLayout + getVisibleItems。
 * 核心改进：
 *   - 布局数据存储在 Float32Array（内存减少 ~80%）
 *   - 增量追加 O(N_new × columnCount)，不重算已有布局
 *   - 视口查询使用列内二分查找 O(C log(N/C) + V)
 *
 * 布局重建只在以下情况发生：config 变化、collection.epoch 变化
 * （replaceFirstPage / removeIds 造成的结构替换）、或首次布局。
 * 分页追加走增量路径。
 */

import {
  useRef,
  useState,
  useLayoutEffect,
  useCallback,
  useEffect,
  useMemo,
} from 'react'
import type { PhotoCollection } from '@/stores/collectionStore'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import {
  createWaterfallState,
  buildWaterfallLayout,
  appendWaterfallLayout,
  needsFullRebuild,
  type WaterfallConfig,
  type WaterfallLayoutState,
  type WaterfallItem,
} from '../layout/waterfallLayout'
import { queryVisibleWaterfallItems, findCenterWaterfallItem } from '../layout/spatialIndex'

interface UseWaterfallLayoutOptions {
  collection: PhotoCollection | null
  config: WaterfallConfig | null
  /** 视图键：变化时滚动位置回到顶部（切换视图应从第一张照片开始） */
  resetKey?: string
}

interface UseWaterfallLayoutResult {
  containerRef: React.RefObject<HTMLDivElement | null>
  totalHeight: number
  visibleItems: WaterfallItem[]
  /** 可见（含 overscan）照片 ID，供缩略图批量预取 */
  visiblePhotoIds: string[]
  /** 视口垂直中心最近的照片 ID，供 high 优先级调度 */
  centerPhotoId: string | null
  allPhotoIds: string[]
}

interface LayoutSnapshot {
  state: WaterfallLayoutState
  ids: string[]
}

export function useWaterfallLayout({
  collection,
  config,
  resetKey,
}: UseWaterfallLayoutOptions): UseWaterfallLayoutResult {
  const containerRef = useRef<HTMLDivElement>(null)
  const rafRef = useRef<number | null>(null)
  const layoutStateRef = useRef<WaterfallLayoutState | null>(null)
  const prevConfigRef = useRef<WaterfallConfig | null>(null)
  const prevEpochRef = useRef<number | null>(null)
  const prevCountRef = useRef(0)
  const entityStoreRef = useRef(usePhotoEntityStore.getState())

  // 订阅 entity store（仅更新 ref，不触发重渲染）
  useEffect(() => {
    const unsub = usePhotoEntityStore.subscribe((state) => {
      entityStoreRef.current = state
    })
    return unsub
  }, [])

  const [layout, setLayout] = useState<LayoutSnapshot | null>(null)

  const orderedIds = useMemo(
    () => collection?.orderedIds ?? [],
    [collection],
  )
  const epoch = collection?.epoch ?? -1

  // ── 当 collection/config 变化时重建/增量更新布局（绘制前完成）──
  useLayoutEffect(() => {
    if (!config || !collection || orderedIds.length === 0) {
      layoutStateRef.current = null
      prevCountRef.current = 0
      prevConfigRef.current = config
      prevEpochRef.current = null
      setLayout(null)
      return
    }

    const byId = entityStoreRef.current.byId
    const lookup = (id: string) => byId[id]

    let state = layoutStateRef.current

    if (
      !state ||
      !prevConfigRef.current ||
      needsFullRebuild(state, config) ||
      prevEpochRef.current !== epoch
    ) {
      // config / 集合结构变化 → full rebuild
      state = buildWaterfallLayout(orderedIds, lookup, config)
      prevConfigRef.current = config
      prevEpochRef.current = epoch
      prevCountRef.current = orderedIds.length
    } else {
      // config 不变 → 增量追加
      const newIds = orderedIds.slice(prevCountRef.current)
      if (newIds.length > 0) {
        const baseIndex = prevCountRef.current
        state = appendWaterfallLayout(state, newIds, lookup, baseIndex)
        prevCountRef.current = orderedIds.length
      }
    }

    layoutStateRef.current = state
    setLayout({ state, ids: orderedIds })
  }, [orderedIds, config, collection, epoch])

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

  const hasContainer = config != null

  // ── 布局阶段测量 + 监听滚动/尺寸 ──
  useLayoutEffect(() => {
    const el = containerRef.current
    if (!el) return

    commitViewport()

    const ro = new ResizeObserver(commitViewport)
    ro.observe(el)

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

  // ── 视口查询（渲染期推导）──
  const visibleItems = useMemo(() => {
    if (!layout) return []
    const rawItems = queryVisibleWaterfallItems(
      layout.state,
      viewport.scrollTop,
      viewport.height,
    )
    const ids = layout.ids
    return rawItems
      .filter((raw) => raw.index >= 0 && raw.index < ids.length)
      .map((raw) => ({
        ...raw,
        photoId: ids[raw.index] ?? '',
      }))
  }, [layout, viewport.scrollTop, viewport.height])

  const visiblePhotoIds = useMemo(
    () => visibleItems.map((item) => item.photoId),
    [visibleItems],
  )

  const centerPhotoId = useMemo(() => {
    const center = findCenterWaterfallItem(
      visibleItems,
      viewport.scrollTop,
      viewport.height,
    )
    return center?.photoId ?? null
  }, [visibleItems, viewport.scrollTop, viewport.height])

  const totalHeight = layout?.state.totalHeight ?? 0
  const allPhotoIds = useMemo(() => [...orderedIds], [orderedIds])

  return {
    containerRef,
    totalHeight,
    visibleItems,
    visiblePhotoIds,
    centerPhotoId,
    allPhotoIds,
  }
}

// 导出 state 工厂（供外部使用）
export { createWaterfallState }
