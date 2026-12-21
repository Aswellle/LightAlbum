/**
 * @file src/services/thumbnail/ThumbnailScheduler.ts
 * @description V2 缩略图调度器 — 任务状态机 + 优先级提升 + 代际失效
 *
 * 核心改进（vs 旧 thumbnailLoader）：
 *   - 任务状态机：queued / running / fulfilled / failed / cancelled
 *   - 优先级提升：low → normal → high（不因 pending.has(key) 忽略新优先级）
 *   - 代际失效：invalidate 时 generation++，旧任务完成后丢弃
 *   - 双端队列：head 指针替代 shift()，O(1) 出队
 *   - 任务对象只存一份（TaskMap<key, task>）
 */

import { api } from '@/services/tauriIpc'
import type { ThumbSize } from '@/types/photo'

export type ThumbPriority = 'high' | 'normal' | 'low'

export type ThumbTaskState =
  | 'queued'
  | 'running'
  | 'fulfilled'
  | 'failed'
  | 'cancelled'

export interface ThumbTask {
  key: string
  photoId: string
  size: ThumbSize
  priority: ThumbPriority
  state: ThumbTaskState
  generation: number
  createdAt: number
  resolve: (url: string) => void
  reject: (error: unknown) => void
}

const MAX_CONCURRENT = 6
const PRIORITY_ORDER: Record<ThumbPriority, number> = { high: 0, normal: 1, low: 2 }

/**
 * 缩略图 URL 记忆缓存的容量上限（`key → asset URL`）。
 *
 * 为什么可以安全淘汰：显示中的 URL 由 React Query 持有（gcTime 30 分钟），
 * 这里只是「避免重复解析路径」的记忆层。淘汰一条只会让下次访问重新解析一次，
 * 不会让已显示的照片回退成骨架屏。
 * 100K 张库 × 两种尺寸约 20 万条，取 2 万条上限即可覆盖正常浏览窗口。
 */
const MAX_CACHED_URLS = 20_000

class LruCache<K, V> {
  private map = new Map<K, V>()

  constructor(private readonly capacity: number) {}

  get(key: K): V | undefined {
    if (!this.map.has(key)) return undefined
    const val = this.map.get(key)
    if (val === undefined) return undefined
    // 命中即刷新为最近使用（Map 迭代顺序：队首 = 最久未使用）
    this.map.delete(key)
    this.map.set(key, val)
    return val
  }

  set(key: K, val: V): void {
    if (this.map.has(key)) this.map.delete(key)
    this.map.set(key, val)

    // 容量超出时淘汰最久未使用的条目（原实现只插入从不淘汰 → 内存只增不减）
    while (this.map.size > this.capacity) {
      const oldest = this.map.keys().next()
      if (oldest.done) break
      this.map.delete(oldest.value)
    }
  }

  has(key: K): boolean { return this.map.has(key) }
  delete(key: K): void { this.map.delete(key) }
  clear(): void { this.map.clear() }
  get size(): number { return this.map.size }
}

class Deque<T> {
  items: T[] = []
  head = 0

  get length(): number {
    return this.items.length - this.head
  }

  push(item: T): void {
    this.items.push(item)
  }

  shift(): T | undefined {
    if (this.head >= this.items.length) return undefined
    const item = this.items[this.head] ?? undefined
    this.head++
    if (this.head > 1000) {
      this.items = this.items.slice(this.head)
      this.head = 0
    }
    return item
  }

  clear(): void {
    this.items = []
    this.head = 0
  }
}

export class ThumbnailScheduler {
  private cache: LruCache<string, string>
  /**
   * S-01：缓存里存的是后端签发的资源能力 URL，有效期 15 分钟。
   * 记录到期时间，过期后重新向后端要一个新 URL——否则长时间停留的视图
   * 会一直用已失效的地址请求，图片变成 403 且不会自愈。
   */
  private urlExpiry = new Map<string, number>()
  private taskMap = new Map<string, ThumbTask>()
  private keyGeneration = new Map<string, number>()
  /** 后端已明确失败的 key；避免轮询不断重新请求同一张损坏图片 */
  private failedKeys = new Set<string>()

  private highQueue = new Deque<ThumbTask>()
  private normalQueue = new Deque<ThumbTask>()
  private lowQueue = new Deque<ThumbTask>()

  private running = 0
  private onResult?: (photoId: string, size: ThumbSize, url: string) => void

  constructor(options?: {
    onResult?: (photoId: string, size: ThumbSize, url: string) => void
    /** 覆盖 URL 记忆缓存容量（测试用；默认 MAX_CACHED_URLS） */
    cacheCapacity?: number
  }) {
    this.onResult = options?.onResult
    this.cache = new LruCache<string, string>(options?.cacheCapacity ?? MAX_CACHED_URLS)
  }

  request(
    photoId: string,
    size: ThumbSize,
    priority: ThumbPriority = 'normal',
  ): Promise<string> {
    const key = this.cacheKey(photoId, size)

    const cached = this.cache.get(key)
    if (cached && this.isUrlFresh(key)) return Promise.resolve(cached)
    if (cached) {
      // 能力 URL 已过期：丢掉旧地址，重新向后端签发。
      this.cache.delete(key)
      this.urlExpiry.delete(key)
    }
    if (this.failedKeys.has(key)) {
      return Promise.reject(new ThumbFailedError(photoId))
    }

    const existing = this.taskMap.get(key)
    if (existing) {
      this.promoteExisting(existing, priority)
      return new Promise<string>((resolve, reject) => {
        const originalResolve = existing.resolve
        existing.resolve = (url: string) => {
          originalResolve(url)
          resolve(url)
        }
        const originalReject = existing.reject
        existing.reject = (err: unknown) => {
          originalReject(err)
          reject(err)
        }
      })
    }

    return new Promise<string>((resolve, reject) => {
      const generation = this.keyGeneration.get(key) ?? 0
      const task: ThumbTask = {
        key,
        photoId,
        size,
        priority,
        state: 'queued',
        generation,
        createdAt: Date.now(),
        resolve,
        reject,
      }
      this.taskMap.set(key, task)
      this.bucketFor(priority).push(task)
      this.scheduleNext()
    })
  }

  promote(photoId: string, size: ThumbSize, priority: ThumbPriority): void {
    const key = this.cacheKey(photoId, size)
    const existing = this.taskMap.get(key)
    if (existing) {
      this.promoteExisting(existing, priority)
    }
  }

  cancel(photoId: string, size: ThumbSize): void {
    const key = this.cacheKey(photoId, size)
    const existing = this.taskMap.get(key)
    if (existing && existing.state === 'queued') {
      this.detach(existing, 'cancelled')
      existing.reject(new ThumbNotReadyError(photoId))
    }
  }

  /**
   * 标记某个尺寸的缩略图已更新/需要重新读取路径。
   *
   * 关键：running 任务也必须从 taskMap 摘除。旧实现只取消 queued 任务，
   * 新请求会挂在仍在运行的旧任务上，并继承它即将产生的失败/旧结果。
   * 这里同时 reject 旧任务，让已经在等待的查询立即结束并触发一次重取。
   */
  invalidate(photoId: string, size: ThumbSize): void {
    const key = this.cacheKey(photoId, size)
    this.cache.delete(key)
    this.urlExpiry.delete(key)
    // 成功事件优先于旧的失败标记（例如用户重新扫描后修复了图片）。
    this.failedKeys.delete(key)
    this.keyGeneration.set(key, (this.keyGeneration.get(key) ?? 0) + 1)

    const existing = this.taskMap.get(key)
    if (existing) {
      this.detach(existing, 'cancelled')
      existing.reject(new ThumbNotReadyError(photoId))
    }
  }

  /**
   * 后端明确告知缩略图生成失败（例如损坏的 RAW）：停止轮询并让 UI 显示
   * 一个静态占位，而不是永远闪烁骨架屏。
   */
  notifyFailed(photoId: string, size: ThumbSize): void {
    const key = this.cacheKey(photoId, size)
    this.cache.delete(key)
    this.urlExpiry.delete(key)
    this.failedKeys.add(key)
    this.keyGeneration.set(key, (this.keyGeneration.get(key) ?? 0) + 1)

    const existing = this.taskMap.get(key)
    if (existing) {
      this.detach(existing, 'failed')
      existing.reject(new ThumbFailedError(photoId))
    }
  }

  preload(
    requests: Array<{ photoId: string; size: ThumbSize; priority?: ThumbPriority }>,
  ): void {
    for (const { photoId, size, priority = 'low' } of requests) {
      const key = this.cacheKey(photoId, size)
      if (!this.cache.has(key) && !this.taskMap.has(key)) {
        this.request(photoId, size, priority).catch(() => {
          // 预加载失败静默忽略
        })
      }
    }
  }

  clear(): void {
    // Cancel outstanding tasks so their promises settle and a late IPC response
    // cannot repopulate the cache with a revoked capability URL.
    const pending = [...this.taskMap.values()]
    this.taskMap.clear()
    for (const task of pending) {
      if (task.state === 'queued' || task.state === 'running') {
        task.state = 'cancelled'
        try {
          task.reject(new ThumbNotReadyError(task.photoId))
        } catch {
          // caller may not be awaiting this task
        }
      }
    }
    this.cache.clear()
    this.urlExpiry.clear()
    this.keyGeneration.clear()
    this.failedKeys.clear()
    this.highQueue.clear()
    this.normalQueue.clear()
    this.lowQueue.clear()
  }

  /** 当前缓存的 URL 条数（不会超过容量上限） */
  get cachedUrlCount(): number {
    return this.cache.size
  }

  private cacheKey(photoId: string, size: ThumbSize): string {
    return `${photoId}:${size}`
  }

  /** 缓存里的能力 URL 是否仍在有效期内（无记录视为已过期）。 */
  private isUrlFresh(key: string): boolean {
    const expiresAt = this.urlExpiry.get(key)
    return expiresAt != null && Date.now() < expiresAt
  }

  /**
   * 只有当 taskMap 仍然指向这个任务时才摘除，避免旧任务的迟到回调
   * 删掉同 key 的新任务。
   */
  private detach(task: ThumbTask, state: ThumbTaskState): boolean {
    if (this.taskMap.get(task.key) !== task) return false
    task.state = state
    this.taskMap.delete(task.key)
    return true
  }

  private bucketFor(priority: ThumbPriority): Deque<ThumbTask> {
    if (priority === 'high') return this.highQueue
    if (priority === 'normal') return this.normalQueue
    return this.lowQueue
  }

  private promoteExisting(task: ThumbTask, newPriority: ThumbPriority): void {
    if (task.state !== 'queued') return
    if (PRIORITY_ORDER[newPriority] >= PRIORITY_ORDER[task.priority]) return
    const oldBucket = this.bucketFor(task.priority)
    task.priority = newPriority
    const newBucket = this.bucketFor(newPriority)
    if (oldBucket !== newBucket) {
      task.state = 'cancelled'
      const newTask: ThumbTask = {
        ...task,
        priority: newPriority,
        state: 'queued',
      }
      this.taskMap.set(task.key, newTask)
      newBucket.push(newTask)
    }
  }

  private dequeueNext(): ThumbTask | undefined {
    return this.highQueue.shift() ?? this.normalQueue.shift() ?? this.lowQueue.shift()
  }

  private totalQueued(): number {
    return this.highQueue.length + this.normalQueue.length + this.lowQueue.length
  }

  private scheduleNext(): void {
    if (this.running >= MAX_CONCURRENT || this.totalQueued() === 0) return

    const task = this.dequeueNext()
    if (!task) return
    if (task.state !== 'queued') {
      // promoteExisting 会在旧队列里留下一个 cancelled 副本，notifyFailed
      // 也可能留下 failed 副本；它们可能和新任务共用 key，不能无条件
      // taskMap.delete，否则会删掉新任务。
      if (this.taskMap.get(task.key) === task) this.taskMap.delete(task.key)
      this.scheduleNext()
      return
    }

    this.running++
    task.state = 'running'

    this.fetchThumb(task).finally(() => {
      this.running--
      this.scheduleNext()
    })
  }

  private async fetchThumb(task: ThumbTask): Promise<void> {
    const key = task.key

    try {
      const cached = this.cache.get(key)
      if (cached) {
        if (this.detach(task, 'fulfilled')) task.resolve(cached)
        return
      }

      const currentGen = this.keyGeneration.get(key) ?? 0
      if (task.generation !== currentGen) {
        if (this.detach(task, 'cancelled')) {
          task.reject(new ThumbNotReadyError(task.photoId))
        }
        return
      }

      const filePath = await api.thumbnails.getPath(task.photoId, task.size)

      // 等待 IPC 期间可能收到 thumb:ready / thumb:failed / invalidate。
      // 此时旧结果必须丢弃，且不能影响同 key 的新任务。
      if (task.state === 'cancelled') return
      const latestGen = this.keyGeneration.get(key) ?? 0
      if (task.generation !== latestGen) {
        if (this.detach(task, 'cancelled')) {
          task.reject(new ThumbNotReadyError(task.photoId))
        }
        return
      }

      if (!filePath) {
        if (this.detach(task, 'failed')) {
          task.reject(new ThumbNotReadyError(task.photoId))
        }
        return
      }

      // clear() 之后到达的响应不能写回缓存（旧能力 URL 已被撤销）。
      if (this.taskMap.get(key) !== task) return

      // S-01：后端已返回可直接加载的资源能力 URL，不能再转成 asset://
      // （asset 协议已不再授权图库目录，转换后必然 403）。
      const url = filePath
      this.cache.set(key, url)
      // 后端能力有效期 15 分钟；本地按略短的 14 分钟提前失效，避免边界竞态。
      this.urlExpiry.set(key, Date.now() + 14 * 60 * 1000)
      if (this.detach(task, 'fulfilled')) {
        task.resolve(url)
        this.onResult?.(task.photoId, task.size, url)
      }
    } catch (err) {
      if (task.state === 'cancelled') return
      if (this.detach(task, 'failed')) task.reject(err)
    }
  }
}

export class ThumbNotReadyError extends Error {
  constructor(public photoId: string) {
    super(`Thumbnail not ready: ${photoId}`)
    this.name = 'ThumbNotReadyError'
  }
}

export function isThumbNotReady(err: unknown): err is ThumbNotReadyError {
  return err instanceof ThumbNotReadyError
}

export class ThumbFailedError extends Error {
  constructor(public photoId: string) {
    super(`Thumbnail generation failed: ${photoId}`)
    this.name = 'ThumbFailedError'
  }
}

export function isThumbFailed(err: unknown): err is ThumbFailedError {
  return err instanceof ThumbFailedError
}

let instance: ThumbnailScheduler | null = null

export function getThumbnailScheduler(): ThumbnailScheduler {
  if (!instance) {
    instance = new ThumbnailScheduler()
  }
  return instance
}
