/**
 * @file src/services/eventBus.ts
 * @description V2 事件总线 — 统一事件信封 + 路由器分发
 *
 * 核心改进：
 *   - 所有事件包装为 EventEnvelope（添加 seq）
 *   - 通过 EventRouter 分发到 domain handler
 *   - "小变化小刷新，大变化全刷新"
 *   - 不再直接 resetQueries(['photos'])
 */

import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { useEffect, useRef } from 'react'
import { useQueryClient } from '@tanstack/react-query'
import type { TauriEventMap } from '@/types/events'
import { useUiStore, toast } from '@/stores/uiStore'
import { getEventRouter } from '@/data/events/eventRouter'
import { readStoredRevision, useLibrarySyncStore } from '@/data/events/librarySync'
import { photoQueryKeys } from '@/data/photos/photoQueries'
import { shouldNotifyScanComplete } from '@/services/scanNotifications'
import { usePreviewController } from '@/features/library/preview/PreviewController'
import { api } from '@/services/tauriIpc'

// ─────────────────────────────────────────────────────────
//  类型安全的 listen 封装
// ─────────────────────────────────────────────────────────

export function listenTyped<K extends keyof TauriEventMap>(
  event: K,
  handler: (payload: TauriEventMap[K]) => void,
): Promise<UnlistenFn> {
  return listen<TauriEventMap[K]>(
    event,
    (e) => handler(e.payload),
  )
}

// ─────────────────────────────────────────────────────────
//  事件序列号生成
// ─────────────────────────────────────────────────────────

let eventSeqCounter = 0

function nextSeq(): number {
  return ++eventSeqCounter
}

// ─────────────────────────────────────────────────────────
//  主 Hook：在 App 根组件挂载一次
// ─────────────────────────────────────────────────────────

export function useEventBus(): void {
  const queryClient = useQueryClient()
  const setScanProgress = useUiStore((s) => s.setScanProgress)
  const setIsScanning = useUiStore((s) => s.setIsScanning)
  const router = getEventRouter(queryClient)

  const unlistenRef = useRef<UnlistenFn[]>([])

  useEffect(() => {
    let isCancelled = false

    Promise.all([
      // ── scan:started ──────────────────────────────────────
      listenTyped('scan:started', ({ folder, taskId }) => {
        setIsScanning(true)
        console.info(`[Scan] Started: ${folder} (task: ${taskId})`)
      }),

      // ── scan:progress ─────────────────────────────────────
      listenTyped('scan:progress', (progress) => {
        setScanProgress(progress)
        router.handleEvent({
          version: 1,
          type: 'scan:progress',
          seq: nextSeq(),
          revision: 0,
          emittedAt: Date.now(),
          payload: {
            folder: progress.folder ?? '',
            discovered: progress.discovered ?? 0,
            indexed: progress.indexed ?? 0,
            thumbnailing: progress.thumbnailsDone ?? 0,
          },
        })
      }),

      // ── scan:completed ────────────────────────────────────
      listenTyped(
        'scan:completed',
        ({ folder, totalNew, totalUpdated, durationMs, revision, errors = 0, cancelled = false }) => {
          setScanProgress(null)
          setIsScanning(false)

          router.handleEvent({
            version: 1,
            type: 'scan:completed',
            seq: nextSeq(),
            // 不要在 EventRouter 之前写入 revision，否则它永远看不到
            // “incoming > latest + 1”的缺口分支。
            revision: revision ?? 0,
            emittedAt: Date.now(),
            payload: { folder, totalNew, totalUpdated, durationMs, errors, cancelled },
          })

          if (errors > 0) {
            // 扫描不完整：读不了的位置之下的照片没有被索引，也不会被标记为缺失；
            // 扫描时还在写入的文件没有读取。两者都要等下一次扫描。
            console.warn(`[Scan] ${errors} item(s) skipped in ${folder} (still being written or unreadable)`)
          }

          const sec = (durationMs / 1000).toFixed(1)
          // 扫描是后台任务，完成时间不可控。用户正在看图或刚刚删除照片时，
          // 不再用 toast 覆盖内容区；扫描结果仍会通过照片列表刷新体现。
          const previewOpen = usePreviewController.getState().isOpen
          if (!previewOpen && shouldNotifyScanComplete()) {
            const summary = `新增 ${totalNew} 张，更新 ${totalUpdated} 张（用时 ${sec}s）`
            if (cancelled) {
              toast.info(`扫描已取消：${summary}`)
            } else if (errors > 0) {
              // 不完整的扫描不能报成成功。errors 既包含读不了的位置，也包含
              // 还在写入而没有读取的文件；两者都在下一次扫描时重新处理。
              toast.warning(`扫描完成，${errors} 项未处理（正在写入或无法读取），下次扫描时重试：${summary}`)
            } else if (totalNew > 0 || totalUpdated > 0) {
              toast.success(`扫描完成：${summary}`)
            }
          }
          console.info(`[Scan] Completed: ${folder} — new=${totalNew} updated=${totalUpdated}`)
        },
      ),

      // ── scan:error ────────────────────────────────────────
      listenTyped('scan:error', ({ path, error }) => {
        console.warn(`[Scan] Error on ${path}:`, error)
      }),

      // ── thumb:ready ───────────────────────────────────────
      listenTyped('thumb:ready', ({ photoId, size }) => {
        router.handleEvent({
          version: 1,
          type: 'thumb:ready',
          seq: nextSeq(),
          revision: 0,
          emittedAt: Date.now(),
          payload: { photoId, size },
        })
        thumbReadyCallbacks.forEach((cb) => cb(photoId, size))
      }),

      // ── thumb:failed ──────────────────────────────────────
      listenTyped('thumb:failed', ({ photoId, size, error }) => {
        console.warn(`[Thumb] Failed: ${photoId} (${size}) — ${error ?? 'unknown error'}`)
        thumbFailedCallbacks.forEach((cb) => cb(photoId, size))
      }),

      // ── thumb:batch_done ──────────────────────────────────
      listenTyped('thumb:batch_done', ({ count, remaining }) => {
        console.debug(`[Thumb] Batch done: ${count} done, ${remaining} remaining`)
        if (remaining === 0) {
          queryClient.invalidateQueries({ queryKey: ['photos'] })
        }
      }),

      // ── library:changed ───────────────────────────────────
      listenTyped(
        'library:changed',
        ({ added, modified, removed, revision, addedCount, modifiedCount, removedCount, refresh }) => {
          // 数量以 Rust 侧给出的完整计数为准；变化很多时数组只带前一部分路径。
          const counts = [
            addedCount ?? added.length,
            modifiedCount ?? modified.length,
            removedCount ?? removed.length,
          ]
          console.info(
            `[Library] Changed — added:${counts[0]} modified:${counts[1]} removed:${counts[2]}`,
          )
          router.handleEvent({
            version: 1,
            type: 'library:changed',
            seq: nextSeq(),
            revision: revision ?? 0,
            emittedAt: Date.now(),
            payload: { added, modified, removed, addedCount, modifiedCount, removedCount, refresh },
          })
          if (counts[2] > 0) {
            console.warn(`[Library] ${counts[2]} files removed from disk`)
          }
        },
      ),

      // ── photo:updated ─────────────────────────────────────
      listenTyped('photo:updated', ({ photoId, fields, patch }) => {
        console.debug(`[Photo] Updated: ${photoId} fields=[${fields.join(', ')}]`)
        router.handleEvent({
          version: 1,
          type: 'photo:updated',
          seq: nextSeq(),
          revision: useLibrarySyncStore.getState().latestRevision,
          emittedAt: Date.now(),
          payload: { photoId, fields, patch },
        })
      }),

      // ── ocr:status ────────────────────────────────────────
      // OCR 是独立的后台任务，不参与照片集合的 revision 协议；
      // 直接把状态写进查询缓存，设置页/搜索框订阅同一份数据。
      listenTyped('ocr:status', (status) => {
        queryClient.setQueryData(['ocr', 'status'], status)
      }),

      // ── album:updated ─────────────────────────────────────
      listenTyped('album:updated', ({ albumId, action }) => {
        console.debug(`[Album] Updated: ${albumId} action=${action}`)
        router.handleEvent({
          version: 1,
          type: 'album:updated',
          seq: nextSeq(),
          revision: 0,
          emittedAt: Date.now(),
          payload: { albumId, action },
        })
      }),
    ])
      .then((fns) => {
        if (isCancelled) {
          fns.forEach((fn) => fn())
          return
        }
        unlistenRef.current = fns
      })
      .catch((err) => console.error('[EventBus] Failed to register event listeners:', err))

    return () => {
      isCancelled = true
      unlistenRef.current.forEach((fn) => fn())
      unlistenRef.current = []
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // ── 启动同步：对比上次保存的 revision ──
  //
  // 事件只在应用运行时送达。若关闭期间扫描/文件监听改动了图库，
  // 内存中的 revision 已经不可信，必须重新拉取当前挂载的视图。
  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const stored = readStoredRevision()
        const snapshot = await api.library.getSyncState()
        if (cancelled) return

        useLibrarySyncStore.getState().syncRevision(snapshot.revision)
        if (stored !== snapshot.revision) {
          console.info(
            `[Library] Revision changed while closed: ${stored} → ${snapshot.revision}`,
          )
          await queryClient.invalidateQueries({
            queryKey: photoQueryKeys.all,
            refetchType: 'active',
          })
        }
      } catch (err) {
        console.warn('[EventBus] Library sync state unavailable:', err)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [queryClient])
}

// ─────────────────────────────────────────────────────────
//  thumb:ready 外部订阅接口
// ─────────────────────────────────────────────────────────

type ThumbReadyCallback = (photoId: string, size: string) => void

const thumbReadyCallbacks = new Set<ThumbReadyCallback>()

export function onThumbReady(cb: ThumbReadyCallback): () => void {
  thumbReadyCallbacks.add(cb)
  return () => thumbReadyCallbacks.delete(cb)
}

type ThumbFailedCallback = (photoId: string, size: 's' | 'm' | 'l' | 'xl') => void

const thumbFailedCallbacks = new Set<ThumbFailedCallback>()

export function onThumbFailed(cb: ThumbFailedCallback): () => void {
  thumbFailedCallbacks.add(cb)
  return () => thumbFailedCallbacks.delete(cb)
}

// ─────────────────────────────────────────────────────────
//  单次调用工具
// ─────────────────────────────────────────────────────────

export async function subscribeEvent<K extends keyof TauriEventMap>(
  event: K,
  handler: (payload: TauriEventMap[K]) => void,
): Promise<UnlistenFn> {
  return listenTyped(event, handler)
}
