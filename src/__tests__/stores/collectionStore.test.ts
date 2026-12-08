/**
 * @file src/__tests__/stores/collectionStore.test.ts
 * @description 集合 total 必须只减去该集合中真实存在的条目。
 */

import { beforeEach, describe, expect, it } from 'vitest'
import { useCollectionStore } from '@/stores/collectionStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

function entity(id: string): PhotoEntity {
  return {
    id,
    fileName: `${id}.jpg`,
    width: 100,
    height: 100,
    orientation: 1,
    createdAt: '2024-01-01T00:00:00Z',
    isFavorite: false,
    isDeleted: false,
    thumbnailS: null,
    thumbnailM: null,
    format: 'jpeg',
    folderPath: '/photos',
  }
}

describe('collectionStore.removeIds', () => {
  beforeEach(() => {
    useCollectionStore.setState({ collections: {}, activeKey: null })
  })

  it('subtracts only the ids actually present in the collection', () => {
    const store = useCollectionStore.getState()
    const ids = ['a', 'b', 'c']
    store.replaceFirstPage('key', ids, ids.map(entity), 10, null)

    // 'x' 不在该集合中：不能把 total 从 10 减到 8。
    store.removeIds('key', ['a', 'x'])

    const collection = useCollectionStore.getState().collections.key
    expect(collection.orderedIds).toEqual(['b', 'c'])
    expect(collection.total).toBe(9)
  })

  it('leaves other collections untouched', () => {
    const store = useCollectionStore.getState()
    store.replaceFirstPage('one', ['a'], [entity('a')], 1, null)
    store.replaceFirstPage('two', ['b'], [entity('b')], 1, null)

    store.removeIds('one', ['a'])

    expect(useCollectionStore.getState().collections.one.total).toBe(0)
    expect(useCollectionStore.getState().collections.two.total).toBe(1)
  })
})
