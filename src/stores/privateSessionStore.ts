/**
 * @file src/stores/privateSessionStore.ts
 * @description SEC-H3：当前私密相册的会话 token（仅内存，不落盘）。
 *
 * 私密相册解锁后，除了 `photos_list` 的 filter，按 ID 读取照片的命令
 * （`photos_get` / `photos_get_batch` / `album_photos_list`）也需要携带
 * 绑定该相册的 token。API 层从这里读取，避免每个调用点都手动透传。
 */

import { create } from 'zustand'

interface PrivateSessionState {
  albumId: string | null
  token: string | null
  setSession: (albumId: string, token: string) => void
  /** 只清除指定相册的会话；不传 albumId 时无条件清除。 */
  clearSession: (albumId?: string) => void
}

export const usePrivateSessionStore = create<PrivateSessionState>()((set, get) => ({
  albumId: null,
  token: null,

  setSession: (albumId, token) => set({ albumId, token }),

  clearSession: (albumId) => {
    if (albumId != null && get().albumId !== albumId) return
    set({ albumId: null, token: null })
  },
}))

/** API 层同步读取；没有解锁会话时返回 undefined。 */
export function getPrivateSessionToken(): string | undefined {
  return usePrivateSessionStore.getState().token ?? undefined
}
