/**
 * @file src/stores/photoEntityStore.ts
 * @description V2 规范化照片实体存储（Map + version 通知）
 *
 * 核心原则：
 *   - 同一实体全局只存一份（byId: Map<id, PhotoEntity>）
 *   - patch() 只替换目标实体对象，不影响其它实体的引用
 *   - 组件只订阅自身 id 对应实体（usePhotoEntity hook）
 *   - 不允许组件自己从数组 .find()
 *
 * P-03：为什么从 Record 改成 Map
 *
 *   旧实现每次 mutation 都 `{ ...s.byId }`——复制整个键集合。10 万实体下
 *   实测（tests/bench/entity_store.bench.ts）：
 *     upsertMany(100)  81 ms/op
 *     patch(id)        84 ms/op
 *     patch × 100      8160 ms
 *   也就是说滚动时每到达一批收藏/缩略图更新，主线程就被复制 10 万个键
 *   占满数秒。改为可变 Map 后，同样的操作是 O(1) / O(K)。
 *
 *   不可变性边界（重要）：
 *   - `byId` 本身是**可变** Map，只能由本文件内的 mutation 方法修改；
 *   - 外部读取一律在 selector 内完成（`s.byId.get(id)`），**不要**把 Map
 *     存进组件 state 或 memo 依赖；
 *   - 每次 mutation 都递增 `version`，需要「整体变化」信号的消费者订阅
 *     `version`，而不是订阅 `byId`（后者引用不变，不会触发重渲染）；
 *   - 实体对象本身始终是不可变的：patch 生成新对象替换旧值，因此
 *     `s.byId.get(id)` 的引用稳定，未变化的实体不会触发订阅者重渲染。
 */

import { create } from 'zustand'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

// ─────────────────────────────────────────────────────────
//  Store 接口
// ─────────────────────────────────────────────────────────

export interface PhotoEntityState {
  /**
   * 规范化实体映射：id → entity。
   *
   * 可变 Map：只能通过下面的 mutation 方法修改。读取请用 selector
   * （`s.byId.get(id)`），不要持有它的引用做 memo 依赖。
   */
  byId: Map<string, PhotoEntity>

  /** 每次 mutation 自增，用于判断 store 是否变化 */
  version: number

  /**
   * 批量 upsert（首次加载 / 分页追加）
   * O(K)，K = photos.length
   */
  upsertMany: (photos: PhotoEntity[]) => void

  /**
   * 局部字段 patch（收藏 / 评分等）
   * O(1)：只替换目标实体，不影响其他
   */
  patch: (id: string, patch: Partial<PhotoEntity>) => void

  /**
   * 批量删除
   * O(K)，K = ids.length
   */
  removeMany: (ids: string[]) => void

  /** 清空所有实体 */
  clear: () => void
}

// ─────────────────────────────────────────────────────────
//  创建 Store
// ─────────────────────────────────────────────────────────

export const usePhotoEntityStore = create<PhotoEntityState>()(
  (set, get) => ({
    byId: new Map<string, PhotoEntity>(),
    version: 0,

    upsertMany: (photos) => {
      if (photos.length === 0) return
      const { byId, version } = get()
      for (const p of photos) byId.set(p.id, p)
      // 只发版本信号：byId 的引用没有变，订阅它的消费者不应重渲染。
      set({ version: version + 1 })
    },

    patch: (id, entityPatch) => {
      const { byId, version } = get()
      const existing = byId.get(id)
      if (!existing) return // 不在当前视图 → no-op

      // 生成新对象而不是就地修改：订阅 `s.byId.get(id)` 的组件靠引用
      // 比较决定是否重渲染，就地改会让它们看不到变化。
      byId.set(id, { ...existing, ...entityPatch })
      set({ version: version + 1 })
    },

    removeMany: (ids) => {
      if (ids.length === 0) return
      const { byId, version } = get()
      let removed = 0
      for (const id of ids) {
        if (byId.delete(id)) removed++
      }
      if (removed === 0) return
      set({ version: version + 1 })
    },

    clear: () => {
      get().byId.clear()
      set({ version: 0 })
    },
  }),
)

// ─────────────────────────────────────────────────────────
//  选择器
// ─────────────────────────────────────────────────────────

/** 获取单个实体（O(1)，不创建新引用）*/
export const selectEntityById = (id: string) => (s: PhotoEntityState) =>
  s.byId.get(id) ?? null

/** 获取多个实体（保持顺序）*/
export const selectEntitiesByIds = (ids: string[]) => (s: PhotoEntityState) =>
  ids.map((id) => s.byId.get(id)).filter((e): e is PhotoEntity => e != null)

/** 获取当前实体数量 */
export const selectEntityCount = (s: PhotoEntityState) => s.byId.size
