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
import { api } from '@/services/tauriIpc'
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
    this.queryClient.invalidateQueries({ queryKey: ['albums-all'] })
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
    // 标签视图使用独立键，不刷新会一直显示扫描前的旧集合。
    this.queryClient.invalidateQueries({
      queryKey: ['tag-photos'],
      refetchType: 'active',
    })
    // 扫描会新增/更新照片，侧边栏的文件夹计数与统计必须同步刷新。
    this.queryClient.invalidateQueries({
      queryKey: ['folders'],
      refetchType: 'active',
    })
    this.queryClient.invalidateQueries({
      queryKey: ['stats'],
      refetchType: 'active',
    })
    return true
  }

  private onLibraryChanged(payload: {
    added: string[]
    modified: string[]
    removed: string[]
    addedCount?: number
    modifiedCount?: number
    removedCount?: number
    refresh?: boolean
  }): boolean {
    // Rust 侧 library:changed 的 added/modified/removed 是**文件路径**，
    // 不是 photo ID。
    //
    // P-02：以前这里把所有已加载分页整体失效——深度滚动后一次 watcher
    // 事件就会触发几十个分页请求。现在分两步：
    //   1. 先把路径解析成 photo_id（一次批量 IPC）；
    //   2. 对已知实体做局部更新，只让当前挂载视图按需重取首页。
    // 事件在 200ms 窗口内合并，连续的文件变化只触发一次解析。
    //
    // 变化很多（首次导入大量照片）时 Rust 侧只带前一部分路径，真实数量在
    // `*Count` 里；没有这些字段的旧事件按数组长度算。
    const counts = {
      addedCount: payload.addedCount ?? payload.added.length,
      modifiedCount: payload.modifiedCount ?? payload.modified.length,
      removedCount: payload.removedCount ?? payload.removed.length,
    }
    if (payload.refresh) {
      // 私密变化不带路径；即使同一事件里还有公开变化，也要让当前视图重取。
      this.queryClient.invalidateQueries({
        queryKey: photoQueryKeys.all,
        refetchType: 'active',
      })
    }
    if (counts.addedCount === 0 && counts.modifiedCount === 0 && counts.removedCount === 0) {
      return true
    }

    this.queueLibraryChange({
      added: payload.added,
      modified: payload.modified,
      removed: payload.removed,
      ...counts,
    })
    return true
  }

  // ── P-02：library:changed 合并与局部应用 ────────────────
  private pendingChange: {
    added: Set<string>
    modified: Set<string>
    removed: Set<string>
    addedCount: number
    modifiedCount: number
    removedCount: number
  } | null = null
  private changeTimer: ReturnType<typeof setTimeout> | null = null

  /** 把一次变化并入待处理批次，并安排一次合并后的应用。 */
  private queueLibraryChange(payload: {
    added: string[]
    modified: string[]
    removed: string[]
    addedCount: number
    modifiedCount: number
    removedCount: number
  }): void {
    if (!this.pendingChange) {
      this.pendingChange = {
        added: new Set(),
        modified: new Set(),
        removed: new Set(),
        addedCount: 0,
        modifiedCount: 0,
        removedCount: 0,
      }
    }
    const pending = this.pendingChange
    for (const p of payload.added) pending.added.add(p)
    for (const p of payload.modified) pending.modified.add(p)
    for (const p of payload.removed) pending.removed.add(p)
    pending.addedCount += payload.addedCount
    pending.modifiedCount += payload.modifiedCount
    pending.removedCount += payload.removedCount

    if (this.changeTimer) return
    this.changeTimer = setTimeout(() => {
      this.changeTimer = null
      const batch = this.pendingChange
      this.pendingChange = null
      if (batch) void this.applyLibraryChange(batch)
    }, 200)
  }

  /** 解析路径 → 局部更新实体与集合；无法局部处理时退化为整表刷新。 */
  private async applyLibraryChange(batch: {
    added: Set<string>
    modified: Set<string>
    removed: Set<string>
    addedCount: number
    modifiedCount: number
    removedCount: number
  }): Promise<void> {
    const allPaths = [...new Set([...batch.added, ...batch.modified, ...batch.removed])]

    // 事件量过大时逐个解析不再划算，直接走整表刷新（保留原有兜底）。
    // 某一类的数量大于手里的路径数，说明明细被截断过，同样不能做局部更新。
    const truncated =
      batch.addedCount > batch.added.size ||
      batch.modifiedCount > batch.modified.size ||
      batch.removedCount > batch.removed.size
    if (allPaths.length > 2000 || truncated) {
      this.invalidateAllPhotoViews('active')
      return
    }

    let refs: Awaited<ReturnType<typeof api.photos.resolvePaths>>
    try {
      refs = await api.photos.resolvePaths(allPaths)
    } catch {
      // 解析失败（例如后端重启）：宁可整表刷新，也不能让界面停在旧数据上。
      this.invalidateAllPhotoViews('active')
      return
    }

    const byPath = new Map(refs.map((r) => [r.filePath, r]))

    // 被删除（或标记缺失）的照片：从实体与集合中移除。
    const removedIds: string[] = []
    for (const path of batch.removed) {
      const ref = byPath.get(path)
      if (ref) removedIds.push(ref.id)
    }
    if (removedIds.length > 0) {
      this.onPhotoRemoved({ photoIds: removedIds })
    }

    // 新增与修改：新照片还没有实体，必须让首页重取；已存在的实体只需刷新
    // 详情缓存，由视图按需重取。
    const hasAdditions = batch.added.size > 0
    const modifiedIds: string[] = []
    for (const path of batch.modified) {
      const ref = byPath.get(path)
      if (ref && !ref.isDeleted) modifiedIds.push(ref.id)
    }

    for (const id of modifiedIds) {
      this.queryClient.invalidateQueries({
        queryKey: photoQueryKeys.detail(id),
        refetchType: 'active',
      })
    }

    // 首页优先刷新：集合本身（顺序/总数/分组）只能由后端重新计算。
    this.queryClient.invalidateQueries({
      queryKey: photoQueryKeys.all,
      refetchType: hasAdditions ? 'active' : 'none',
    })

    if (hasAdditions) {
      this.queryClient.invalidateQueries({
        queryKey: ['tag-photos'],
        refetchType: 'active',
      })
    }

    this.queryClient.invalidateQueries({ queryKey: ['stats'], refetchType: 'active' })
    this.queryClient.invalidateQueries({ queryKey: ['folders'], refetchType: 'active' })
  }

  /** 整表刷新（事件量过大 / 解析失败 / revision 缺口时的兜底）。 */
  private invalidateAllPhotoViews(refetchType: 'active' | 'all'): void {
    this.queryClient.invalidateQueries({ queryKey: photoQueryKeys.all, refetchType })
    this.queryClient.invalidateQueries({ queryKey: ['tag-photos'], refetchType })
    this.queryClient.invalidateQueries({ queryKey: ['stats'], refetchType: 'active' })
    this.queryClient.invalidateQueries({ queryKey: ['folders'], refetchType: 'active' })
  }

  private isIdempotent(type: V2EventType): boolean {
    return type === 'photo:updated' || type === 'thumb:ready'
  }

  private handleRevisionGap(expected: number, actual: number): void {
    console.warn(`[EventRouter] Revision gap: expected ${expected}, got ${actual}`)
    // 事件丢失时无法推断变化内容，只能整表同步——这是 P-02 保留的兜底路径。
    this.invalidateAllPhotoViews('all')
  }
}

let routerInstance: EventRouter | null = null

export function getEventRouter(queryClient: QueryClient): EventRouter {
  if (!routerInstance) {
    routerInstance = new EventRouter(queryClient)
  }
  return routerInstance
}
