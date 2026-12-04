/**
 * @file src/data/photos/photoMutations.ts
 * @description 前端本地照片写入的共享操作（乐观更新 / 删除）。
 *
 * 这些操作只改客户端 store；后端仍通过 IPC 与事件同步。
 */

import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import { useCollectionStore } from '@/stores/collectionStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

/** 从实体表与所有集合中移除照片（删除/永久删除的乐观更新） */
export function removePhotosFromStores(ids: string[]): void {
  if (ids.length === 0) return

  usePhotoEntityStore.getState().removeMany(ids)

  const collectionState = useCollectionStore.getState()
  for (const key of Object.keys(collectionState.collections)) {
    collectionState.removeIds(key, ids)
  }
}

/** 局部更新单张照片（收藏等字段） */
export function patchPhotoInStores(id: string, patch: Partial<PhotoEntity>): void {
  usePhotoEntityStore.getState().patch(id, patch)
}
