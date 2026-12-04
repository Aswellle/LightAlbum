/**
 * @file src/data/events/librarySync.ts
 * @description V2 库同步状态 — revision 追踪 + gap 检测
 *
 * 维护：
 *   latestRevision: 已知的最新图库版本
 *   latestSeq: 已知的最新事件序列号
 *
 * 事件进入时校验：
 *   seq <= latestSeq → 丢弃重复
 *   revision < latestRevision → 幂等事件可丢弃
 *   revision > latestRevision + 1 → gap → reconcile
 */

import { create } from 'zustand'

/**
 * 上次运行结束时已知的 revision。
 *
 * 应用启动时与后端快照对比：不一致说明关闭期间图库发生了变化，
 * 需要重新拉取当前视图（staleTime Infinity 不能假设事件永不丢失）。
 */
const STORAGE_KEY = 'lightalbum:library-revision'

export function readStoredRevision(): number {
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    const value = raw == null ? 0 : Number(raw)
    return Number.isFinite(value) && value > 0 ? value : 0
  } catch {
    return 0
  }
}

function writeStoredRevision(revision: number): void {
  try {
    localStorage.setItem(STORAGE_KEY, String(revision))
  } catch {
    // localStorage 不可用（隐私模式等）时仅失去跨启动对比，不影响当前会话
  }
}

export interface LibrarySyncState {
  /** 已知的最新图库 revision */
  latestRevision: number
  /** 已知的最新事件 seq */
  latestSeq: number
  /** 是否正在同步 */
  syncing: boolean
  /** 最后同步时间 */
  lastSyncedAt: number | null

  /** 更新 seq */
  setSeq: (seq: number) => void
  /** 更新 revision（单调递增） */
  setRevision: (revision: number) => void
  /** 用后端快照对齐 revision（允许回退，用于应用重启后后端计数归零） */
  syncRevision: (revision: number) => void
  /** 检测 revision gap */
  checkGap: (incomingRevision: number) => 'ok' | 'gap' | 'stale'
  /** 标记同步状态 */
  setSyncing: (syncing: boolean) => void
  /** 重置 */
  reset: () => void
}

export const useLibrarySyncStore = create<LibrarySyncState>()((set, get) => ({
  latestRevision: 0,
  latestSeq: 0,
  syncing: false,
  lastSyncedAt: null,

  setSeq: (seq) => {
    if (seq > get().latestSeq) {
      set({ latestSeq: seq })
    }
  },

  setRevision: (revision) => {
    if (revision > get().latestRevision) {
      set({ latestRevision: revision, lastSyncedAt: Date.now() })
      writeStoredRevision(revision)
    }
  },

  syncRevision: (revision) => {
    set({ latestRevision: revision, lastSyncedAt: Date.now() })
    writeStoredRevision(revision)
  },

  checkGap: (incomingRevision) => {
    const { latestRevision } = get()
    if (incomingRevision <= latestRevision) return 'stale'
    if (incomingRevision > latestRevision + 1) return 'gap'
    return 'ok'
  },

  setSyncing: (syncing) => set({ syncing }),

  reset: () => set({
    latestRevision: 0,
    latestSeq: 0,
    syncing: false,
    lastSyncedAt: null,
  }),
}))
