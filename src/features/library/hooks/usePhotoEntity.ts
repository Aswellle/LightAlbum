/**
 * @file src/features/library/hooks/usePhotoEntity.ts
 * @description V2 单实体订阅 Hook — O(1) 读取，组件只订阅自身 id
 *
 * 替代原 selectPhotoById(id) 的 O(N) .find() 扫描。
 * 组件传入 photoId，仅在该实体 patch 时重渲染。
 */

import { useMemo } from 'react'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import type { PhotoEntity } from '@/domain/photo/photoTypes'

/**
 * 订阅单个照片实体
 * @returns 实体对象，或 null（不存在时）
 */
export function usePhotoEntity(id: string): PhotoEntity | null {
  return usePhotoEntityStore((s) => s.byId.get(id) ?? null)
}

/**
 * 订阅多个照片实体（保持顺序）。
 *
 * P-03：`byId` 是可变 Map，引用不随 mutation 变化；必须把 `version` 纳入
 * 订阅条件，否则实体更新后组件不会重渲染。
 */
export function usePhotoEntities(ids: string[]): PhotoEntity[] {
  const version = usePhotoEntityStore((s) => s.version)
  return useMemo(() => {
    const byId = usePhotoEntityStore.getState().byId
    return ids
      .map((id) => byId.get(id))
      .filter((e): e is PhotoEntity => e != null)
    // ids 是调用方每次新建的数组，用内容比较避免无谓重算
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [ids.join('\u0000'), version])
}
