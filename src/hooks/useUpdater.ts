/**
 * @file src/hooks/useUpdater.ts
 * @description 订阅应用内更新状态（src/services/updater.ts 的模块级 store）
 *
 * 使用 useSyncExternalStore：组件卸载 / 重新挂载不会丢失下载进度，
 * 也不会在卸载后继续 setState。
 */

import { useSyncExternalStore } from 'react'
import {
  getUpdaterState,
  subscribeUpdater,
  type UpdaterState,
} from '@/services/updater'

export function useUpdaterState(): UpdaterState {
  return useSyncExternalStore(
    subscribeUpdater,
    getUpdaterState,
    getUpdaterState,
  )
}
