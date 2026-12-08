/**
 * @file src/__tests__/features/library/gridState.test.ts
 * @description 网格四态判定：空视图不得进入骨架屏状态。
 */

import { describe, expect, it } from 'vitest'
import { resolveGridState } from '@/features/library/grid/gridState'

describe('resolveGridState', () => {
  it('renders content only when the collection is synced and non-empty', () => {
    expect(resolveGridState({
      synced: true, loading: false, itemCount: 3, contentHint: 'empty',
    })).toBe('content')
  })

  it('never shows a skeleton for a view known to be empty', () => {
    expect(resolveGridState({
      synced: false, loading: true, itemCount: 0, contentHint: 'empty',
    })).toBe('empty')
  })

  it('shows a skeleton only when the view is known to contain photos', () => {
    expect(resolveGridState({
      synced: false, loading: true, itemCount: 0, contentHint: 'nonEmpty',
    })).toBe('skeleton')
  })

  it('waits without animation when emptiness is unknown', () => {
    expect(resolveGridState({
      synced: false, loading: true, itemCount: 0, contentHint: 'unknown',
    })).toBe('pending')
  })

  it('falls back to the empty state once the query settles with zero items', () => {
    expect(resolveGridState({
      synced: true, loading: false, itemCount: 0, contentHint: 'unknown',
    })).toBe('empty')
  })

  it('treats missing hints as unknown', () => {
    expect(resolveGridState({
      synced: false, loading: true, itemCount: 0,
    })).toBe('pending')
  })

  it('shows the error state instead of an empty view when the query failed', () => {
    expect(resolveGridState({
      synced: true, loading: false, itemCount: 0, contentHint: 'empty', error: true,
    })).toBe('error')
  })

  it('does not loop the skeleton when the query failed for a non-empty view', () => {
    expect(resolveGridState({
      synced: true, loading: false, itemCount: 0, contentHint: 'nonEmpty', error: true,
    })).toBe('error')
  })

  it('keeps already-rendered photos when a background refresh fails', () => {
    expect(resolveGridState({
      synced: true, loading: false, itemCount: 3, contentHint: 'nonEmpty', error: true,
    })).toBe('content')
  })
})
