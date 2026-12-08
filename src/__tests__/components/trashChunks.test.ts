/**
 * @file src/__tests__/components/trashChunks.test.ts
 * @description 回收站批量操作：某一块失败时，已成功的条目仍要返回给界面清理。
 */

import { describe, expect, it, vi } from 'vitest'
import { forEachChunk } from '@/components/trash/TrashView'

describe('forEachChunk', () => {
  it('returns completed items and continues after a failed chunk', async () => {
    const items = [1, 2, 3, 4, 5]
    const fn = vi.fn(async (chunk: number[]) => {
      if (chunk.includes(3)) throw new Error('chunk failed')
    })

    const result = await forEachChunk(items, fn, 2)

    expect(fn).toHaveBeenCalledTimes(3) // [1,2] [3,4] [5]
    expect(result.completed).toEqual([1, 2, 5])
    expect(result.failed).toBe(2)
  })

  it('reports every item as completed when no chunk fails', async () => {
    const result = await forEachChunk(['a', 'b'], async () => undefined)
    expect(result.completed).toEqual(['a', 'b'])
    expect(result.failed).toBe(0)
  })
})
