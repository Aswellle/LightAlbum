/**
 * @file src/__tests__/components/PrivateAlbumAddDialog.test.tsx
 * @description 右键菜单添加照片到私密相册时必须先验证密码，再携带 token 添加。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'

const mocks = vi.hoisted(() => ({
  verifyPassword: vi.fn(),
  addPhotos: vi.fn(),
}))

vi.mock('@/services/tauriIpc', () => ({
  api: {
    albums: {
      verifyPassword: mocks.verifyPassword,
      addPhotos: mocks.addPhotos,
    },
  },
}))

import { PrivateAlbumAddDialog } from '@/components/album/PrivateAlbumAddDialog'
import { usePrivateAlbumAddStore } from '@/stores/privateAlbumAddStore'

function renderDialog() {
  const queryClient = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  return render(
    <QueryClientProvider client={queryClient}>
      <PrivateAlbumAddDialog />
    </QueryClientProvider>,
  )
}

const request = {
  albumId: 'album-private',
  albumName: '私密相册',
  photoIds: ['photo-1', 'photo-2'],
}

beforeEach(() => {
  mocks.verifyPassword.mockReset()
  mocks.addPhotos.mockReset()
  usePrivateAlbumAddStore.setState({ request: null })
})

afterEach(() => {
  cleanup()
  usePrivateAlbumAddStore.setState({ request: null })
})

describe('PrivateAlbumAddDialog', () => {
  it('验证密码后携带 token 添加照片并关闭对话框', async () => {
    mocks.verifyPassword.mockResolvedValue('token-1')
    mocks.addPhotos.mockResolvedValue(undefined)
    usePrivateAlbumAddStore.getState().open(request)

    renderDialog()

    const input = (await screen.findByLabelText('私密相册密码')) as HTMLInputElement
    fireEvent.change(input, { target: { value: 'Secret123' } })
    fireEvent.click(screen.getByRole('button', { name: '解锁并加入' }))

    await waitFor(() => {
      expect(mocks.verifyPassword).toHaveBeenCalledWith('album-private', 'Secret123')
      expect(mocks.addPhotos).toHaveBeenCalledWith(
        'album-private',
        ['photo-1', 'photo-2'],
        'token-1',
      )
    })
    await waitFor(() => {
      expect(usePrivateAlbumAddStore.getState().request).toBeNull()
    })
  })

  it('密码错误时保留对话框、清空输入且不调用添加接口', async () => {
    mocks.verifyPassword.mockResolvedValue(null)
    usePrivateAlbumAddStore.getState().open(request)

    renderDialog()

    const input = (await screen.findByLabelText('私密相册密码')) as HTMLInputElement
    fireEvent.change(input, { target: { value: 'wrongpass' } })
    fireEvent.click(screen.getByRole('button', { name: '解锁并加入' }))

    await waitFor(() => {
      expect(screen.getByRole('alert').textContent).toBe('密码错误')
    })
    expect(input.value).toBe('')
    expect(mocks.addPhotos).not.toHaveBeenCalled()
    expect(usePrivateAlbumAddStore.getState().request).not.toBeNull()
  })

  it('添加失败时提示重新输入密码', async () => {
    mocks.verifyPassword.mockResolvedValue('token-1')
    mocks.addPhotos.mockRejectedValue(new Error('TOKEN_REQUIRED'))
    usePrivateAlbumAddStore.getState().open(request)

    renderDialog()

    const input = (await screen.findByLabelText('私密相册密码')) as HTMLInputElement
    fireEvent.change(input, { target: { value: 'Secret123' } })
    fireEvent.click(screen.getByRole('button', { name: '解锁并加入' }))

    await waitFor(() => {
      expect(screen.getByRole('alert').textContent).toBe(
        '会话已过期，请重新输入密码',
      )
    })
    expect(input.value).toBe('')
    expect(usePrivateAlbumAddStore.getState().request).not.toBeNull()
  })
})
