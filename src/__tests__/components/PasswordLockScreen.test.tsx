/**
 * @file src/__tests__/components/PasswordLockScreen.test.tsx
 * @description 私密相册解锁必须接受字母数字密码，而不是旧的 6 位数字 PIN。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

const mocks = vi.hoisted(() => ({
  verifyPassword: vi.fn(),
}))

vi.mock('@/services/tauriIpc', () => ({
  api: {
    albums: {
      verifyPassword: mocks.verifyPassword,
    },
  },
}))

import { PasswordLockScreen } from '@/components/album/PrivateAlbum'

beforeEach(() => {
  mocks.verifyPassword.mockReset()
})

afterEach(() => {
  cleanup()
})

describe('PasswordLockScreen', () => {
  it('把包含字母的密码原样提交给后端，并在成功时解锁', async () => {
    mocks.verifyPassword.mockResolvedValue('token-123')
    const onUnlock = vi.fn()

    render(
      <PasswordLockScreen
        albumId="album-1"
        albumName="私密相册"
        onUnlock={onUnlock}
        onBack={() => {}}
      />,
    )

    const input = screen.getByLabelText('相册密码') as HTMLInputElement
    fireEvent.change(input, { target: { value: 'LockPass123' } })
    fireEvent.click(screen.getByRole('button', { name: '解锁' }))

    await waitFor(() => {
      expect(mocks.verifyPassword).toHaveBeenCalledWith('album-1', 'LockPass123')
    })
    await waitFor(() => {
      expect(onUnlock).toHaveBeenCalledWith('token-123')
    })
  })

  it('失败时清空输入并显示剩余次数', async () => {
    mocks.verifyPassword.mockResolvedValue(null)

    render(
      <PasswordLockScreen
        albumId="album-1"
        albumName="私密相册"
        onUnlock={() => {}}
        onBack={() => {}}
      />,
    )

    const input = screen.getByLabelText('相册密码') as HTMLInputElement
    fireEvent.change(input, { target: { value: 'wrongpass' } })
    fireEvent.click(screen.getByRole('button', { name: '解锁' }))

    await waitFor(() => {
      expect(screen.getByText('密码错误，还剩 2 次机会')).toBeTruthy()
    })
    expect(input.value).toBe('')
  })
})
