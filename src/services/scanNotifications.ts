/**
 * @file src/services/scanNotifications.ts
 * @description 扫描完成通知的静默期判断。
 *
 * 扫描是后台任务，完成时间与用户当前操作无关。用户删除照片时如果恰好有一次
 * 扫描结束，弹出的「扫描完成」toast 会盖在网格/预览上，打断正在进行的浏览。
 * 删除、永久删除等会改变照片集合的操作会调用 `notePhotoMutation()`；扫描在
 * 此后的静默期内只更新状态栏/查询缓存，不再弹 toast。
 */

const QUIET_AFTER_PHOTO_MUTATION_MS = 10_000

// 存到 globalThis 而不是模块变量：Vite HMR 可能让事件总线与操作模块各自
// 持有不同版本的模块实例，模块级变量会彼此看不到。生产构建只有一个实例，
// 但用全局键能同时覆盖开发时的 HMR 场景。
const STATE_KEY = '__lightAlbumLastPhotoMutationAt'
const state = globalThis as typeof globalThis & { [STATE_KEY]?: number }

/** 记录一次用户主动的照片删除/清除操作。 */
export function notePhotoMutation(now = Date.now()): void {
  state[STATE_KEY] = now
}

/**
 * 扫描完成时是否允许弹出 toast。
 *
 * @param now 当前时间（测试可注入）
 */
export function shouldNotifyScanComplete(now = Date.now()): boolean {
  return now - (state[STATE_KEY] ?? Number.NEGATIVE_INFINITY) >= QUIET_AFTER_PHOTO_MUTATION_MS
}

/** 仅供测试：重置模块级状态。 */
export function resetScanNotificationState(): void {
  delete state[STATE_KEY]
}
