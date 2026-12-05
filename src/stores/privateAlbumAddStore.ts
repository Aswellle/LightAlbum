/**
 * @file src/stores/privateAlbumAddStore.ts
 * @description 右键菜单 → 私密相册的解锁/添加请求。
 *
 * 右键菜单本身不能承载密码输入，因此点击未解锁的私密相册时打开一个
 * 全局对话框；输入密码并验证成功后直接完成添加，不再要求用户先切换
 * 到批量操作栏。
 */

import { create } from 'zustand'

export interface PrivateAlbumAddRequest {
  albumId: string
  albumName: string
  photoIds: string[]
}

interface PrivateAlbumAddState {
  request: PrivateAlbumAddRequest | null
  open: (request: PrivateAlbumAddRequest) => void
  /** 只关闭当前请求，避免旧请求的异步回调关掉新打开的对话框。 */
  close: (request?: PrivateAlbumAddRequest) => void
}

export const usePrivateAlbumAddStore = create<PrivateAlbumAddState>()((set) => ({
  request: null,

  open: (request) => set({ request }),

  close: (request) =>
    set((state) => {
      if (request && state.request !== request) return state
      return { request: null }
    }),
}))
