/**
 * @file src/services/thumbnail/thumbnailSync.ts
 * @description 把缩略图事件接到调度器上（thumb:ready / thumb:failed → invalidate）。
 *
 * 之前这段副作用放在 thumbnailLoader 兼容层里；调度器独立后集中在此，
 * 由 useThumbnail 模块导入一次。
 */

import { onThumbReady, onThumbFailed } from '@/services/eventBus'
import { getThumbnailScheduler } from './ThumbnailScheduler'
import type { ThumbSize } from '@/types/photo'

let registered = false

export function ensureThumbnailSync(): void {
  if (registered) return
  registered = true

  onThumbReady((photoId, size) => {
    getThumbnailScheduler().invalidate(photoId, size as ThumbSize)
  })

  onThumbFailed((photoId, size) => {
    const scheduler = getThumbnailScheduler()
    scheduler.notifyFailed(photoId, size)
    if (size === 's') scheduler.notifyFailed(photoId, 'm')
  })
}
