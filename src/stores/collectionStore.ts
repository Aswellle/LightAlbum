/**
 * @file src/stores/collectionStore.ts
 * @description V2 集合存储 — 替代原 photoStore 中的 photos + groups
 *
 * 核心概念：
 *   - 一个 Collection 表示某个视图下的"有序照片集合"（All Photos / Favorites / Album A / ...）
 *   - 每个 Collection 维护 orderedIds[] + sections[]，不再复制 Photo 对象
 *   - SectionMeta 只记录边界（start, count），不保存 photos[]
 *
 * 追加复杂度：O(pageSize + newSections)，不遍历已有历史
 */

import { create } from 'zustand'
import type { PhotoEntity } from '@/domain/photo/photoTypes'
import {
  photoGroupKey,
  buildGroupLabel,
  type SectionMeta,
} from '@/domain/photo/photoTypes'

// ─────────────────────────────────────────────────────────
//  类型
// ─────────────────────────────────────────────────────────

/** 集合键类型 */
export type CollectionKey = string

/**
 * 兼容 Facade 使用的集合键。
 * 旧模型只有单一的 photos[]，对应 V2 中的一个 Collection。
 */
export const FACADE_COLLECTION_KEY: CollectionKey = '__active__'

/**
 * 照片集合 — 某个视图下的有序 ID 列表 + 分组元数据
 */
export interface PhotoCollection {
  key: CollectionKey
  /** 有序照片 ID 数组 */
  orderedIds: string[]
  /** 分组元数据（只记录边界）*/
  sections: SectionMeta[]
  /** 总数（含未加载页）*/
  total: number
  /** 下一页 cursor */
  nextCursor: string | null
  /** 是否已加载完全 */
  exhausted: boolean
  /** 数据版本（每次 mutation 自增）*/
  revision: number
  /**
   * 结构版本 — 仅在集合被整体替换（replaceFirstPage / removeIds）时自增。
   * 布局层据此区分「视图切换后的全量重建」与「分页增量追加」。
   * 首次创建时为 0。
   */
  epoch: number
  /** 是否正在加载 */
  loading: boolean
  /** 错误信息 */
  error: string | null
}

export interface CollectionState {
  /** 所有集合的映射 */
  collections: Record<CollectionKey, PhotoCollection>
  /** 当前活跃集合键 */
  activeKey: CollectionKey | null

  /** 确保集合存在（不存在则创建空集合）*/
  ensureCollection: (key: CollectionKey) => void

  /** 设置当前视图使用的集合（facade 与键盘/预览按它取数据） */
  setActiveKey: (key: CollectionKey) => void

  /**
   * 替换首页（筛选条件变更 / 视图切换时）
   * O(pageSize)
   */
  replaceFirstPage: (
    key: CollectionKey,
    ids: string[],
    entities: PhotoEntity[],
    total: number,
    nextCursor: string | null,
  ) => void

  /**
   * 追加后续页（增量更新）
   * O(pageSize + newSections)，不遍历已有历史
   */
  appendPage: (
    key: CollectionKey,
    ids: string[],
    entities: PhotoEntity[],
    nextCursor: string | null,
  ) => void

  /** 从集合中移除指定 ID */
  removeIds: (key: CollectionKey, ids: string[]) => void

  /** 标记集合失效（下次访问时重新加载）*/
  invalidate: (key: CollectionKey) => void

  /** 清空指定集合或全部 */
  clear: (key?: CollectionKey) => void

  /** 设置加载状态 */
  setLoading: (key: CollectionKey, loading: boolean) => void
}

// ─────────────────────────────────────────────────────────
//  内部工具
// ─────────────────────────────────────────────────────────

/**
 * 从 ID 数组构建分组元数据
 * O(K)，K = ids.length
 */
function buildSections(
  ids: string[],
  entityLookup: (id: string) => PhotoEntity | undefined,
): SectionMeta[] {
  if (ids.length === 0) return []

  const sections: SectionMeta[] = []
  let currentKey = ''
  let currentLabel = ''
  let start = 0
  let count = 0

  for (let i = 0; i < ids.length; i++) {
    const entity = entityLookup(ids[i])
    if (!entity) continue
    const key = photoGroupKey(entity.createdAt)

    if (key !== currentKey) {
      if (count > 0) {
        sections.push({ key: currentKey, label: currentLabel, start, count })
      }
      currentKey = key
      currentLabel = buildGroupLabel(key)
      start = i
      count = 1
    } else {
      count++
    }
  }

  if (count > 0) {
    sections.push({ key: currentKey, label: currentLabel, start, count })
  }

  return sections
}

/**
 * 增量更新分组元数据
 * 只处理新增 ID，不重建已有分组
 * O(newIds.length + newSections)
 */
function appendSections(
  existing: SectionMeta[],
  allIds: string[],
  newIds: string[],
  entityLookup: (id: string) => PhotoEntity | undefined,
): SectionMeta[] {
  if (newIds.length === 0) return existing

  // 复制现有 sections
  const sections = existing.map((s) => ({ ...s }))
  const baseOffset = allIds.length - newIds.length

  let lastSection = sections[sections.length - 1]
  let currentKey = lastSection?.key ?? ''


  for (let i = 0; i < newIds.length; i++) {
    const entity = entityLookup(newIds[i])
    if (!entity) continue
    const key = photoGroupKey(entity.createdAt)
    const globalIdx = baseOffset + i

    if (key === currentKey && lastSection) {
      // 延续最后一个分组
      lastSection.count++
    } else {
      // 新分组
      const newSection: SectionMeta = {
        key,
        label: buildGroupLabel(key),
        start: globalIdx,
        count: 1,
      }
      sections.push(newSection)
      lastSection = newSection
      currentKey = key

    }
  }

  return sections
}

// ─────────────────────────────────────────────────────────
//  创建 Store
// ─────────────────────────────────────────────────────────

/**
 * 每个集合独立的实体查找缓存（用于分组计算）
 * Map<collectionKey, Map<entityId, entity>>
 */
const entityLookupCache = new Map<string, Record<string, PhotoEntity>>()

/** 获取或创建集合的查找缓存 */
function getLookupCache(key: string): Record<string, PhotoEntity> {
  let cache = entityLookupCache.get(key)
  if (!cache) {
    cache = {}
    entityLookupCache.set(key, cache)
  }
  return cache
}

/** 清除指定集合的查找缓存 */
function clearLookupCache(key: string): void {
  entityLookupCache.delete(key)
}

export const useCollectionStore = create<CollectionState>()(
  (set, get) => ({
    collections: {},
    activeKey: null,

    ensureCollection: (key) => {
      set((s) => {
        if (s.collections[key]) return s
        return {
          collections: {
            ...s.collections,
            [key]: {
              key,
              orderedIds: [],
              sections: [],
              total: 0,
              nextCursor: null,
              exhausted: false,
              revision: 0,
              epoch: 0,
              loading: false,
              error: null,
            },
          },
        }
      })
    },

    setActiveKey: (key) => {
      if (get().activeKey === key) return
      set({ activeKey: key })
    },

    replaceFirstPage: (key, ids, entities, total, nextCursor) => {
      const cache = getLookupCache(key)
      for (const e of entities) {
        cache[e.id] = e
      }
      const lookup = (id: string) => cache[id]

      set((s) => {
        const existing = s.collections[key]
        const sections = buildSections(ids, lookup)
        return {
          collections: {
            ...s.collections,
            [key]: {
              key,
              orderedIds: ids,
              sections,
              total,
              nextCursor,
              exhausted: !nextCursor,
              revision: (existing?.revision ?? 0) + 1,
              epoch: (existing?.epoch ?? 0) + 1,
              loading: false,
              error: null,
            },
          },
        }
      })
    },

    appendPage: (key, ids, entities, nextCursor) => {
      const cache = getLookupCache(key)
      for (const e of entities) {
        cache[e.id] = e
      }
      const lookup = (id: string) => cache[id]

      set((s) => {
        const existing = s.collections[key]
        if (!existing) return s

        const orderedIds = [...existing.orderedIds, ...ids]
        const sections = appendSections(
          existing.sections,
          orderedIds,
          ids,
          lookup,
        )

        return {
          collections: {
            ...s.collections,
            [key]: {
              ...existing,
              orderedIds,
              sections,
              nextCursor,
              exhausted: !nextCursor,
              revision: existing.revision + 1,
            },
          },
        }
      })
    },

    removeIds: (key, ids) => {
      const cache = getLookupCache(key)
      const idSet = new Set(ids)
      const lookup = (id: string) => cache[id]

      set((s) => {
        const existing = s.collections[key]
        if (!existing) return s

        const orderedIds = existing.orderedIds.filter((id) => !idSet.has(id))
        const sections = buildSections(orderedIds, lookup)

        for (const id of ids) delete cache[id]

        // 只减去该集合中真实存在的条目：删除操作会广播到所有缓存集合，
        // 用 ids.length 会把本来就不包含这些照片的集合也算少。
        const removedCount = existing.orderedIds.length - orderedIds.length

        return {
          collections: {
            ...s.collections,
            [key]: {
              ...existing,
              orderedIds,
              sections,
              total: Math.max(0, existing.total - removedCount),
              revision: existing.revision + 1,
              epoch: existing.epoch + 1,
            },
          },
        }
      })
    },

    invalidate: (key) => {
      set((s) => {
        const existing = s.collections[key]
        if (!existing) return s
        return {
          collections: {
            ...s.collections,
            [key]: { ...existing, exhausted: false, nextCursor: null },
          },
        }
      })
    },

    clear: (key) => {
      if (key) {
        clearLookupCache(key)
        set((s) => {
          const collections = { ...s.collections }
          delete collections[key]
          return {
            collections,
            activeKey: s.activeKey === key ? null : s.activeKey,
          }
        })
      } else {
        entityLookupCache.clear()
        set({ collections: {}, activeKey: null })
      }
    },

    setLoading: (key, loading) => {
      set((s) => {
        const existing = s.collections[key]
        if (!existing) return s
        return {
          collections: {
            ...s.collections,
            [key]: { ...existing, loading },
          },
        }
      })
    },
  }),
)

// ─────────────────────────────────────────────────────────
//  选择器
// ─────────────────────────────────────────────────────────

/** 获取活跃集合 */
export const selectActiveCollection = (s: CollectionState): PhotoCollection | null =>
  s.activeKey ? (s.collections[s.activeKey] ?? null) : null

/**
 * 获取兼容 Facade 使用的集合。
 * 视图层直接消费这个集合，省去 groups[] 的派生与整表重建。
 */
export const selectFacadeCollection = (s: CollectionState): PhotoCollection | null => {
  if (s.activeKey) {
    const active = s.collections[s.activeKey]
    if (active) return active
  }
  return s.collections[FACADE_COLLECTION_KEY] ?? null
}

/** 获取指定集合（不存在时返回 null）*/
export const selectCollection = (key: CollectionKey) => (s: CollectionState) =>
  s.collections[key] ?? null

/** 获取集合的 orderedIds */
export const selectOrderedIds = (key: CollectionKey) => (s: CollectionState) =>
  s.collections[key]?.orderedIds ?? []

/** 获取集合的 sections */
export const selectSections = (key: CollectionKey) => (s: CollectionState) =>
  s.collections[key]?.sections ?? []

/** 获取集合的 total */
export const selectCollectionTotal = (key: CollectionKey) => (s: CollectionState) =>
  s.collections[key]?.total ?? 0
