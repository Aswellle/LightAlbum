// src/__tests__/data/librarySync.test.ts
import { beforeEach, describe, expect, it } from 'vitest'
import {
  readStoredRevision,
  useLibrarySyncStore,
} from '@/data/events/librarySync'

beforeEach(() => {
  localStorage.clear()
  useLibrarySyncStore.getState().reset()
})

describe('library revision 同步', () => {
  it('setRevision 单调递增并持久化', () => {
    const store = useLibrarySyncStore.getState()
    store.setRevision(5)
    store.setRevision(3)

    expect(useLibrarySyncStore.getState().latestRevision).toBe(5)
    expect(readStoredRevision()).toBe(5)
  })

  it('syncRevision 允许回退到后端快照（应用重启后计数归零）', () => {
    useLibrarySyncStore.getState().setRevision(9)
    useLibrarySyncStore.getState().syncRevision(2)

    expect(useLibrarySyncStore.getState().latestRevision).toBe(2)
    expect(readStoredRevision()).toBe(2)
  })

  it('checkGap 区分过期、连续与缺口', () => {
    useLibrarySyncStore.getState().setRevision(10)
    const store = useLibrarySyncStore.getState()

    expect(store.checkGap(10)).toBe('stale')
    expect(store.checkGap(11)).toBe('ok')
    expect(store.checkGap(13)).toBe('gap')
  })
})
