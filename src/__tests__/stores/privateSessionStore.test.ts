import { beforeEach, describe, expect, it } from 'vitest'
import {
  getPrivateSessionToken,
  usePrivateSessionStore,
} from '@/stores/privateSessionStore'

beforeEach(() => {
  usePrivateSessionStore.getState().clearSession()
})

describe('privateSessionStore', () => {
  it('保存与读取当前私密相册 token', () => {
    expect(getPrivateSessionToken()).toBeUndefined()
    usePrivateSessionStore.getState().setSession('album-a', 'token-a')
    expect(getPrivateSessionToken()).toBe('token-a')
    expect(usePrivateSessionStore.getState().albumId).toBe('album-a')
  })

  it('只清除匹配相册的会话，避免误伤新解锁的相册', () => {
    const store = usePrivateSessionStore.getState()
    store.setSession('album-a', 'token-a')
    store.clearSession('album-b')
    expect(getPrivateSessionToken()).toBe('token-a')

    store.clearSession('album-a')
    expect(getPrivateSessionToken()).toBeUndefined()
  })

  it('不传相册时无条件清除', () => {
    usePrivateSessionStore.getState().setSession('album-a', 'token-a')
    usePrivateSessionStore.getState().clearSession()
    expect(usePrivateSessionStore.getState()).toMatchObject({
      albumId: null,
      token: null,
    })
  })
})
