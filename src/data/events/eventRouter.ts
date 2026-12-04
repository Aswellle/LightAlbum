/**
 * @file src/data/events/eventRouter.ts
 * @description V2 事件路由器 — 将事件分发到对应的 domain handler
 *
 * 核心改进（vs 旧 eventBus 直接 resetQueries）：
 *   - "小变化小刷新，大变化全刷新"
 *   - 每个事件有明确的 cache policy
 *   - revision 校验防止旧事件覆盖新状态
 */

import type { QueryClient } from '@tanstack/react-query'
import { usePhotoEntityStore } from '@/stores/photoEntityStore'
import { useCollectionStore } from '@/stores/collectionStore'
import { photoQueryKeys } from '@/data/photos/photoQueries'
import type { PhotoEntity } from '@/domain/photo/photoTypes'
import { useLibrarySyncStore } from './librarySync'
import type { V2EventEnvelope, V2EventType } from './eventTypes'

let globalSeq = 0

export function getGlobalSeq(): number {
  return globalSeq
}

export class EventRouter {
  private seq = 0
  constructor(private queryClient: QueryClient) {}

  getLatestRevision(): number {
    return useLibrarySyncStore.getState().latestRevision
  }

  updateLatestRevision(value: number): void {
    useLibrarySyncStore.getState().setRevision(value)
  }

  handleEvent(envelope: V2EventEnvelope): boolean {
    if (envelope.seq <= this.seq && envelope.type !== 'scan:progress') {
      return false
    }
    this.seq = envelope.seq
    globalSeq = envelope.seq

    if (envelope.revision > 0) {
      const latestRevision = useLibrarySyncStore.getState().latestRevision
      if (envelope.revision < latestRevision && this.isIdempotent(envelope.type)) {
        return false
      }
      if (envelope.revision > latestRevision + 1) {
        this.handleRevisionGap(latestRevision, envelope.revision)
      }
      useLibrarySyncStore.getState().setRevision(envelope.revision)
    }

    switch (envelope.type) {
      case 'photo:updated':
        return this.onPhotoUpdated(envelope.payload)
      case 'photo:created':
        return this.onPhotoCreated(envelope.payload)
      case 'photo:removed':
        return this.onPhotoRemoved(envelope.payload)
      case 'album:updated':
        return this.onAlbumUpdated(envelope.payload)
      case 'thumb:ready':
        return this.onThumbReady(envelope.payload)
      case 'scan:progress':
        return this.onScanProgress(envelope.payload)
      case 'scan:completed':
        return this.onScanCompleted(envelope.payload)
      case 'library:changed':
        return this.onLibraryChanged(envelope.payload)
      default:
        return false
    }
  }

  private onPhotoUpdated(payload: {
    photoId: string
    fields: string[]
    patch?: Record<string, unknown>
  }): boolean {
    if (payload.patch) {
      // 新值随事件到达：直接 patch 实体与详情缓存，不触发整表重取。
      usePhotoEntityStore
        .getState()
        .patch(payload.photoId, payload.patch as Partial<PhotoEntity>)
      this.queryClient.setQueryData(
        photoQueryKeys.detail(payload.photoId),
        (old: unknown) =>
          old && typeof old === 'object' ? { ...(old as object), ...payload.patch } : old,
      )
      return true
    }

    // 兼容旧事件：只有字段名、没有新值，仍从后端重新获取详情。
    void payload.fields
    this.queryClient.invalidateQueries({
      queryKey: photoQueryKeys.detail(payload.photoId),
    })
    return true
  }

  private onPhotoCreated(_payload: { photoId: string }): boolean {
    // refetchType 'active' —— 内容区网格不再随视图切换重挂载，
    //       不能再依赖 refetchOnMount 去刷新已挂载的查询，否则新照片不会出现。
    this.queryClient.invalidateQueries({
      queryKey: photoQueryKeys.all,
      refetchType: 'active',
    })
    return true
  }

  private onPhotoRemoved(payload: { photoIds: string[] }): boolean {
    usePhotoEntityStore.getState().removeMany(payload.photoIds)
    const collectionState = useCollectionStore.getState()
    for (const key of Object.keys(collectionState.collections)) {
      useCollectionStore.getState().removeIds(key, payload.photoIds)
    }
    return true
  }

  private onAlbumUpdated(payload: { albumId: string; action: string }): boolean {
    this.queryClient.invalidateQueries({ queryKey: ['albums'] })
    this.queryClient.invalidateQueries({ queryKey: ['album', payload.albumId] })
    return true
  }

  private onThumbReady(payload: { photoId: string; size: string }): boolean {
    this.queryClient.invalidateQueries({
      queryKey: ['thumb', payload.photoId, payload.size],
      exact: true,
    })
    return true
  }

  private onScanProgress(_payload: { folder: string; discovered: number; indexed: number; thumbnailing: number }): boolean {
    return true
  }

  private onScanCompleted(_payload: { folder: string; totalNew: number; totalUpdated: number; durationMs: number }): boolean {
    // 未加载 pages 的重新取数由 usePhotoCollection 在绘制前原子替换（不闪骨架屏），
    //       因此这里直接刷新当前挂载的视图，不必等下一次挂载。
    this.queryClient.invalidateQueries({
      queryKey: photoQueryKeys.all,
      refetchType: 'active',
    })
    return true
  }

  private onLibraryChanged(payload: { added: string[]; modified: string[]; removed: string[] }): boolean {
    if (payload.removed.length > 0) {
      usePhotoEntityStore.getState().removeMany(payload.removed)
      const collectionState = useCollectionStore.getState()
      for (const key of Object.keys(collectionState.collections)) {
        useCollectionStore.getState().removeIds(key, payload.removed)
      }
    }
    for (const photoId of payload.modified) {
      this.queryClient.invalidateQueries({
        queryKey: photoQueryKeys.detail(photoId),
        exact: true,
      })
    }
    if (payload.added.length > 0) {
      // 外部新增文件（文件监视器）：当前视图需要重新取数才能显示
      this.queryClient.invalidateQueries({
        queryKey: photoQueryKeys.all,
        refetchType: 'active',
      })
    }
    return true
  }

  private isIdempotent(type: V2EventType): boolean {
    return type === 'photo:updated' || type === 'thumb:ready'
  }

  private handleRevisionGap(expected: number, actual: number): void {
    console.warn(`[EventRouter] Revision gap: expected ${expected}, got ${actual}`)
    this.queryClient.invalidateQueries({
      queryKey: photoQueryKeys.all,
      refetchType: 'all',
    })
  }
}

let routerInstance: EventRouter | null = null

export function getEventRouter(queryClient: QueryClient): EventRouter {
  if (!routerInstance) {
    routerInstance = new EventRouter(queryClient)
  }
  return routerInstance
}
