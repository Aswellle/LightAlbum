/**
 * @file src/__tests__/components/StatusBar.test.tsx
 * @description 状态栏扫描进度区的取消按钮：只在扫描时出现；点击后调用
 *              `import_scan_cancel`，请求返回之前不能重复点击；请求失败时
 *              恢复可用；扫描结束后复位。
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'

vi.mock('@/services/tauriIpc', () => ({
  api: {
    folders: {
      scanCancel: vi.fn(),
    },
  },
}))

import { StatusBar } from '@/components/layout/StatusBar'
import { useUiStore } from '@/stores/uiStore'
import { api } from '@/services/tauriIpc'
import type { ScanProgress } from '@/types/photo'

const scanCancel = vi.mocked(api.folders.scanCancel)

const PROGRESS: ScanProgress = {
  taskId:         'task-1',
  folder:         'D:/Photos',
  phase:          'indexing',
  discovered:     1200,
  indexed:        300,
  thumbnailsDone: 0,
  errors:         0,
  speedPerSec:    240,
  etaSeconds:     4,
  percent:        25,
}

function setScanning(scanning: boolean) {
  useUiStore.setState({ isScanning: scanning, scanProgress: scanning ? PROGRESS : null })
}

const CANCEL = { name: '取消扫描' } as const

beforeEach(() => {
  scanCancel.mockReset()
  setScanning(false)
})

afterEach(() => {
  cleanup()
})

describe('StatusBar · 扫描取消', () => {
  it('没有扫描在跑时不显示取消按钮', () => {
    render(<StatusBar />)
    expect(screen.queryByRole('button', CANCEL)).not.toBeInTheDocument()
  })

  it('点击后只发一次取消请求，扫描结束前保持不可点', async () => {
    let resolve!: (cancelled: boolean) => void
    scanCancel.mockReturnValue(new Promise<boolean>((r) => { resolve = r }))
    setScanning(true)
    render(<StatusBar />)

    const button = screen.getByRole('button', CANCEL)
    fireEvent.click(button)
    // 取消是协作式的：请求返回之前再点一次不应该再发一次
    fireEvent.click(button)

    expect(scanCancel).toHaveBeenCalledTimes(1)
    expect(button).toBeDisabled()
    expect(button).toHaveTextContent('正在取消…')

    await act(async () => { resolve(true) })
    expect(button).toBeDisabled()

    // scan:completed 到达：进度区整体退出
    act(() => { setScanning(false) })
    await waitFor(() => {
      expect(screen.queryByRole('button', CANCEL)).not.toBeInTheDocument()
    })

    // 下一次扫描开始时按钮恢复可用
    act(() => { setScanning(true) })
    await waitFor(() => {
      expect(screen.getByRole('button', CANCEL)).toBeEnabled()
    })
    expect(screen.getByRole('button', CANCEL)).toHaveTextContent('取消')
  })

  it('取消请求失败时允许再试一次', async () => {
    scanCancel.mockRejectedValue({ code: 'UNKNOWN', message: 'boom' })
    setScanning(true)
    render(<StatusBar />)

    fireEvent.click(screen.getByRole('button', CANCEL))

    await waitFor(() => {
      expect(screen.getByRole('button', CANCEL)).toBeEnabled()
    })
  })
})
